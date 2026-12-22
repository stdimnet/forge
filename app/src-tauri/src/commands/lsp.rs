//! Language server IPC. Paths are workspace-relative like the `fs_*` commands; positions
//! are LSP positions (0-based line, UTF-16 character).
//!
//! Events:
//! - `lsp://diagnostics` `{ path, diagnostics: EditorDiagnostic[] }`
//! - `lsp://status` `ServerStatus[]`
//! - `lsp://apply-edit` `{ label?, edit: WorkspaceEdit }` (a server applies an edit itself)

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use forge_core::{ForgeError, Result};
use forge_lsp::forge_codeintel::inlay::{self, EditorInlayHint, InlayFilter, RawInlayHint};
use forge_lsp::lsp_types::{
    InlayHint, InlayHintKind, InlayHintLabel, InlayHintTooltip, Position, TextEdit,
};
use forge_lsp::model::{
    EditorCompletionItem, EditorCompletionList, EditorDiagnostic, EditorHover, EditorLocation,
    EditorSignatureHelp, EditorSymbol,
};
use forge_lsp::{LspEvent, LspManager, LspServerConfig, ServerStatus};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};

use crate::commands::collab::{guest_lsp, guest_session};
use crate::state::AppState;
use forge_collab::guest_backend::LspQuery;

#[derive(Serialize, Clone)]
struct ApplyEditEvent {
    label: Option<String>,
    edit: forge_lsp::forge_codeintel::WorkspaceEdit,
}

#[derive(Serialize, Clone)]
struct DiagnosticsEvent {
    path: String,
    diagnostics: Vec<EditorDiagnostic>,
}

/// Language servers of the open project. Managed by Tauri alongside [`AppState`].
#[derive(Default)]
pub struct LspState {
    manager: Mutex<Option<Arc<LspManager>>>,
    registered: Mutex<Vec<LspServerConfig>>,
}

impl LspState {
    /// Add (or replace by id) a server config for this and future projects. A changed
    /// config restarts the running server; an identical one is a no-op.
    pub fn register_server(&self, config: LspServerConfig) {
        {
            let mut registered = self.registered.lock().expect("lsp lock");
            if registered.contains(&config) {
                return;
            }
            registered.retain(|c| c.id != config.id);
            registered.push(config.clone());
        }
        if let Some(m) = self.manager.lock().expect("lsp lock").as_ref() {
            m.register_server(config);
        }
    }

    /// Stop every server of the current project; the next request starts them again (after
    /// a remote project reconnected, or when another project with the same root opens).
    pub fn reset(&self) {
        if let Some(old) = self.manager.lock().expect("lsp lock").take() {
            tauri::async_runtime::spawn(async move { old.shutdown_all().await });
        }
    }

    /// Remove a server config and stop its server.
    pub fn unregister_server(&self, id: &str) {
        self.registered
            .lock()
            .expect("lsp lock")
            .retain(|c| c.id != id);
        if let Some(m) = self.manager.lock().expect("lsp lock").as_ref() {
            m.unregister_server(id);
        }
    }

    /// The manager for the open workspace, (re)created when the project changes. Servers
    /// start where the project lives (on the remote host for remote projects).
    pub(crate) fn manager(&self, app: &AppHandle, ws: &AppState) -> Result<Arc<LspManager>> {
        let backend = ws.backend()?;
        let root = backend.info().root.clone();
        let (manager, created) = current_or_create(
            &self.manager,
            |m| m.root() == root,
            || {
                let launcher = Arc::new(SafeModeLauncher {
                    inner: backend.lsp_launcher(),
                    safe_mode: ws.safe_mode.clone(),
                    local: backend.info().remote.is_none(),
                });
                let manager = Arc::new(LspManager::with_launcher(root.clone(), launcher));
                // Language packs register their servers (PHP: `commands::php::sync_lsp_server`).
                for config in self.registered.lock().expect("lsp lock").iter().cloned() {
                    manager.register_server(config);
                }
                // Catalog servers are planned where the project is: a remote host scans and
                // probes in the agent, so it is asked in the background.
                if backend.info().is_local() {
                    crate::commands::langservers::register_enabled(&manager, ws);
                }
                manager
            },
        );
        if let Some(old) = created.replaced {
            tauri::async_runtime::spawn(async move { old.shutdown_all().await });
        }
        if created.new {
            if !backend.info().is_local() {
                let (app, manager) = (app.clone(), manager.clone());
                tauri::async_runtime::spawn_blocking(move || {
                    use tauri::Manager;
                    crate::commands::langservers::register_enabled(
                        &manager,
                        &app.state::<AppState>(),
                    );
                    let _ = tauri::Emitter::emit(&app, "langservers://changed", ());
                });
            }
            forward_events(app.clone(), &manager);
        }
        Ok(manager)
    }
}

/// What [`current_or_create`] did besides returning the value.
struct Created<T> {
    /// The value was made by this call (and is now the current one).
    new: bool,
    /// The value it replaced, to shut down.
    replaced: Option<Arc<T>>,
}

/// The current value of `slot` when `fits`, else a new one from `create`. `create` runs
/// without the lock held (it scans the project and probes tools), so other requests are not
/// blocked meanwhile; when one of them installed a fitting value first, that one wins.
fn current_or_create<T>(
    slot: &Mutex<Option<Arc<T>>>,
    fits: impl Fn(&T) -> bool,
    create: impl FnOnce() -> Arc<T>,
) -> (Arc<T>, Created<T>) {
    let unchanged = || Created {
        new: false,
        replaced: None,
    };
    if let Some(m) = slot.lock().expect("lsp lock").as_ref().filter(|m| fits(m)) {
        return (m.clone(), unchanged());
    }
    let made = create();
    let mut current = slot.lock().expect("lsp lock");
    if let Some(m) = current.as_ref().filter(|m| fits(m)) {
        return (m.clone(), unchanged());
    }
    let replaced = current.replace(made.clone());
    (
        made,
        Created {
            new: true,
            replaced,
        },
    )
}

/// Refuses, in Safe Mode, language servers that would run project code: binaries inside
/// the project (`node_modules/.bin`, `vendor/bin`) and servers that execute project files
/// (`forge_trust::SERVERS_RUNNING_PROJECT_CODE`). Other servers start as usual, clangd
/// without the compilers it would query (`forge_trust::safe_server_args`), and none of
/// them finds its tools in the project's folder on Windows (`forge_trust::SAFE_SERVER_ENV`).
struct SafeModeLauncher {
    inner: Arc<dyn forge_lsp::ServerLauncher>,
    safe_mode: forge_trust::SafeMode,
    /// Bare commands are looked up on this machine's `PATH` (local projects only).
    local: bool,
}

impl SafeModeLauncher {
    fn refused(&self, config: &LspServerConfig, root: &Path) -> bool {
        if !self.safe_mode.is_on() {
            return false;
        }
        let resolved = self
            .local
            .then(|| forge_lsp::find_on_path(&config.command))
            .flatten();
        forge_trust::server_runs_project_code(&config.id)
            || forge_trust::runs_project_program(root, &config.command, &config.args)
            || resolved
                .is_some_and(|p| forge_trust::runs_project_program(root, &p.to_string_lossy(), &[]))
    }
}

impl forge_lsp::ServerLauncher for SafeModeLauncher {
    fn launch<'a>(
        &'a self,
        config: &'a LspServerConfig,
        root: &'a Path,
    ) -> futures_util::future::BoxFuture<'a, Result<forge_lsp::ServerIo>> {
        if self.refused(config, root) {
            let name = config.name.clone().unwrap_or_else(|| config.id.clone());
            return Box::pin(async move {
                Err(ForgeError::Other(forge_trust::refusal(&format!(
                    "The language server {name}"
                ))))
            });
        }
        if self.safe_mode.is_on() {
            let mut held = config.clone();
            if let Some(args) =
                forge_trust::safe_server_args(&config.id, &config.command, &config.args)
            {
                held.args = args;
            }
            let (name, value) = forge_trust::SAFE_SERVER_ENV;
            held.env.insert(name.into(), value.into());
            return Box::pin(async move { self.inner.launch(&held, root).await });
        }
        self.inner.launch(config, root)
    }
}

/// Workspace-relative, `/`-separated path for the UI (absolute if outside the project).
pub(crate) fn to_ui_path(root: &Path, abs: &Path) -> String {
    match abs.strip_prefix(root) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        // Windows spells one file many ways (`\\?\C:\…`, `c:\…`): compare them as text.
        Err(_) => forge_core::paths::relative_to(&root.to_string_lossy(), &abs.to_string_lossy())
            .unwrap_or_else(|| abs.display().to_string()),
    }
}

fn forward_events(app: AppHandle, manager: &Arc<LspManager>) {
    let mut rx = manager.subscribe();
    let weak = Arc::downgrade(manager);
    tauri::async_runtime::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            let Some(manager) = weak.upgrade() else { break };
            match event {
                LspEvent::Diagnostics {
                    server_id,
                    uri,
                    diagnostics,
                    ..
                } => {
                    let Some(abs) = forge_lsp::uri_to_path(&uri) else {
                        continue;
                    };
                    // Several servers may report on one file; send all of them.
                    let merged = manager.merge_diagnostics(&server_id, &uri, diagnostics);
                    let event = DiagnosticsEvent {
                        path: to_ui_path(manager.root(), &abs),
                        diagnostics: merged.iter().map(EditorDiagnostic::from).collect(),
                    };
                    // Guests of a Code With Me session see the host's diagnostics.
                    crate::commands::collab::on_diagnostics(&app, &event.path, &event.diagnostics);
                    let _ = app.emit("lsp://diagnostics", event);
                }
                LspEvent::State { .. } => {
                    let _ = app.emit("lsp://status", manager.statuses());
                }
                LspEvent::Log { .. } => {}
                LspEvent::ApplyEdit { label, edit, .. } => {
                    let mut edit = forge_lsp::model::workspace_edit(&edit);
                    edit.map_paths(|p| to_ui_path(manager.root(), Path::new(p)));
                    let _ = app.emit("lsp://apply-edit", ApplyEditEvent { label, edit });
                }
            }
        }
    });
}

struct Ctx {
    manager: Arc<LspManager>,
    abs: PathBuf,
}

impl Ctx {
    fn new(path: &str, app: &AppHandle, lsp: &LspState, ws: &AppState) -> Result<Self> {
        let manager = lsp.manager(app, ws)?;
        let abs = ws.backend()?.resolve(path)?;
        Ok(Ctx { manager, abs })
    }

    fn relativize(&self, mut locs: Vec<EditorLocation>) -> Vec<EditorLocation> {
        for l in &mut locs {
            l.path = to_ui_path(self.manager.root(), Path::new(&l.path));
        }
        locs
    }
}

#[tauri::command]
pub async fn lsp_did_open(
    path: String,
    text: String,
    language_id: Option<String>,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<()> {
    if let Some(guest) = guest_session(&app) {
        // The host's servers read the file's current text themselves.
        let _ = text;
        return guest_lsp::<serde_json::Value>(&guest, LspQuery::Sync { path })
            .await
            .map(drop);
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    // The editor's file type routes files the extension does not (`artisan`, overrides);
    // an empty one forgets it (no type), a missing one keeps what is known.
    if let Some(language) = language_id.as_deref() {
        c.manager
            .set_document_language(&c.abs, Some(language).filter(|l| !l.is_empty()));
    }
    c.manager.did_open(&c.abs, &text).await
}

#[tauri::command]
pub async fn lsp_did_change(
    path: String,
    text: String,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<()> {
    if guest_session(&app).is_some() {
        // Edits reach the host through the shared document; every request below makes the
        // host's servers read its current text first.
        let _ = (path, text);
        return Ok(());
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager.did_change(&c.abs, &text).await
}

#[tauri::command]
pub async fn lsp_did_save(
    path: String,
    text: String,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<()> {
    if guest_session(&app).is_some() {
        let _ = (path, text);
        return Ok(());
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager.did_save(&c.abs, &text)
}

#[tauri::command]
pub async fn lsp_did_close(
    path: String,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<()> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp::<serde_json::Value>(&guest, LspQuery::Close { path })
            .await
            .map(drop);
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager.did_close(&c.abs)
}

#[tauri::command]
pub async fn lsp_hover(
    path: String,
    line: u32,
    character: u32,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Option<EditorHover>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::Hover {
                path,
                line,
                character,
            },
        )
        .await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager
        .hover(&c.abs, Position::new(line, character))
        .await
}

#[tauri::command]
pub async fn lsp_completion(
    path: String,
    line: u32,
    character: u32,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Option<EditorCompletionList>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::Completion {
                path,
                line,
                character,
            },
        )
        .await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager
        .completion(&c.abs, Position::new(line, character))
        .await
}

#[tauri::command]
pub async fn lsp_completion_resolve(
    path: String,
    item: Value,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Option<EditorCompletionItem>> {
    if let Some(guest) = guest_session(&app) {
        let item = item.to_string();
        return guest_lsp(&guest, LspQuery::CompletionResolve { path, item }).await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager.completion_resolve(&c.abs, item).await
}

#[tauri::command]
pub async fn lsp_definition(
    path: String,
    line: u32,
    character: u32,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<EditorLocation>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::Definition {
                path,
                line,
                character,
            },
        )
        .await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    let locs = c
        .manager
        .definition(&c.abs, Position::new(line, character))
        .await?;
    Ok(c.relativize(locs))
}

#[tauri::command]
pub async fn lsp_references(
    path: String,
    line: u32,
    character: u32,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<EditorLocation>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::References {
                path,
                line,
                character,
            },
        )
        .await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    let locs = c
        .manager
        .references(&c.abs, Position::new(line, character))
        .await?;
    Ok(c.relativize(locs))
}

#[tauri::command]
pub async fn lsp_document_symbols(
    path: String,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<EditorSymbol>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(&guest, LspQuery::DocumentSymbols { path }).await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager.document_symbols(&c.abs).await
}

#[tauri::command]
pub async fn lsp_signature_help(
    path: String,
    line: u32,
    character: u32,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Option<EditorSignatureHelp>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::SignatureHelp {
                path,
                line,
                character,
            },
        )
        .await;
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager
        .signature_help(&c.abs, Position::new(line, character))
        .await
}

/// Reformat Code through the file's server. `language_id` (the file type) selects the code
/// style options the server gets in its settings (`typescript.format`, `Lua.format`, …).
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn lsp_format(
    path: String,
    tab_size: Option<u32>,
    insert_spaces: Option<bool>,
    language_id: Option<String>,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<TextEdit>> {
    if let Some(guest) = guest_session(&app) {
        return guest_lsp(
            &guest,
            LspQuery::Format {
                path,
                tab_size: tab_size.unwrap_or(4),
                insert_spaces: insert_spaces.unwrap_or(true),
            },
        )
        .await;
    }
    let patch = language_id
        .as_deref()
        .and_then(|id| forge_codestyle::model().language_for_file_type(id))
        .map(|l| {
            forge_codestyle::lsp::settings_patch(
                &l.id,
                &crate::commands::code_style::code_style_values(&ws),
            )
        })
        .filter(|p| !p.is_null());
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    c.manager
        .format(
            &c.abs,
            tab_size.unwrap_or(4),
            insert_spaces.unwrap_or(true),
            patch.as_ref(),
        )
        .await
}

/// Inlay hints of lines `start_line..=end_line` (Settings | Editor | Inlay Hints): asked
/// from the file's servers, grouped and filtered by the settings in
/// `forge_codeintel::inlay`. `text` is the editor's document, `language_id` its file type.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn lsp_inlay_hints(
    path: String,
    start_line: u32,
    end_line: u32,
    text: String,
    language_id: Option<String>,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<EditorInlayHint>> {
    let filter = {
        let settings = ws.read_settings();
        InlayFilter::from_settings(language_id.as_deref(), |k| settings.get_bool(k))
    };
    if !filter.language_enabled || !(filter.parameter_names || filter.types || filter.return_types)
    {
        return Ok(Vec::new());
    }
    let c = Ctx::new(&path, &app, &lsp, &ws)?;
    let range = forge_lsp::lsp_types::Range::new(
        Position::new(start_line, 0),
        Position::new(end_line.saturating_add(1), 0),
    );
    let raw = c
        .manager
        .inlay_hints(&c.abs, range)
        .await
        .into_iter()
        .map(raw_inlay_hint)
        .collect();
    Ok(inlay::editor_hints(raw, &text, &filter))
}

fn raw_inlay_hint(h: InlayHint) -> RawInlayHint {
    RawInlayHint {
        line: h.position.line,
        character: h.position.character,
        label: match h.label {
            InlayHintLabel::String(s) => s,
            InlayHintLabel::LabelParts(parts) => parts.into_iter().map(|p| p.value).collect(),
        },
        kind: h.kind.map(|k| if k == InlayHintKind::TYPE { 1 } else { 2 }),
        padding_left: h.padding_left.unwrap_or(false),
        padding_right: h.padding_right.unwrap_or(false),
        tooltip: h.tooltip.map(|t| match t {
            InlayHintTooltip::String(s) => s,
            InlayHintTooltip::MarkupContent(m) => m.value,
        }),
    }
}

/// Status of every registered server (for the status bar).
#[tauri::command]
pub fn lsp_status(
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<ServerStatus>> {
    // The host runs the language servers of a guest's project.
    if guest_session(&app).is_some() {
        return Ok(vec![]);
    }
    match lsp.manager(&app, &ws) {
        Ok(m) => Ok(m.statuses()),
        // No project open yet: nothing is running.
        Err(ForgeError::Other(_)) => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// The log of language server `id` (Settings | Languages & Frameworks | Language Servers):
/// how Forge started it, its stderr and log messages, start errors and exits. The
/// php-lsp row of that page names the PHP pack's server.
#[tauri::command]
pub fn lsp_server_log(
    id: String,
    app: AppHandle,
    lsp: State<'_, LspState>,
    ws: State<'_, AppState>,
) -> Result<Vec<String>> {
    if guest_session(&app).is_some() {
        return Ok(vec![]);
    }
    let id = if id == forge_backend::langservers::BUILTIN_PHP_ROW {
        crate::commands::php::PHP_SERVER_ID.to_string()
    } else {
        id
    };
    match lsp.manager(&app, &ws) {
        Ok(m) => Ok(m.server_log(&id)),
        Err(ForgeError::Other(_)) => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// Register a server config at runtime (used by language packs and plugins).
#[tauri::command]
pub fn lsp_register_server(config: LspServerConfig, lsp: State<'_, LspState>) -> Result<()> {
    if config.command.trim().is_empty() || config.file_extensions.is_empty() {
        return Err(ForgeError::Other(
            "a language server needs a command and file extensions".into(),
        ));
    }
    lsp.register_server(config);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Remembers what it was asked to start, and starts nothing.
    #[derive(Default)]
    struct Seen(Mutex<Vec<LspServerConfig>>);

    impl forge_lsp::ServerLauncher for Seen {
        fn launch<'a>(
            &'a self,
            config: &'a LspServerConfig,
            _root: &'a Path,
        ) -> futures_util::future::BoxFuture<'a, Result<forge_lsp::ServerIo>> {
            self.0.lock().unwrap().push(config.clone());
            Box::pin(async { Err(ForgeError::Other("not started".into())) })
        }
    }

    #[test]
    fn safe_mode_holds_servers_back_or_starts_them_restricted() {
        let seen = Arc::new(Seen::default());
        let safe_mode = forge_trust::SafeMode::default();
        let launcher = SafeModeLauncher {
            inner: seen.clone(),
            safe_mode: safe_mode.clone(),
            local: false,
        };
        let server = |id: &str, args: &[&str]| LspServerConfig {
            id: id.into(),
            command: format!("/usr/bin/{id}"),
            args: args.iter().map(|a| a.to_string()).collect(),
            ..LspServerConfig::default()
        };
        let clangd = server("clangd", &["--query-driver=/usr/bin/gcc", "--clang-tidy"]);
        let root = Path::new("/home/me/app");
        let start = |config: &LspServerConfig| {
            let before = seen.0.lock().unwrap().len();
            let launch = forge_lsp::ServerLauncher::launch(&launcher, config, root);
            let error = tauri::async_runtime::block_on(launch)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            let started = seen.0.lock().unwrap().get(before).cloned();
            (started, error)
        };

        // A trusted project: as configured.
        assert_eq!(start(&clangd).0, Some(clangd.clone()));

        safe_mode.set(true);
        let (started, _) = start(&clangd);
        let started = started.expect("clangd starts in Safe Mode");
        assert_eq!(started.args, ["--clang-tidy"]);
        let (name, value) = forge_trust::SAFE_SERVER_ENV;
        assert_eq!(started.env.get(name).map(String::as_str), Some(value));
        // Servers that run project code, and binaries of the project, do not start.
        for id in [
            "lua-language-server",
            "deno",
            "basedpyright",
            "rust-analyzer",
        ] {
            let (started, error) = start(&server(id, &[]));
            assert_eq!(started, None, "{id}");
            assert!(error.contains("Safe Mode"), "{error}");
        }
        let local = LspServerConfig {
            command: "/home/me/app/node_modules/.bin/pyright-langserver".into(),
            ..server("pyright", &["--stdio"])
        };
        assert_eq!(start(&local).0, None);
        assert!(start(&server("pyright", &["--stdio"])).0.is_some());
    }

    #[test]
    fn the_manager_is_created_without_holding_the_lock() {
        let slot: Mutex<Option<Arc<String>>> = Mutex::new(Some(Arc::new("old".into())));
        let (made, created) = current_or_create(
            &slot,
            |m| m == "new",
            || {
                // Scanning the project must not block other requests.
                assert!(slot.try_lock().is_ok(), "the lock is held while creating");
                Arc::new("new".into())
            },
        );
        assert_eq!(*made, "new");
        assert!(created.new);
        assert_eq!(created.replaced.as_deref().map(String::as_str), Some("old"));
        let (again, created) = current_or_create(&slot, |m| m == "new", || unreachable!());
        assert!(Arc::ptr_eq(&made, &again) && !created.new);

        // Another request installed a fitting manager meanwhile: it wins.
        let (won, created) = current_or_create(
            &slot,
            |m| m == "other",
            || {
                *slot.lock().unwrap() = Some(Arc::new("other".into()));
                Arc::new("other".into())
            },
        );
        assert!(Arc::ptr_eq(&won, slot.lock().unwrap().as_ref().unwrap()));
        assert!(!created.new && created.replaced.is_none());
    }

    #[test]
    fn ui_paths_are_relative_with_forward_slashes() {
        let root = Path::new("/p/shop");
        assert_eq!(
            to_ui_path(root, Path::new("/p/shop/app/Models/User.php")),
            "app/Models/User.php"
        );
        assert_eq!(to_ui_path(root, Path::new("/stubs/a.php")), "/stubs/a.php");
    }

    #[test]
    fn registered_servers_replace_by_id() {
        let state = LspState::default();
        let cfg = |cmd: &str| LspServerConfig {
            id: "x".into(),
            name: None,
            language_ids: vec![],
            file_extensions: vec!["x".into()],
            command: cmd.into(),
            args: vec![],
            initialization_options: Value::Null,
            settings: Value::Null,
            ..Default::default()
        };
        state.register_server(cfg("a"));
        state.register_server(cfg("b"));
        state.register_server(cfg("b"));
        {
            let registered = state.registered.lock().unwrap();
            assert_eq!(registered.len(), 1);
            assert_eq!(registered[0].command, "b");
        }
        state.unregister_server("x");
        assert!(state.registered.lock().unwrap().is_empty());
    }
}
