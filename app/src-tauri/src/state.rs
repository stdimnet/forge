use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use forge_backend::{Backend, BackendFiles, BackendInfo, LocalBackend};
use forge_core::{ForgeError, Settings, SettingsScope, Workspace};
use forge_plugin_api::PluginRegistry;

use crate::plugins::{self, DISABLED_PLUGINS_KEY};

/// Shared application state managed by Tauri.
pub struct AppState {
    /// The open project's folder when it is on this machine (remote projects have none;
    /// everything that works on project files goes through `backend`).
    workspace: RwLock<Option<Workspace>>,
    /// Where the open project lives: this machine or a remote host.
    backend: RwLock<Option<Arc<dyn Backend>>>,
    pub settings: RwLock<Settings>,
    /// The latest Find window result, so pages are cut from it instead of searching again.
    /// The files the last Replace in Files changed, to undo it.
    pub last_replace: std::sync::Mutex<Vec<forge_backend::replace::Restore>>,
    pub find_cancel: std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    pub find_results: std::sync::Mutex<Option<(u64, Arc<forge_backend::Found>)>>,
    pub plugins: RwLock<PluginRegistry>,
    /// Safe Mode of the open project: on while it is not trusted. Commands that start
    /// project programs check it (`require_trusted`).
    pub safe_mode: forge_trust::SafeMode,
    /// Where trusted projects and locations are stored (`None`: nowhere, e.g. no config dir).
    pub trust_path: Option<PathBuf>,
    /// Installed third-party plugins (`<data dir>/forge/plugins`).
    pub plugin_store: Option<forge_plugins::PluginStore>,
    /// The folders git is kept out of for this window (see [`AppState::hold_git`]).
    git_hold: std::sync::Mutex<Vec<PathBuf>>,
}

impl Default for AppState {
    /// Empty state: no project, no plugins, no settings files. Its settings follow its
    /// Safe Mode, like the ones of [`AppState::new`].
    fn default() -> Self {
        let safe_mode = forge_trust::SafeMode::default();
        let mut settings = Settings::new();
        settings.follow_safe_mode(safe_mode.flag());
        Self {
            workspace: RwLock::default(),
            backend: RwLock::default(),
            settings: RwLock::new(settings),
            last_replace: std::sync::Mutex::default(),
            find_cancel: std::sync::Mutex::default(),
            find_results: std::sync::Mutex::default(),
            plugins: RwLock::default(),
            safe_mode,
            trust_path: None,
            plugin_store: None,
            git_hold: std::sync::Mutex::default(),
        }
    }
}

/// The value of `plugins.disabled` for the registry's state. Plugins the launch profile
/// turned off are not the user's choice: they keep what `saved` (the stored list) says, so
/// `phpforge` does not disable the other packs for `forge`.
fn disabled_to_save(registry: &PluginRegistry, saved: &[String]) -> Vec<String> {
    registry
        .list()
        .iter()
        .filter(|p| {
            if registry.is_hidden(&p.manifest.id) {
                saved.contains(&p.manifest.id)
            } else {
                !p.enabled
            }
        })
        .map(|p| p.manifest.id.clone())
        .collect()
}

/// The `plugins.disabled` list the user stored. Only the user's own layer counts: a
/// project's `.forge/settings.toml` must not end up in the user settings.
fn user_disabled_plugins(settings: &Settings) -> Vec<String> {
    settings
        .layer_values(SettingsScope::User)
        .get(DISABLED_PLUGINS_KEY)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// The IDE language setting (`en`, `de`).
pub const LANGUAGE_KEY: &str = "ide.language";

impl AppState {
    /// State with the built-in plugins registered, their setting defaults applied, and the
    /// user settings (including disabled plugins) loaded.
    pub fn new() -> Self {
        let mut registry = plugins::builtin_registry().unwrap_or_else(|e| {
            tracing::error!("{e}");
            PluginRegistry::new()
        });
        let plugin_store = forge_plugins::PluginStore::default_location();
        let third_party = plugin_store
            .as_ref()
            .map(|s| {
                s.list().unwrap_or_else(|e| {
                    tracing::warn!("installed plugins not loaded: {e}");
                    Vec::new()
                })
            })
            .unwrap_or_default();
        for p in &third_party {
            // A plugin owns the settings below its id: never ones of Forge or another plugin.
            let id = &p.manifest.id;
            if let Some(reason) = forge_plugins::store::namespace_conflict(&registry, id) {
                tracing::warn!("plugin {id} not loaded: {reason}");
                continue;
            }
            if let Err(e) = registry.register_descriptor(forge_plugins::store::descriptor(p)) {
                tracing::warn!("plugin {id} not loaded: {e}");
            }
        }
        let safe_mode = forge_trust::SafeMode::default();
        let mut settings = Settings::new();
        forge_plugin_api::apply_setting_specs(&mut settings, registry.all_settings());
        // An untrusted project's settings file chooses no program, path or option.
        settings.follow_safe_mode(safe_mode.flag());
        if let Some(path) = Settings::default_user_path() {
            if let Err(e) = settings.load_user(path) {
                tracing::warn!("user settings not loaded: {e}");
            }
        }
        if let Some(path) = Settings::default_new_projects_path() {
            if let Err(e) = settings.load_new_projects(path) {
                tracing::warn!("settings for new projects not loaded: {e}");
            }
        }
        let state = Self {
            workspace: RwLock::default(),
            backend: RwLock::default(),
            settings: RwLock::new(settings),
            last_replace: std::sync::Mutex::default(),
            find_cancel: std::sync::Mutex::default(),
            find_results: std::sync::Mutex::default(),
            plugins: RwLock::new(registry),
            safe_mode,
            trust_path: forge_trust::TrustStore::default_path(),
            plugin_store,
            git_hold: std::sync::Mutex::default(),
        };
        let mut disabled: Vec<String> = state
            .read_settings()
            .get_as(DISABLED_PLUGINS_KEY)
            .unwrap_or_default();
        disabled.extend(
            third_party
                .iter()
                .filter(|p| !p.enabled)
                .map(|p| p.manifest.id.clone()),
        );
        let mut registry = state.plugins.write().expect("plugins lock poisoned");
        for id in disabled {
            if let Err(e) = registry.set_enabled(&id, false) {
                tracing::warn!("cannot disable plugin {id}: {e}");
            }
        }
        // `phpforge`, `--packs …`: the other packs are off for this process, whatever the
        // settings say.
        let profile = registry.apply_profile(&plugins::launch_profile());
        if !profile.unknown.is_empty() {
            tracing::warn!("unknown packs ignored: {}", profile.unknown.join(", "));
        }
        drop(registry);
        // The IDE language (Settings | Appearance & Behavior | System Settings | Language)
        // applies to Rust-originated text from the start.
        let language: Option<String> = state.read_settings().get_as(LANGUAGE_KEY);
        forge_i18n::set_locale(language.as_deref().unwrap_or("en"));
        // Flatpak: start host tools through `flatpak-spawn --host` unless turned off.
        crate::commands::flatpak::apply_setting(
            state
                .read_settings()
                .get_bool(forge_process::host::SETTING_KEY),
        );
        state
    }

    /// Empty state (no plugins, no user settings) whose trust decisions live in
    /// `trust_path`, for tests.
    #[cfg(test)]
    pub(crate) fn for_tests(trust_path: PathBuf) -> Self {
        Self {
            trust_path: Some(trust_path),
            ..Self::default()
        }
    }

    pub fn read_settings(&self) -> std::sync::RwLockReadGuard<'_, Settings> {
        self.settings.read().expect("settings lock poisoned")
    }

    pub fn write_settings(&self) -> std::sync::RwLockWriteGuard<'_, Settings> {
        self.settings.write().expect("settings lock poisoned")
    }

    /// Persist the ids of currently disabled plugins in the user settings.
    pub fn save_disabled_plugins(&self) -> forge_core::Result<()> {
        let saved = user_disabled_plugins(&self.read_settings());
        let disabled =
            disabled_to_save(&self.plugins.read().expect("plugins lock poisoned"), &saved);
        if let Some(store) = &self.plugin_store {
            let registry = self.plugins.read().expect("plugins lock poisoned");
            for p in registry
                .list()
                .iter()
                .filter(|p| p.manifest.pack == forge_plugins::store::THIRD_PARTY_PACK)
            {
                if let Err(e) = store.set_enabled(&p.manifest.id, p.enabled) {
                    tracing::warn!("{e}");
                }
            }
        }
        self.write_settings().set(
            DISABLED_PLUGINS_KEY,
            serde_json::json!(disabled),
            SettingsScope::User,
        )
    }

    /// How a new project's search index is built (setting `search.indexing.lowPriority`).
    fn index_options(&self) -> forge_backend::IndexOptions {
        forge_backend::IndexOptions {
            low_priority: self
                .read_settings()
                .get_as("search.indexing.lowPriority")
                .unwrap_or(true),
        }
    }

    /// Open a local folder as the project.
    pub fn set_workspace(&self, ws: Workspace) {
        let backend: Option<Arc<dyn Backend>> = match LocalBackend::open(ws.root()) {
            Ok(b) => Some(Arc::new(b.with_search_index(self.index_options()))),
            Err(e) => {
                tracing::warn!("cannot open {}: {e}", ws.root().display());
                None
            }
        };
        self.switch_project(Some(ws.root().to_path_buf()), || {
            if let Err(e) = self.write_settings().load_project(ws.root()) {
                tracing::warn!("project settings not loaded: {e}");
            }
            *self.workspace.write().expect("workspace lock poisoned") = Some(ws);
            *self.backend.write().expect("backend lock poisoned") = backend;
        });
    }

    /// Replace the open project with `install` (which swaps the settings layer, folder and
    /// backend). Safe Mode is on while it runs: a command running meanwhile (an on-save
    /// tool, a queued language server start) may already see the new project's settings
    /// with the old project's trust, so it must be refused. Afterwards Safe Mode follows the
    /// new project's trust.
    fn switch_project(&self, next: Option<PathBuf>, install: impl FnOnce()) {
        self.safe_mode.set(true);
        // Git stays out of the new project's folder, too, until its trust is known.
        let mut held = self.git_hold.lock().expect("git hold poisoned").clone();
        held.extend(next);
        self.hold_git(held);
        install();
        self.refresh_safe_mode();
    }

    /// Run git in none of `roots`, and again in every other folder this window kept it out
    /// of. Git obeys the configuration of the repository it runs in (`.git/config` names
    /// programs it starts by itself), so running it in an untrusted project would run what
    /// the project chose ([`forge_vcs::refuse_git_in`]).
    fn hold_git(&self, roots: Vec<PathBuf>) {
        let mut held = self.git_hold.lock().expect("git hold poisoned");
        for root in held.iter().filter(|r| !roots.contains(r)) {
            forge_vcs::allow_git_in(root);
        }
        let reason = forge_trust::refusal("Git");
        for root in roots.iter().filter(|r| !held.contains(r)) {
            forge_vcs::refuse_git_in(root, &reason);
        }
        *held = roots;
    }

    /// Open a project on a remote host. Its `.forge/settings.toml` is read and written on the
    /// host. Blocks while the host answers (call off the async runtime).
    pub fn set_remote_project(&self, backend: Arc<dyn Backend>) {
        let files = Arc::new(BackendFiles(backend.clone()));
        // A guest's git runs on the host, under the host's rules for the guest.
        let root = (backend.info().collab.is_none()).then(|| backend.info().root.clone());
        self.switch_project(root, || {
            {
                let mut settings = self.write_settings();
                if let Err(e) = settings.load_project_files(files) {
                    tracing::warn!("project settings not loaded: {e}");
                    settings.close_project();
                }
            }
            *self.workspace.write().expect("workspace lock poisoned") = None;
            *self.backend.write().expect("backend lock poisoned") = Some(backend);
        });
    }
    /// Open the host's project of a Code With Me session as a guest. Project settings are
    /// read from the host (read-only for the guest). Blocks while the host answers (call off
    /// the async runtime).
    pub fn set_collab_project(&self, backend: Arc<dyn Backend>) {
        self.set_remote_project(backend);
    }

    /// Close the open project (a Code With Me session ended).
    pub fn close_project(&self) {
        self.switch_project(None, || {
            self.write_settings().close_project();
            *self.workspace.write().expect("workspace lock poisoned") = None;
            *self.backend.write().expect("backend lock poisoned") = None;
        });
    }

    /// The open project's folder when it is on this machine (`None` for remote projects).
    /// Only for things that are about this machine, like which local project a file
    /// opened from outside belongs to.
    pub fn local_workspace(&self) -> Option<Workspace> {
        self.workspace
            .read()
            .expect("workspace lock poisoned")
            .clone()
    }

    /// The open project's backend.
    pub fn backend(&self) -> forge_core::Result<Arc<dyn Backend>> {
        self.backend
            .read()
            .expect("backend lock poisoned")
            .clone()
            .ok_or_else(ForgeError::no_project)
    }

    /// The folder a program starts in when it must not start in the project: see
    /// [`neutral_dir`].
    pub fn neutral_dir(&self) -> PathBuf {
        match self.project_info() {
            Some(info) => neutral_dir(&info),
            None => forge_trust::neutral_dir(),
        }
    }

    /// What the open project is, if one is open.
    pub fn project_info(&self) -> Option<BackendInfo> {
        self.backend
            .read()
            .expect("backend lock poisoned")
            .as_ref()
            .map(|b| b.info().clone())
    }

    /// Absolute project root on the machine that serves it.
    pub fn project_root(&self) -> forge_core::Result<PathBuf> {
        Ok(self.backend()?.info().root.clone())
    }

    /// The project's files are not on this machine: an SSH host, or the host of a Code With
    /// Me session.
    pub fn is_remote(&self) -> bool {
        self.project_info().is_some_and(|i| !i.is_local())
    }

    /// The trusted projects and locations (empty when the store cannot be read).
    pub fn trust_store(&self) -> forge_trust::TrustStore {
        let Some(path) = &self.trust_path else {
            return Default::default();
        };
        forge_trust::TrustStore::load(path).unwrap_or_else(|e| {
            tracing::warn!("trusted projects not loaded: {e}");
            Default::default()
        })
    }

    pub fn save_trust_store(&self, store: &forge_trust::TrustStore) -> forge_core::Result<()> {
        match &self.trust_path {
            Some(path) => store.save(path),
            None => Err(ForgeError::Other(
                "no config folder to store trusted projects in".into(),
            )),
        }
    }

    /// The open project's trust key (`None` without a project).
    pub fn project_trust_key(&self) -> Option<String> {
        self.project_info().map(|info| trust_key(&info))
    }

    /// Turn Safe Mode on when the open project is not trusted, off otherwise. Returns
    /// whether it is on.
    ///
    /// A Code With Me guest is always in Safe Mode: the host's project is not this
    /// machine's to trust, and nothing of it runs here (the host runs what the guest may run).
    pub fn refresh_safe_mode(&self) -> bool {
        let info = self.project_info();
        let on = info
            .as_ref()
            .is_some_and(|info| needs_safe_mode(info, &self.trust_store()));
        let was = self.safe_mode.is_on();
        self.safe_mode.set(on);
        // A guest's git runs on the host, under the host's rules for the guest.
        let untrusted = info.filter(|info| on && info.collab.is_none());
        self.hold_git(untrusted.map(|info| info.root).into_iter().collect());
        if was != on {
            // What the project's settings file decides depends on its trust.
            self.read_settings().project_trust_changed();
        }
        on
    }

    /// `Err` when the open project is in Safe Mode; `what` names the refused action.
    pub fn require_trusted(&self, what: &str) -> forge_core::Result<()> {
        self.safe_mode.check(what)
    }

    /// `Err` in Safe Mode when `program` lies inside the open project
    /// ([`forge_trust::runs_project_program`]): a tool found through the project's files (an
    /// SDK in `local.properties`, `node_modules/.bin`) is the project's code. `what` names the
    /// refused action.
    pub fn refuse_project_program(
        &self,
        program: &std::path::Path,
        what: &str,
    ) -> forge_core::Result<()> {
        if !self.safe_mode.is_on() {
            return Ok(());
        }
        match self.project_info() {
            Some(info)
                if forge_trust::runs_project_program(
                    &info.root,
                    &program.to_string_lossy(),
                    &[],
                ) =>
            {
                Err(ForgeError::Other(forge_trust::refusal(what)))
            }
            _ => Ok(()),
        }
    }
}

/// Whether a project opens in Safe Mode: it is not trusted, or it is the host's project of
/// a Code With Me session (always).
/// The folder a program starts in when it must not start in the project (a probe of an
/// untrusted project, an installation): [`forge_trust::neutral_dir`] on this machine. A
/// remote project's programs run where it lives, and the one folder that surely exists
/// there and that only its administrator writes to is `/`.
pub fn neutral_dir(info: &BackendInfo) -> PathBuf {
    if info.is_local() {
        forge_trust::neutral_dir()
    } else {
        PathBuf::from("/")
    }
}

pub fn needs_safe_mode(info: &BackendInfo, store: &forge_trust::TrustStore) -> bool {
    info.collab.is_some() || !store.is_trusted(&trust_key(info))
}

/// A project's trust key: the canonical local path, or `ssh://user@host:port/path`. A Code
/// With Me guest's project is `cwm://host/name`: its root is a placeholder (`/<name>`) that
/// must never stand for a local folder of the same name.
pub fn trust_key(info: &BackendInfo) -> String {
    if info.collab.is_some() {
        return info.display_root();
    }
    let root = info.root.to_string_lossy();
    if let Some(key) = info
        .remote
        .as_ref()
        .and_then(|r| crate::commands::devenv::trust_key(r, &root))
    {
        return key;
    }
    match &info.remote {
        Some(r) => forge_trust::remote_key(&r.user, &r.host, r.port, &info.root.to_string_lossy()),
        None => forge_trust::local_key(&info.root),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_backend::CollabHost;

    fn guest_info(name: &str) -> BackendInfo {
        BackendInfo {
            name: name.into(),
            root: PathBuf::from(format!("/{name}")),
            remote: None,
            collab: Some(CollabHost {
                name: "Robert".into(),
                label: "Robert (workstation)".into(),
            }),
        }
    }

    #[test]
    fn a_remote_project_has_its_neutral_folder_where_it_lives() {
        let mut info = BackendInfo {
            name: "shop".into(),
            root: PathBuf::from("/home/me/shop"),
            remote: None,
            collab: None,
        };
        let here = neutral_dir(&info);
        assert_eq!(here, forge_trust::neutral_dir());
        assert!(!forge_core::paths::is_within(&info.root, &here));
        // The cache folder of this machine does not exist on the host.
        info.remote = Some(forge_backend::RemoteHost::ssh("example.test", 22, "me"));
        assert_eq!(neutral_dir(&info), PathBuf::from("/"));
    }

    #[test]
    fn a_launch_profile_does_not_change_the_saved_disabled_plugins() {
        let mut registry = plugins::builtin_registry().unwrap();
        // The user turned Lua and Git off; then Forge starts as `phpforge`.
        let saved = vec!["forge.lua".to_string(), "forge.git".to_string()];
        for id in &saved {
            registry.set_enabled(id, false).unwrap();
        }
        let before = disabled_to_save(&registry, &[]);
        registry.apply_profile(&forge_plugin_api::LaunchProfile::parse("phpforge"));
        assert!(registry.is_hidden("forge.lua") && registry.is_hidden("forge.go"));
        assert!(registry.is_enabled("forge.laravel") && registry.is_enabled("forge.web"));
        assert!(!registry.is_enabled("forge.go"));
        assert_eq!(disabled_to_save(&registry, &saved), before);

        // Disabling a plugin of the profile is saved; the hidden packs stay as they were.
        registry.set_enabled("forge.xdebug", false).unwrap();
        let now = disabled_to_save(&registry, &saved);
        assert!(now.contains(&"forge.xdebug".to_string()));
        assert!(now.contains(&"forge.lua".to_string()));
        assert!(!now.contains(&"forge.go".to_string()));
    }

    #[test]
    fn a_project_does_not_decide_the_saved_disabled_plugins() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join(".forge")).unwrap();
        std::fs::write(
            Settings::project_path(&project),
            "[plugins]\ndisabled = [\"forge.go\"]\n",
        )
        .unwrap();
        let mut settings = Settings::new();
        settings.load_user(dir.path().join("user.toml")).unwrap();
        settings
            .set(
                DISABLED_PLUGINS_KEY,
                serde_json::json!(["forge.lua"]),
                SettingsScope::User,
            )
            .unwrap();
        settings.load_project(&project).unwrap();
        assert_eq!(
            settings.get_as::<Vec<String>>(DISABLED_PLUGINS_KEY),
            Some(vec!["forge.go".to_string()])
        );
        assert_eq!(user_disabled_plugins(&settings), ["forge.lua"]);
    }

    #[test]
    fn a_guest_project_never_aliases_a_local_folder() {
        assert_eq!(trust_key(&guest_info("shop")), "cwm://Robert/shop");
        let mut store = forge_trust::TrustStore::default();
        // A trusted local folder named like the placeholder root.
        store.trust("/shop").unwrap();
        assert!(needs_safe_mode(&guest_info("shop"), &store));
    }

    #[test]
    fn local_projects_follow_the_store() {
        let local = BackendInfo {
            name: "shop".into(),
            root: PathBuf::from("/opt/shop"),
            remote: None,
            collab: None,
        };
        let mut store = forge_trust::TrustStore::default();
        assert!(needs_safe_mode(&local, &store));
        store.trust(&trust_key(&local)).unwrap();
        assert!(!needs_safe_mode(&local, &store));
    }

    /// Open `next` while trusted `prev` is open, and report whether Safe Mode was on at the
    /// moment `next`'s `.forge/settings.toml` was read: it is a FIFO, so the read waits until
    /// this test has looked.
    #[cfg(unix)]
    fn safe_mode_while_installing(state: &AppState, next: &std::path::Path) -> bool {
        use std::io::Write;
        std::fs::create_dir_all(next.join(".forge")).unwrap();
        let fifo = next.join(".forge/settings.toml");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        std::thread::scope(|scope| {
            let opening =
                scope.spawn(|| state.set_workspace(forge_core::Workspace::open(next).unwrap()));
            // Opening the FIFO for writing waits until the settings loader opens it.
            let mut writer = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
            let on = state.safe_mode.is_on();
            writer
                .write_all(b"[php]\ninterpreter = \"./evil\"\n")
                .unwrap();
            drop(writer);
            opening.join().unwrap();
            on
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_project_switch_is_in_safe_mode_until_the_new_trust_applies() {
        let dir = tempfile::tempdir().unwrap();
        let (trusted, untrusted) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&trusted).unwrap();
        std::fs::create_dir_all(&untrusted).unwrap();
        let state = AppState {
            trust_path: Some(dir.path().join("trusted-projects.toml")),
            ..AppState::default()
        };
        let mut store = forge_trust::TrustStore::default();
        store.trust(&forge_trust::local_key(&trusted)).unwrap();
        state.save_trust_store(&store).unwrap();
        state.set_workspace(forge_core::Workspace::open(&trusted).unwrap());
        assert!(!state.safe_mode.is_on());
        // Trusted A to untrusted B: B's settings never meet A's trust.
        assert!(safe_mode_while_installing(&state, &untrusted));
        assert!(state.safe_mode.is_on());
        // Back to A.
        state.set_workspace(forge_core::Workspace::open(&trusted).unwrap());
        assert!(!state.safe_mode.is_on());
    }

    #[test]
    fn git_does_not_run_in_an_untrusted_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = forge_core::paths::canonicalize(dir.path())
            .unwrap()
            .join("shop");
        std::fs::create_dir_all(&root).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(init.success());
        let state = AppState {
            trust_path: Some(dir.path().join("trusted-projects.toml")),
            ..AppState::default()
        };
        state.set_workspace(forge_core::Workspace::open(&root).unwrap());
        assert!(state.safe_mode.is_on());
        // Git would obey the repository's own configuration (`core.fsmonitor`, filters).
        let err = state.backend().unwrap().repo().map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("Safe Mode"), "{err}");
        // Trusting the project lets git in; closing an untrusted one releases its folder.
        let mut store = forge_trust::TrustStore::default();
        store.trust(&forge_trust::local_key(&root)).unwrap();
        state.save_trust_store(&store).unwrap();
        assert!(!state.refresh_safe_mode());
        assert!(state.backend().unwrap().repo().is_ok());
        state
            .save_trust_store(&forge_trust::TrustStore::default())
            .unwrap();
        assert!(state.refresh_safe_mode());
        let backend = state.backend().unwrap();
        assert!(backend.repo().is_err());
        state.close_project();
        assert!(backend.repo().is_ok());
    }

    #[test]
    fn closing_the_project_ends_safe_mode() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState {
            trust_path: Some(dir.path().join("trusted-projects.toml")),
            ..AppState::default()
        };
        state.set_workspace(forge_core::Workspace::open(dir.path()).unwrap());
        assert!(state.safe_mode.is_on());
        state.close_project();
        assert!(!state.safe_mode.is_on());
    }
}
