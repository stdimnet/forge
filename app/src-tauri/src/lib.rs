pub mod cli;
mod commands;
mod companion;
mod inspections;
mod lifecycle;
mod mouse_buttons;
mod plugins;
mod recent;
mod startup;
mod state;

use state::AppState;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_deep_link::DeepLinkExt;

/// `forge --mcp-stdio`: the stdio proxy to the running Forge's MCP server (for clients that
/// only start stdio servers). Returns the exit code, or `None` for other arguments.
pub use plugins::init_launch_profile;

pub fn mcp_stdio_main(args: &[String]) -> Option<i32> {
    commands::mcp::stdio_main(args)
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    // Invalidate Caches / Restore Default Settings of the previous session, before the
    // settings and caches are opened.
    commands::maintenance::startup();
    // An additional project window (Open Project › New Window) is an instance of its own.
    commands::project_windows::init_from_env();
    let app_state = AppState::new();
    let run_state = commands::run::RunState::new(&app_state);
    let db_state = commands::db::DbState::load(app_state.safe_mode.clone());

    let mut builder = tauri::Builder::default();
    // A second `forge …` launch ("Open With → Forge", "Open Folder in Forge") is forwarded to
    // this instance. forge:// links among its arguments arrive through the deep-link plugin's
    // event instead, so they are skipped.
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    if !commands::project_windows::is_secondary() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            // The packs a second launch asks for do not change this instance.
            let args = forge_plugin_api::profile::strip_args(argv)
                .into_iter()
                .skip(1)
                .filter(|a| !a.starts_with("forge:"));
            companion::handle_launch_args(app, args, std::path::Path::new(&cwd), false);
        }));
    }

    // Signed updates. The public key is compiled in from FORGE_UPDATER_PUBKEY.
    let mut updater = tauri_plugin_updater::Builder::new();
    if let Some(key) = commands::updates::pubkey() {
        updater = updater.pubkey(key);
    }

    builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(mouse_buttons::plugin())
        .plugin(updater.build())
        .manage(app_state)
        .manage(startup::StartupState::default())
        .manage(commands::updates::UpdatesState::default())
        .manage(companion::CompanionState::load())
        .manage(commands::mcp::McpState::default())
        .manage(commands::ai::AiState::load())
        .manage(commands::ai_editor::AiEditorState::default())
        .manage(commands::agent::AgentState::default())
        .manage(commands::agent_tasks::AgentTasksState::default())
        .manage(db_state)
        .manage(commands::db_objects::DbObjectsState::default())
        .manage(commands::forges::ForgesState::load())
        .manage(commands::code_review::CodeReviewState::default())
        .manage(commands::services::ServicesState::default())
        .manage(commands::spell::SpellState::default())
        .manage(commands::inspections::InspectionsState::default())
        .manage(commands::json_schema::JsonSchemaState::default())
        .manage(commands::composer::ComposerState::default())
        .manage(commands::vulnerabilities::VulnerabilitiesState::default())
        .manage(commands::window::DialogWindowsState::default())
        .manage(commands::light_edit::LightEditState::default())
        .on_window_event(|window, event| {
            startup::on_splash_event(window, event);
            commands::window::on_window_event(window, event);
        })
        .manage(commands::scratches::HttpClientState::default())
        .manage(std::sync::Arc::new(
            commands::web_tooling::GraphqlState::default(),
        ))
        .setup(|app| {
            app.manage(commands::debug::DebugState::new(app.handle().clone()));

            // forge:// links. Installers register the scheme; dev builds and AppImages
            // register it at runtime. Links that arrive while Forge starts are queued until
            // the workbench is ready (see `companion::dispatch`).
            #[cfg(any(windows, target_os = "linux"))]
            if (cfg!(debug_assertions) || std::env::var_os("APPIMAGE").is_some())
                && !commands::project_windows::is_secondary()
            {
                if let Err(e) = app.deep_link().register_all() {
                    tracing::warn!("cannot register the forge:// scheme: {e}");
                }
            }
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    if forge_collab::link::is_join_url(url.as_str()) {
                        if let Err(e) = companion::open_join_link(&handle, url.as_str()) {
                            tracing::warn!("ignoring session link: {e}");
                        }
                        continue;
                    }
                    match forge_open::request::parse_forge_url(url.as_str()) {
                        Ok(link) => companion::open_link(&handle, &link),
                        Err(e) => tracing::warn!("ignoring link: {e}"),
                    }
                }
            });

            // The splash window and the loading steps (settings, plugins, the project from
            // the command line or the last session, services, updates), then the workbench.
            lifecycle::install(app.handle());
            commands::project_windows::start(app.handle());
            companion::queue_startup_join(app.handle());
            startup::begin(app.handle());
            Ok(())
        })
        .manage(commands::lsp::LspState::default())
        .manage(commands::library::LibraryState::default())
        .manage(commands::workspace::WatchState::default())
        .manage(commands::remote::RemoteState::default())
        .manage(commands::collab::CollabState::default())
        .manage(commands::devenv::DevEnvState::default())
        .manage(commands::deployment::DeploymentState::default())
        .manage(commands::remote_host::RemoteHostState::default())
        .manage(commands::command_line_tools::CliToolsState::default())
        .manage(commands::lua::LuaState::default())
        .manage(commands::python::PythonState::default())
        .manage(commands::python_tools::PythonToolsState::default())
        .manage(commands::python_tools::PythonConsoleState::default())
        .manage(commands::jupyter::JupyterState::default())
        .manage(commands::project::CreateState::default())
        .manage(commands::langservers::LangServersState::default())
        .manage(commands::terminal::TerminalState::default())
        .manage(lifecycle::LifecycleState::default())
        .manage(run_state)
        .manage(commands::testing::CoverageState::default())
        .manage(commands::symfony::SymfonyState::default())
        .manage(commands::spring::SpringState::default())
        .manage(commands::gamedev::GameDevState::default())
        .manage(commands::workbench::BookmarksState::default())
        .manage(commands::local_history::LocalHistoryState::default())
        .manage(commands::clipboard::ClipboardState::default())
        .manage(commands::git_clone::CloneState::default())
        .invoke_handler(tauri::generate_handler![
            commands::workspace::workspace_open,
            lifecycle::workspace_close,
            lifecycle::project_before_close,
            commands::collab::collab_status,
            commands::collab::collab_parse_link,
            commands::collab::collab_start,
            commands::collab::collab_end,
            commands::collab::collab_link,
            commands::collab::collab_join,
            commands::collab::collab_answer_join,
            commands::collab::collab_set_permissions,
            commands::collab::collab_set_guest_permissions,
            commands::collab::collab_remove_guest,
            commands::collab::collab_regenerate_link,
            commands::collab::collab_session_log,
            commands::collab::collab_cancel_join,
            commands::collab::collab_leave,
            commands::collab::collab_ping,
            commands::collab::collab_doc_open,
            commands::collab::collab_doc_update,
            commands::collab::collab_awareness,
            commands::collab::collab_presence,
            commands::collab::collab_follow_everyone,
            commands::collab::collab_doc_close,
            commands::collab::collab_doc_sync,
            commands::collab::collab_doc_save,
            commands::collab::collab_doc_resolve_conflict,
            commands::collab::collab_relay_token_status,
            commands::collab::collab_set_relay_token,
            commands::collab::collab_test_relay,
            commands::collab::collab_run_answer,
            commands::collab::collab_share_terminal,
            commands::collab::collab_terminal_attach,
            commands::collab::collab_run_attach,
            commands::collab::collab_run_detach,
            commands::collab::collab_run_start,
            commands::collab::collab_run_stop,
            commands::collab::collab_run_input,
            commands::trust::trust_check,
            commands::trust::trust_status,
            commands::trust::trust_project,
            commands::trust::trust_locations,
            commands::trust::trust_location_add,
            commands::trust::trust_location_remove,
            commands::git_clone::forges_repositories,
            commands::git_clone::git_clone_directory_name,
            commands::git_clone::git_clone_home,
            commands::git_clone::git_clone_test,
            commands::git_clone::git_clone,
            commands::git_clone::git_clone_cancel,
            commands::git_extras::git_worktrees,
            commands::git_extras::git_worktree_add,
            commands::git_extras::git_worktree_remove,
            commands::git_extras::git_worktree_prune,
            commands::git_extras::git_worktree_lock,
            commands::git_extras::git_worktree_unlock,
            commands::git_extras::git_message_history,
            commands::git_extras::git_signing_info,
            commands::remote::remote_project_connection,
            commands::workspace::workspace_current,
            commands::workspace::workspace_recent,
            commands::workspace::fs_list_dir,
            commands::workspace::fs_read_file,
            commands::workspace::fs_write_file,
            commands::editor::fs_read_text,
            commands::editor::fs_write_text,
            commands::editor::text_prepare_save,
            commands::editor::editor_postfix_templates,
            commands::editor::editor_postfix_complete,
            commands::editor::editor_complete_statement,
            commands::editor::editor_expand_word,
            commands::clipboard::clipboard_history_add,
            commands::clipboard::clipboard_history_list,
            commands::clipboard::clipboard_history_remove,
            commands::clipboard::clipboard_history_promote,
            commands::clipboard::clipboard_read_text,
            commands::clipboard::clipboard_write_text,
            commands::templates::templates_list,
            commands::templates::templates_validate,
            commands::templates::templates_php_namespace,
            commands::templates::templates_php_directory,
            commands::templates::templates_create,
            commands::editor::editor_file_format,
            commands::editor::vcs_inspect_commit_message,
            commands::project_state::layout_load,
            commands::project_state::layout_save,
            commands::project_state::layout_default_load,
            commands::project_state::layout_default_save,
            commands::project_state::layouts_list,
            commands::project_state::layouts_save,
            commands::project_state::layouts_delete,
            commands::project_windows::project_windows_list,
            commands::project_windows::app_quit_all,
            commands::project_windows::app_exit,
            commands::project_windows::project_window_focus,
            commands::project_windows::project_window_cycle,
            commands::project_windows::project_window_open,
            commands::project_windows::project_window_new,
            commands::light_edit::light_edit_state,
            commands::light_edit::light_edit_open,
            commands::light_edit::light_edit_close,
            commands::light_edit::light_edit_activate,
            commands::light_edit::light_edit_read,
            commands::light_edit::light_edit_write,
            commands::light_edit::light_edit_open_project,
            commands::trust::trust_launch_prompt,
            commands::project_state::agent_history_list,
            commands::project_state::agent_history_load,
            commands::project_state::agent_history_save,
            commands::project_state::agent_history_delete,
            commands::workspace::fs_create_file,
            commands::workspace::fs_create_dir,
            commands::workspace::fs_rename,
            commands::workspace::fs_delete,
            commands::workspace::fs_copy,
            commands::ai::ai_complete,
            commands::ai::ai_stream,
            commands::ai::ai_cancel,
            commands::ai::ai_providers_list,
            commands::ai::ai_provider_save,
            commands::ai::ai_provider_delete,
            commands::ai::ai_provider_test,
            commands::ai::ai_models,
            commands::ai::ai_set_default,
            commands::agent_tasks::agent_tasks_list,
            commands::agent_tasks::agent_task_create,
            commands::agent_tasks::agent_task_cancel,
            commands::agent_tasks::agent_task_approve,
            commands::agent_tasks::agent_task_changes,
            commands::agent_tasks::agent_task_file_diff,
            commands::agent_tasks::agent_task_apply,
            commands::agent_tasks::agent_task_discard,
            commands::agent_tasks::agent_task_remove,
            commands::ai_editor::ai_inline_complete,
            commands::ai_editor::ai_inline_cancel,
            commands::ai_editor::ai_editor_status,
            commands::ai_editor::ai_action,
            commands::ai_editor::ai_explain,
            commands::agent::agent_list,
            commands::agent::agent_start,
            commands::agent::agent_send,
            commands::agent::agent_interrupt,
            commands::agent::agent_respond_permission,
            commands::agent::agent_stop,
            commands::settings::settings_get_all,
            commands::settings::settings_set,
            commands::flatpak::flatpak_status,
            commands::settings::settings_schema,
            commands::settings::plugins_list,
            commands::settings::launch_profile,
            commands::third_party::plugins_installed,
            commands::third_party::plugin_inspect,
            commands::third_party::plugin_install_file,
            commands::third_party::plugin_uninstall,
            commands::third_party::plugin_bundle,
            commands::third_party::icon_theme_load,
            commands::third_party::plugin_host_read_file,
            commands::third_party::plugin_host_write_file,
            commands::third_party::plugin_host_fetch,
            commands::third_party::plugin_host_run,
            commands::third_party::plugin_host_check_command,
            commands::third_party::plugin_host_setting_get,
            commands::third_party::plugin_host_setting_set,
            commands::third_party::marketplace_list,
            commands::third_party::marketplace_install,
            commands::third_party::marketplace_updates,
            commands::third_party::marketplace_token_status,
            commands::third_party::marketplace_token_set,
            commands::third_party::plugins_wanted_dismiss,
            commands::settings_sync::settings_sync_status,
            commands::settings_sync::settings_sync_now,
            commands::keymap::keymap_actions,
            commands::keymap::keymap_register_actions,
            commands::keymap::keymap_set_override,
            commands::keymap::keymap_conflicts,
            commands::keymap::keymap_find_by_shortcut,
            commands::keymap::keymap_resolve,
            commands::keymap::keymap_main_menu,
            commands::keymap::keymap_import_legacy,
            commands::color_scheme::color_scheme_state,
            commands::color_scheme::color_scheme_change,
            commands::color_scheme::color_scheme_import,
            commands::color_scheme::color_scheme_export,
            commands::vim::vim_read_rc,
            commands::settings::plugin_set_enabled,
            commands::settings::settings_search,
            commands::settings::settings_validate,
            commands::maintenance::maintenance_invalidate_model,
            commands::maintenance::maintenance_invalidate_caches,
            commands::maintenance::maintenance_restart,
            commands::maintenance::maintenance_rescan_indexes,
            commands::maintenance::settings_export_info,
            commands::maintenance::settings_export,
            commands::maintenance::settings_import_preview,
            commands::maintenance::settings_import,
            commands::maintenance::settings_restore_defaults,
            commands::lsp::lsp_did_open,
            commands::lsp::lsp_did_change,
            commands::lsp::lsp_did_save,
            commands::lsp::lsp_did_close,
            commands::lsp::lsp_hover,
            commands::lsp::lsp_completion,
            commands::lsp::lsp_completion_resolve,
            commands::lsp::lsp_definition,
            commands::lsp::lsp_references,
            commands::lsp::lsp_document_symbols,
            commands::lsp::lsp_signature_help,
            commands::lsp::lsp_format,
            commands::lsp::lsp_inlay_hints,
            commands::lsp::lsp_status,
            commands::lsp::lsp_server_log,
            commands::lsp::lsp_register_server,
            commands::codeintel::code_find_usages,
            commands::codeintel::code_highlight_usages,
            commands::codeintel::code_usage_target,
            commands::codeintel::code_navigate,
            commands::hierarchy::code_type_hierarchy,
            commands::hierarchy::code_method_hierarchy,
            commands::hierarchy::code_call_hierarchy,
            commands::hierarchy::code_call_hierarchy_calls,
            commands::codeintel::code_goto_declaration,
            commands::codeintel::code_symbol_info,
            commands::codeintel::code_external_doc,
            commands::codeintel::code_quick_definition,
            commands::codeintel::code_type_info,
            commands::codeintel::code_context_info,
            commands::codeintel::code_related,
            commands::codeintel::code_test_targets,
            commands::codeintel::code_new_test_plan,
            commands::codeintel::code_create_test,
            commands::codeintel::code_line_markers,
            commands::library::library_read,
            commands::codeintel::code_prepare_rename,
            commands::codeintel::code_rename,
            commands::codeintel::code_refactor_actions,
            commands::codeintel::code_refactor_this,
            commands::refactor::refactor_introduce_prepare,
            commands::refactor::refactor_introduce,
            commands::refactor::refactor_extract_method_prepare,
            commands::refactor::refactor_extract_method,
            commands::refactor::refactor_inline_prepare,
            commands::refactor::refactor_inline,
            commands::refactor_move::refactor_move_prepare,
            commands::refactor_move::refactor_move_class,
            commands::refactor_move::refactor_copy_class,
            commands::refactor_move::refactor_move_files,
            commands::refactor_move::refactor_safe_delete_prepare,
            commands::refactor_move::refactor_safe_delete_files,
            commands::refactor_move::refactor_change_signature_prepare,
            commands::refactor_move::refactor_change_signature,
            commands::refactor_move::refactor_make_static_prepare,
            commands::refactor_move::refactor_make_static,
            commands::refactor_move::refactor_move_members,
            commands::refactor_move::refactor_move_function,
            commands::refactor_hierarchy::refactor_hierarchy_prepare,
            commands::refactor_hierarchy::refactor_extract_interface,
            commands::refactor_hierarchy::refactor_extract_superclass,
            commands::refactor_hierarchy::refactor_pull_up,
            commands::refactor_hierarchy::refactor_push_down,
            commands::extract_component::refactor_extract_component_prepare,
            commands::extract_component::refactor_extract_component,
            commands::codeintel::code_plan_edit,
            commands::codeintel::code_apply_edit,
            commands::codeintel::code_revert_edit,
            commands::codeintel::code_context_actions,
            commands::codeintel::php_import_class,
            commands::imports::imports_optimize,
            commands::imports::imports_optimize_paths,
            commands::imports::php_imports_on_the_fly,
            commands::imports::php_import_hint,
            commands::imports::php_import_reference,
            commands::imports::code_imports_on_the_fly,
            commands::codeintel::code_resolve_action,
            commands::codeintel::code_execute_command,
            commands::langservers::langservers_list,
            commands::langservers::langservers_apply,
            commands::langservers::langservers_install,
            commands::langservers::langservers_cancel_install,
            commands::langservers::langservers_check_updates,
            commands::langservers::langservers_update,
            commands::langservers::lsp_workspace_symbols,
            commands::workspace::fs_find_files,
            commands::workspace::find_in_files,
            commands::workspace::find_in_files_paged,
            commands::workspace::find_page,
            commands::workspace::replace_preview,
            commands::workspace::replace_in_files,
            commands::workspace::undo_replace,
            commands::workbench::todo_scan,
            commands::project_structure::project_tree_list,
            commands::scopes::scopes_files,
            commands::inspections::inspections_registry,
            commands::inspections::inspections_profiles,
            commands::inspections::inspections_save,
            commands::inspections::inspections_export_profile,
            commands::inspections::inspections_import_profile,
            commands::inspections::inspections_run,
            commands::inspections::inspections_cancel,
            commands::inspections::inspections_cleanup_plan,
            commands::inspections::inspections_cleanup_apply,
            commands::inspections::inspections_apply_fix,
            commands::inspections::inspections_export_report,
            commands::scopes::scopes_test_roots,
            commands::ssr::ssr_templates,
            commands::ssr::ssr_check,
            commands::ssr::ssr_search,
            commands::ssr::ssr_replace,
            commands::stacktrace::stacktrace_analyze,
            commands::workbench::bookmarks_get,
            commands::workbench::bookmarks_apply,
            commands::search::fuzzy_filter,
            commands::search::search_rank,
            commands::search::filetypes_detect,
            commands::search::filetypes_list,
            commands::search::filetypes_override_choices,
            commands::search::filetypes_edit_overrides,
            commands::search::filetypes_template_delimiters,
            commands::search::search_find_symbols,
            commands::search::search_status,
            commands::git::git_info,
            commands::git::git_status,
            commands::git::git_show,
            commands::git::git_diff,
            commands::git::git_diff_head,
            commands::git::git_blame,
            commands::git::git_log,
            commands::git::git_commit_details,
            commands::git::git_branches,
            commands::git::git_checkout,
            commands::git::git_create_branch,
            commands::git::git_delete_branch,
            commands::git::git_merge,
            commands::git::git_rebase,
            commands::git::git_stage,
            commands::git::git_unstage,
            commands::git::git_rollback,
            commands::git::git_commit,
            commands::git::git_push,
            commands::git::git_pull,
            commands::git::git_fetch,
            commands::git::git_add_to_gitignore,
            commands::git::git_create_tag,
            commands::git::git_stash,
            commands::git::git_stash_list,
            commands::git::git_unstash,
            commands::git::git_drop_stash,
            commands::git::git_remotes,
            commands::git::git_add_remote,
            commands::git::git_remove_remote,
            commands::git::git_conflicts,
            commands::git::git_merge_file,
            commands::git::git_accept_conflict_side,
            commands::git::git_resolve_merge,
            commands::git::git_crlf_files,
            commands::git_ops::git_pull_with,
            commands::git_ops::git_pull_into,
            commands::git_ops::git_update_branch,
            commands::git_ops::git_merge_with,
            commands::git_ops::git_rebase_with,
            commands::git_ops::git_operation_state,
            commands::git_ops::git_operation_action,
            commands::git_ops::git_reset_head,
            commands::git_ops::git_tag_with,
            commands::git_ops::git_resolve_commit,
            commands::git_ops::git_edit_remote,
            commands::git_ops::git_stash_files,
            commands::git_ops::git_stash_file,
            commands::git_ops::git_stash_clear,
            commands::git_ops::git_stash_branch,
            commands::git_ops::git_shelf_list,
            commands::git_ops::git_shelve,
            commands::git_ops::git_unshelve,
            commands::git_ops::git_shelf_delete,
            commands::git_ops::git_shelf_rename,
            commands::git_ops::git_shelf_file,
            commands::git_log::git_log_actions,
            commands::git_log::git_cherry_pick,
            commands::git_log::git_revert_commits,
            commands::git_log::git_undo_commit,
            commands::git_log::git_undo_rewrite,
            commands::git_log::git_reword,
            commands::git_log::git_squash_commits,
            commands::git_log::git_drop_commits,
            commands::git_log::git_rebase_plan,
            commands::git_log::git_interactive_rebase,
            commands::git_log::git_commits_patch,
            commands::git_changes::git_changelists,
            commands::git_changes::git_changelist_create,
            commands::git_changes::git_changelist_edit,
            commands::git_changes::git_changelist_set_active,
            commands::git_changes::git_changelist_delete,
            commands::git_changes::git_changelist_move,
            commands::git_changes::git_file_hunks,
            commands::git_changes::git_commit_files,
            commands::git_changes::git_create_patch,
            commands::git_changes::git_read_patch,
            commands::git_changes::git_write_patch,
            commands::git_changes::git_patch_preview,
            commands::git_changes::git_apply_patch,
            commands::git_log::git_tree_files,
            commands::git_history::git_file_history,
            commands::git_history::git_block_history,
            commands::git_history::git_blame_revision,
            commands::git_history::git_changes_since,
            commands::compare::compare_dirs,
            commands::compare::compare_copy,
            commands::forges::forges_accounts,
            commands::code_review::review_session,
            commands::code_review::review_set_viewed,
            commands::code_review::review_save_draft,
            commands::code_review::review_delete_draft,
            commands::code_review::review_submit,
            commands::code_review::review_summarize,
            commands::code_review::review_ai,
            commands::code_review::review_finding,
            commands::code_review::review_explain,
            commands::forges::forges_login,
            commands::forges::forges_logout,
            commands::forges::forges_verify,
            commands::forges::forges_repo,
            commands::forges::forges_merge_requests,
            commands::forges::forges_merge_request,
            commands::forges::forges_mr_files,
            commands::forges::forges_discussions,
            commands::forges::forges_create_mr,
            commands::forges::forges_comment,
            commands::forges::forges_reply,
            commands::forges::forges_resolve,
            commands::forges::forges_approve,
            commands::forges::forges_merge,
            commands::forges::forges_close,
            commands::forges::forges_issues,
            commands::forges::forges_issue,
            commands::forges::forges_issue_comment,
            commands::forges::forges_pipelines,
            commands::forges::forges_ci_status,
            commands::forges::forges_members,
            commands::forges::forges_file,
            commands::forges::forges_checkout,
            commands::php::php_index_workspace,
            commands::php::php_search_symbols,
            commands::php::php_file_structure,
            commands::php::php_hover,
            commands::php::php_generate_targets,
            commands::php::php_generate,
            commands::php::php_tidy_blank_lines,
            commands::code_style::code_style_model,
            commands::code_style::code_style_schemes,
            commands::code_style::code_style_save,
            commands::code_style::code_style_preview,
            commands::code_style::code_style_export,
            commands::code_style::code_style_import,
            commands::code_style::code_style_post_format,
            commands::php::php_language_level,
            commands::php_interpreters::php_interpreters_detect,
            commands::php_interpreters::php_interpreter_info,
            commands::php_interpreters::php_interpreter_phpinfo,
            commands::php_interpreters::php_interpreter_mappings,
            commands::php_interpreters::php_interpreter_compose_services,
            commands::php_interpreters::php_interpreter_wsl_distributions,
            commands::php::php_composer_outdated,
            commands::composer::composer_project,
            commands::composer::composer_markers,
            commands::composer::composer_complete,
            commands::composer::composer_hover,
            commands::composer::composer_search,
            commands::composer::composer_package,
            commands::composer::composer_download_phar,
            commands::vulnerabilities::vulnerabilities_check,
            commands::vulnerabilities::vulnerabilities_problems,
            commands::vulnerabilities::vulnerabilities_upgrade,
            commands::vulnerabilities::vulnerabilities_install_command,
            commands::php::php_detect_servers,
            commands::php_meta::php_inspect,
            commands::php_meta::php_complete,
            commands::php_meta::php_language_places,
            commands::php_meta::php_libraries,
            commands::php_meta::php_library_list,
            commands::php_meta::php_source_roots,
            commands::python::python_interpreter_current,
            commands::python::python_interpreters_detect,
            commands::python::python_interpreter_info,
            commands::python::python_environment_plan,
            commands::python::python_packages_list,
            commands::python::python_packages_command,
            commands::python::python_packages_latest,
            commands::python::python_packages_search,
            commands::python::python_package_info,
            commands::python::python_inspect,
            commands::python::python_add_requirement,
            commands::python::python_complete,
            commands::python::python_run_markers,
            commands::python::python_format,
            commands::python_tools::python_testing_detect,
            commands::python_web::python_web_project,
            commands::python_web::python_web_goto,
            commands::python_web::python_web_complete,
            commands::python_web::python_web_marks,
            commands::python_web::python_manage_commands,
            commands::python_web::python_web_run_info,
            commands::python_tools::python_tox_environments,
            commands::python_tools::python_debugpy_status,
            commands::python_tools::python_debug_plan,
            commands::jupyter::jupyter_open,
            commands::jupyter::jupyter_serialize,
            commands::jupyter::jupyter_render,
            commands::jupyter::jupyter_diff,
            commands::jupyter::jupyter_dataframe_query,
            commands::jupyter::jupyter_kernel_status,
            commands::jupyter::jupyter_kernel_start,
            commands::jupyter::jupyter_execute,
            commands::jupyter::jupyter_interrupt,
            commands::jupyter::jupyter_restart,
            commands::jupyter::jupyter_shutdown,
            commands::jupyter::jupyter_variables,
            commands::jupyter::jupyter_variable_children,
            commands::jupyter::jupyter_variable_frame,
            commands::jupyter::jupyter_server_test,
            commands::jupyter::jupyter_server_has_token,
            commands::jupyter::jupyter_server_forget_token,
            commands::python_tools::python_console_start,
            commands::python_tools::python_console_send,
            commands::python_tools::python_console_stop,
            commands::python_tools::python_console_history,
            commands::python_tools::python_console_history_add,
            commands::python_tools::python_profiles,
            commands::python_tools::python_profile_view,
            commands::python_tools::python_profile_open,
            commands::python_tools::python_profile_delete,
            commands::python::python_dependencies,
            commands::java::java_jdks,
            commands::java::java_jdk_inspect,
            commands::java::java_jdk_releases,
            commands::java::java_jdk_download,
            commands::java::java_status,
            commands::java::java_jdtls_install,
            commands::java::java_build_info,
            commands::java::java_reload_project,
            commands::java::java_main_methods,
            commands::java::java_debug_prepare,
            commands::java_build::java_build_model,
            commands::java_build::java_sync_project,
            commands::java_build::java_sync_cancel,
            commands::java_build::java_wrapper_info,
            commands::java_build::java_wrapper_verify,
            commands::java_build::java_wrapper_update,
            commands::java_build::java_build_complete,
            commands::java_build::java_build_outdated,
            commands::java_build::java_build_workspace,
            commands::spring::spring_model,
            commands::spring::spring_gutter,
            commands::minecraft::minecraft_versions_refresh,
            commands::minecraft::minecraft_inspect,
            commands::minecraft::minecraft_complete,
            commands::minecraft::minecraft_goto,
            commands::minecraft::minecraft_gutter,
            commands::spring::spring_config_complete,
            commands::spring::spring_config_inspect,
            commands::spring::spring_config_hover,
            commands::spring::spring_config_goto,
            commands::spring::spring_http_request,
            commands::spring::spring_dashboard,
            commands::spring::spring_dashboard_details,
            commands::kotlin::kotlin_status,
            commands::kotlin::kotlin_lsp_install,
            commands::kotlin::kotlin_linters_install,
            commands::kotlin::kotlin_main_functions,
            commands::kotlin::kotlin_lint,
            commands::kotlin::kotlin_format,
            commands::kotlin::kotlin_detekt,
            commands::kotlin::kotlin_debug_prepare,
            commands::kotlin::kotlin_coroutines,
            commands::groovy::groovy_status,
            commands::groovy::groovy_runnable,
            commands::scala::scala_status,
            commands::scala::scala_metals_install,
            commands::scala::scala_main_objects,
            commands::scala::scala_sbt_model,
            commands::scala::scala_sbt_import,
            commands::scala::scala_sbt_cancel,
            commands::android::android_status,
            commands::android::android_devices,
            commands::android::android_emulator_start,
            commands::android::android_logcat_start,
            commands::android::android_logcat_stop,
            commands::android::android_logcat_view,
            commands::android::android_logcat_clear,
            commands::lua::lua_index_workspace,
            commands::lua::lua_files_changed,
            commands::lua::lua_search_symbols,
            commands::lua::lua_file_structure,
            commands::lua::lua_hover,
            commands::lua::lua_goto,
            commands::lua::lua_run_markers,
            commands::lua::lua_format,
            commands::save_actions::save_actions_plan,
            commands::save_actions::save_actions_changed_lines,
            commands::save_actions::save_actions_php,
            commands::save_actions::save_actions_run_tools,
            commands::save_actions::save_actions_info,
            commands::php_quality_tools::quality_tools_info,
            commands::php_quality_tools::quality_tools_validate,
            commands::php_quality_tools::quality_tools_check,
            commands::php_quality_tools::quality_tools_inspect,
            commands::php_quality_tools::quality_tools_fix,
            commands::web_quality_tools::web_quality_tools_info,
            commands::web_quality_tools::web_quality_tools_validate,
            commands::web_quality_tools::web_quality_tools_check,
            commands::web_quality_tools::web_quality_tools_inspect,
            commands::web_quality_tools::web_quality_tools_fix,
            commands::web_quality_tools::web_quality_tools_format,
            commands::laravel::laravel_detect,
            commands::laravel::laravel_routes,
            commands::laravel::laravel_complete,
            commands::laravel::laravel_goto,
            commands::laravel::laravel_gutter,
            commands::laravel::laravel_overview,
            commands::laravel::laravel_logs,
            commands::laravel::laravel_generate,
            commands::command_line_tools::cli_tools_list,
            commands::command_line_tools::cli_tools_commands,
            commands::command_line_tools::cli_tools_complete,
            commands::command_line_tools::cli_tools_run,
            commands::project::project_detect,
            commands::project::project_generators_list,
            commands::project::project_plan,
            commands::project::project_create,
            commands::project::project_create_cancel,
            commands::companion::companion_status,
            commands::mcp::mcp_status,
            commands::mcp::mcp_client_configs,
            commands::mcp::mcp_regenerate_token,
            commands::mcp::mcp_call_log,
            commands::mcp::mcp_clear_log,
            commands::mcp::mcp_answer_approval,
            commands::mcp::mcp_tool_result,
            commands::mcp::mcp_disconnect,
            commands::companion::companion_start_pairing,
            commands::companion::companion_cancel_pairing,
            commands::companion::companion_revoke_client,
            commands::companion::companion_ui_ready,
            commands::companion::companion_open_link,
            commands::companion::companion_project_profile,
            commands::companion::companion_set_env_var,
            commands::terminal::terminal_open,
            commands::terminal::terminal_write,
            commands::terminal::terminal_resize,
            commands::terminal::terminal_close,
            commands::terminal::terminal_attach,
            commands::terminal::terminal_running,
            commands::terminal::terminal_layout_load,
            commands::terminal::terminal_layout_save,
            commands::run::run_configurations_load,
            commands::run::run_configurations_save,
            commands::run::run_command_line,
            commands::run::run_start,
            commands::test_frameworks::test_frameworks_list,
            commands::testing::test_discover,
            commands::testing::test_rerun_failed,
            commands::testing::test_frameworks_detect,
            commands::testing::coverage_suites,
            commands::testing::coverage_view,
            commands::testing::coverage_file,
            commands::testing::coverage_remove,
            commands::testing::coverage_import,
            commands::testing::coverage_merge,
            commands::testing::coverage_export_html,
            commands::testing::run_target_info,
            commands::test_frameworks::behat_step_definitions,
            commands::test_frameworks::test_history_list,
            commands::test_frameworks::test_history_open,
            commands::run::run_stop,
            commands::run::run_write,
            commands::run::run_dispose,
            commands::runtools::run_anything_suggest,
            commands::runtools::run_anything_resolve,
            commands::runtools::run_anything_history,
            commands::runtools::run_anything_history_add,
            commands::runtools::run_launch_plan,
            commands::runtools::external_tool_macros,
            commands::runtools::external_tool_command,
            commands::runtools::external_tool_validate,
            commands::scratches::scratches_list,
            commands::scratches::scratches_languages,
            commands::scratches::scratches_create,
            commands::scratches::scratches_create_buffer,
            commands::scratches::scratches_read,
            commands::scratches::scratches_write,
            commands::scratches::scratches_rename,
            commands::scratches::scratches_delete,
            commands::scratches::scratches_set_data_source,
            commands::scratches::scratches_markers,
            commands::scratches::scratches_http_run,
            commands::scratches::scratches_http_environments,
            commands::scratches::scratches_http_curl,
            commands::scratches::scratches_http_from_curl,
            commands::scratches::scratches_http_clear_tokens,
            commands::web_tooling::file_watchers_templates,
            commands::web_tooling::file_watchers_validate,
            commands::web_tooling::file_watchers_plan,
            commands::web_tooling::file_watchers_problems,
            commands::web_tooling::openapi_endpoints,
            commands::web_tooling::openapi_preview,
            commands::web_tooling::openapi_http_request,
            commands::web_tooling::graphql_info,
            commands::web_tooling::graphql_validate,
            commands::web_tooling::graphql_complete,
            commands::web_tooling::graphql_introspect,
            commands::web_tooling::nx_workspace,
            commands::web_tooling::nuxt_project,
            commands::web_tooling::deno_tasks,
            commands::companion::companion_live_edit,
            commands::output::output_file_links,
            commands::markdown::markdown_parse,
            commands::injections::injections_find,
            commands::injections::injections_at,
            commands::injections::injections_fragment,
            commands::injections::injections_escape,
            commands::injections::injections_inject,
            commands::injections::injections_rules,
            commands::injections::injections_languages,
            commands::local_history::local_history_record,
            commands::local_history::local_history_begin,
            commands::local_history::local_history_end,
            commands::local_history::local_history_snapshot,
            commands::local_history::local_history_list,
            commands::local_history::local_history_content,
            commands::local_history::local_history_folder_changes,
            commands::local_history::local_history_selection,
            commands::local_history::local_history_recent,
            commands::local_history::local_history_change_files,
            commands::local_history::local_history_put_label,
            commands::local_history::local_history_patch,
            commands::local_history::local_history_revert,
            commands::live_templates::live_templates_catalog,
            commands::live_templates::live_templates_applicable,
            commands::live_templates::live_templates_expand,
            commands::live_templates::live_templates_surround_items,
            commands::live_templates::live_templates_surround,
            commands::live_templates::live_templates_unwrap,
            commands::live_templates::live_templates_variables,
            commands::live_templates::live_templates_user,
            commands::emmet::emmet_expand,
            commands::emmet::emmet_wrap,
            commands::emmet::emmet_edit_point,
            commands::emmet::emmet_update_tag,
            commands::emmet::emmet_remove_tag,
            commands::emmet::colors_find,
            commands::emmet::colors_format,
            commands::emmet::colors_parse,
            commands::spell::spell_inspect,
            commands::spell::spell_context_actions,
            commands::spell::spell_dictionaries,
            commands::json_schema::json_schema_validate,
            commands::json_schema::json_schema_complete,
            commands::json_schema::json_schema_hover,
            commands::json_schema::json_schema_goto,
            commands::json_schema::json_schema_read,
            commands::json_schema::json_schema_builtins,
            commands::markdown::markdown_hover,
            commands::markdown::markdown_document,
            commands::markdown::markdown_anchor_line,
            commands::viewers::image_read,
            commands::viewers::csv_parse,
            commands::viewers::csv_edit,
            commands::viewers::csv_sort_order,
            commands::debug::debug_status,
            commands::debug::debug_listen_start,
            commands::debug::debug_listen_stop,
            commands::debug::debug_sessions,
            commands::debug::debug_accept_connection,
            commands::debug::debug_ignore_connection,
            commands::debug::debug_step,
            commands::debug::debug_pause,
            commands::debug::debug_stop,
            commands::debug::debug_detach,
            commands::debug::debug_run_to_cursor,
            commands::debug::debug_stack,
            commands::debug::debug_contexts,
            commands::debug::debug_variables,
            commands::debug::debug_property,
            commands::debug::debug_eval,
            commands::debug::debug_set_value,
            commands::debug::debug_complete,
            commands::debug::debug_web_page_start,
            commands::debug::debug_page_url,
            commands::debug::debug_validate_cli,
            commands::debug::debug_validate_web,
            commands::debug::debug_breakpoints,
            commands::debug::debug_breakpoint_add,
            commands::debug::debug_breakpoint_update,
            commands::debug::debug_breakpoint_remove,
            commands::debug::debug_breakpoint_toggle,
            commands::debug::debug_breakpoints_mute,
            commands::debug::debug_watches,
            commands::debug::debug_watches_set,
            commands::debug::debug_servers,
            commands::debug::debug_servers_save,
            commands::debug::debug_launch_env,
            commands::dap::dap_adapters,
            commands::js_debug::js_debug_status,
            commands::js_debug::js_debug_install,
            commands::js_debug::js_debug_browsers,
            commands::js_debug::js_debug_request,
            commands::go::go_status,
            commands::go::go_sdk_releases,
            commands::go::go_sdk_download,
            commands::go::go_tool_install_command,
            commands::go::go_mod_parse,
            commands::go::go_mod_complete,
            commands::go::go_module_versions,
            commands::go::go_module_command,
            commands::go::go_generate_directives,
            commands::go::go_generate_command,
            commands::go::go_format,
            commands::go::go_lint,
            commands::go::go_delve_status,
            commands::go::go_debug_request,
            commands::go::go_profile_path,
            commands::go::pprof_open,
            commands::profiler::profiler_open,
            commands::profiler::profiler_recent,
            commands::cpp::cpp_toolchains,
            commands::cpp::cpp_toolchain_inspect,
            commands::cpp::cmake_profiles,
            commands::cpp::cmake_state,
            commands::cpp::cmake_reload,
            commands::cpp::cmake_cancel,
            commands::cpp::cmake_build_command,
            commands::cpp::cpp_build_problems,
            commands::cpp::cpp_target_of,
            commands::cpp::cpp_debug_request,
            commands::cpp::cpp_status,
            commands::cpp::cpp_clangd_install,
            commands::cpp::cpp_format,
            commands::cpp::cmake_complete,
            commands::dotnet::dotnet_status,
            commands::dotnet::dotnet_roslyn_install,
            commands::dotnet::dotnet_netcoredbg_install,
            commands::dotnet::dotnet_workspace,
            commands::dotnet::dotnet_command,
            commands::dotnet::dotnet_build_problems,
            commands::dotnet::dotnet_templates,
            commands::dotnet::dotnet_new_project,
            commands::dotnet::nuget_search,
            commands::dotnet::nuget_versions,
            commands::dotnet::nuget_updates,
            commands::dotnet::nuget_command,
            commands::dotnet::dotnet_format,
            commands::dotnet::dotnet_cleanup_command,
            commands::dotnet::dotnet_format_report,
            commands::dotnet::dotnet_debug_request,
            commands::dotnet::dotnet_attach_request,
            commands::dotnet_web::dotnet_endpoints,
            commands::dotnet_web::dotnet_http_request,
            commands::dotnet_web::dotnet_razor_components,
            commands::dotnet_web::dotnet_ef_model,
            commands::dotnet_web::dotnet_ef_command,
            commands::dotnet_web::dotnet_ef_output,
            commands::dotnet_web::dotnet_aspire_hosts,
            commands::dotnet_web::dotnet_run_output,
            commands::dotnet_web::dotnet_dockerfile,
            commands::dotnet_web::dotnet_docker_build,
            commands::dotnet_web::dotnet_user_secrets,
            commands::dotnet_web::dotnet_user_secrets_init,
            commands::dotnet_web::dotnet_user_secrets_read,
            commands::dotnet_web::dotnet_user_secrets_write,
            commands::gamedev::unity_status,
            commands::gamedev::unity_install_bridge,
            commands::gamedev::unity_bridge_connect,
            commands::gamedev::unity_bridge_disconnect,
            commands::gamedev::unity_bridge_command,
            commands::gamedev::unity_command,
            commands::gamedev::unity_processes,
            commands::gamedev::unity_attach_request,
            commands::gamedev::godot_status,
            commands::gamedev::godot_command,
            commands::gamedev::godot_debug_request,
            commands::cpp_tools::cpp_sanitizer_reports,
            commands::cpp_tools::cpp_native_tools,
            commands::cpp_tools::cpp_valgrind_open,
            commands::cpp_tools::cpp_packages,
            commands::cpp_tools::cpp_vcpkg_complete,
            commands::cpp_tools::cpp_conan_install_command,
            commands::cpp_tools::cpp_clangd_restart,
            commands::embedded::embedded_info,
            commands::embedded::pio_command,
            commands::embedded::idf_command,
            commands::embedded::west_command,
            commands::embedded::cpp_embedded_launch,
            commands::embedded::cpp_svd_peripherals,
            commands::embedded::cpp_svd_read,
            commands::rust::rust_status,
            commands::rust::rust_install_command,
            commands::rust::rust_analyzer_download,
            commands::rust::cargo_workspace,
            commands::rust::cargo_command,
            commands::rust::rust_file_targets,
            commands::rust::rust_format,
            commands::rust::rust_clippy,
            commands::rust::rust_debug_request,
            commands::ruby::ruby_status,
            commands::ruby::ruby_interpreter_probe,
            commands::ruby::ruby_bundle,
            commands::ruby::ruby_bundle_command,
            commands::ruby::ruby_gem_install_command,
            commands::ruby::ruby_lsp_install_command,
            commands::ruby::ruby_lsp_refresh,
            commands::ruby::ruby_rake_tasks,
            commands::ruby::ruby_rake_command,
            commands::ruby::ruby_file_targets,
            commands::ruby::ruby_irb_command,
            commands::ruby::ruby_rubocop,
            commands::ruby::ruby_format,
            commands::ruby::ruby_debug_plan,
            commands::rails::rails_project,
            commands::rails::rails_goto,
            commands::rails::rails_complete,
            commands::rails::rails_marks,
            commands::rails::rails_generators,
            commands::rails::rails_generate_command,
            commands::rails::rails_console_command,
            commands::rails::rails_add_data_sources,
            commands::dap::dap_start,
            commands::dap::dap_restart,
            commands::dap::dap_threads,
            commands::dap::dap_goto,
            commands::dap::dap_registers,
            commands::dap::dap_read_memory,
            commands::dap::dap_write_memory,
            commands::dap::dap_disassemble,
            commands::dap::dap_modules,
            commands::dap::dap_loaded_sources,
            commands::dap::dap_data_breakpoint,
            commands::dap::dap_processes,
            commands::db::db_data_sources_list,
            commands::db::db_data_source_save,
            commands::db::db_data_source_delete,
            commands::db::db_test_connection,
            commands::db::db_disconnect,
            commands::db::db_schemas,
            commands::db::db_introspect,
            commands::db::db_table_info,
            commands::db::db_table_ddl,
            commands::db::db_table_data,
            commands::db::db_apply_changes,
            commands::db::db_preview_changes,
            commands::dataedit::db_data_view,
            commands::dataedit::db_data_aggregate,
            commands::dataedit::db_data_compare,
            commands::dataedit::db_data_chart,
            commands::dataedit::db_fk_navigate,
            commands::dataedit::db_fk_incoming,
            commands::dataedit::db_value_editor,
            commands::dataedit::db_value_format,
            commands::dataedit::db_value_binary,
            commands::dataedit::db_value_temporal,
            commands::db::db_session_open,
            commands::db::db_session_close,
            commands::db::db_sessions_list,
            commands::db::db_session_terminate,
            commands::db::db_guard,
            commands::db::db_redis_keys,
            commands::db::db_redis_value,
            commands::db::db_execute,
            commands::db::db_fetch,
            commands::db::db_set_auto_commit,
            commands::db::db_commit,
            commands::db::db_rollback,
            commands::db::db_cancel,
            commands::db::db_detect_env,
            commands::db::db_add_from_env,
            commands::db::db_export,
            commands::db::db_statement_at,
            commands::sql::sql_dialects,
            commands::sql::sql_file_info,
            commands::sql::sql_analyze,
            commands::sql::sql_declaration,
            commands::sql::sql_usages,
            commands::sql::sql_rename,
            commands::sql::sql_format,
            commands::sql::sql_params,
            commands::sql::sql_substitute,
            commands::sql::sql_history_list,
            commands::sql::sql_history_add,
            commands::sql::sql_history_clear,
            commands::sql::sql_run_file,
            commands::sql::sql_run_file_cancel,
            commands::db::db_model,
            commands::db::db_object_doc,
            commands::db::db_virtual_objects,
            commands::db::db_virtual_objects_save,
            commands::db::db_match_schemas,
            commands::db::db_search,
            commands::db::db_search_cancel,
            commands::db::db_diagram,
            commands::db::db_schema_compare,
            commands::db::db_explain,
            commands::db::db_save_export,
            commands::db_objects::db_design_info,
            commands::db_objects::db_design_load,
            commands::db_objects::db_design_preview,
            commands::db_objects::db_drop_sql,
            commands::db_objects::db_rename_sql,
            commands::db_objects::db_objects_guard,
            commands::db_objects::db_run_script,
            commands::db_objects::db_generate_ddl,
            commands::db_objects::db_import_preview,
            commands::db_objects::db_import_run,
            commands::db_objects::db_import_cancel,
            commands::db_objects::db_export_xlsx,
            commands::db_objects::db_dump_tools,
            commands::db_objects::db_dump_command,
            commands::db_objects::db_restore_guard,
            commands::db_objects::db_dump_start,
            commands::wordpress::wordpress_detect,
            commands::wordpress::wordpress_refresh,
            commands::wordpress::wordpress_hooks,
            commands::wordpress::wordpress_complete,
            commands::wordpress::wordpress_goto,
            commands::wordpress::wordpress_gutter,
            commands::wordpress::wordpress_usages,
            commands::wordpress::wordpress_inspect,
            commands::cms::cms_detect,
            commands::cms::cms_refresh,
            commands::cms::cms_complete,
            commands::cms::cms_goto,
            commands::cms::cms_gutter,
            commands::symfony::symfony_detect,
            commands::symfony::symfony_refresh,
            commands::symfony::symfony_routes,
            commands::symfony::symfony_services,
            commands::symfony::symfony_parameters,
            commands::symfony::symfony_templates,
            commands::symfony::symfony_console_commands,
            commands::symfony::symfony_complete,
            commands::symfony::symfony_goto,
            commands::symfony::symfony_gutter,
            commands::symfony::symfony_translations,
            commands::symfony::symfony_events,
            commands::symfony::symfony_translation_analysis,
            commands::symfony::symfony_create_translation,
            commands::symfony::symfony_console_run,
            commands::symfony::symfony_console_cancel,
            commands::web::npm_packages,
            commands::web::npm_gutter,
            commands::web::web_components,
            commands::web::web_goto,
            commands::web::web_gutter,
            commands::web::web_import_goto,
            commands::web::web_import_complete,
            commands::web::web_aliases,
            commands::doctrine::doctrine_entities,
            commands::doctrine::doctrine_complete,
            commands::doctrine::doctrine_goto,
            commands::doctrine::doctrine_diagnostics,
            commands::doctrine::doctrine_gutter,
            commands::doctrine::doctrine_highlight,
            commands::services::services_tree,
            commands::services::services_refresh,
            commands::services::services_compose_changed,
            commands::services::services_expand,
            commands::services::services_details,
            commands::services::services_action,
            commands::services::services_inspect,
            commands::services::services_console,
            commands::services::services_logs_start,
            commands::services::services_logs_stop,
            commands::services::services_terminal,
            commands::services::services_pull,
            commands::services::services_compose_up,
            commands::services::services_dockerfile_run,
            commands::services::services_gutter,
            commands::services::services_kube_selection,
            commands::services::services_kube_select,
            commands::services::services_kube_apply,
            commands::services::services_status,
            commands::services::services_port_forward_start,
            commands::services::services_port_forward_stop,
            commands::services::services_port_forwards,
            commands::services::docker_contexts,
            commands::services::docker_test_connection,
            commands::services::docker_registry_login,
            commands::services::docker_registry_logout,
            commands::services::docker_registry_status,
            commands::deployment::deploy_config,
            commands::deployment::deploy_server_save,
            commands::deployment::deploy_server_delete,
            commands::deployment::deploy_set_default,
            commands::deployment::deploy_validate,
            commands::deployment::deploy_test,
            commands::deployment::deploy_transfer,
            commands::deployment::deploy_delete,
            commands::deployment::deploy_cancel,
            commands::deployment::deploy_auto_upload,
            commands::deployment::deploy_sync_compare,
            commands::deployment::deploy_read_remote,
            commands::remote_host::remote_host_list,
            commands::remote_host::remote_host_create,
            commands::remote_host::remote_host_rename,
            commands::remote_host::remote_host_delete,
            commands::remote_host::remote_host_edit,
            commands::remote_host::remote_host_save_edit,
            commands::remote_host::remote_host_close_edit,
            commands::remote_host::remote_host_disconnect,
            commands::remote::remote_ssh_configs,
            commands::remote::remote_ssh_config_save,
            commands::remote::remote_ssh_config_delete,
            commands::remote::remote_ssh_hosts,
            commands::remote::remote_validate_config,
            commands::remote::remote_test_connection,
            commands::remote::remote_connect,
            commands::remote::remote_browse,
            commands::remote::remote_open_project,
            commands::remote::remote_disconnect,
            commands::remote::remote_status,
            commands::devenv::devcontainer_configs,
            commands::devenv::devcontainer_gutter,
            commands::devenv::devcontainer_list,
            commands::devenv::devcontainer_up,
            commands::devenv::devcontainer_cancel,
            commands::devenv::devcontainer_action,
            commands::devenv::devcontainer_open,
            commands::devenv::wsl_distributions,
            commands::devenv::wsl_map_path,
            commands::devenv::wsl_windows_path,
            commands::devenv::wsl_connect,
            commands::devenv::wsl_browse,
            commands::devenv::wsl_open_project,
            commands::devenv::wsl_disconnect,
            commands::remote::remote_reconnect,
            commands::window::window_chrome,
            commands::window::reveal_in_file_manager,
            commands::updates::updates_check,
            commands::updates::updates_respond,
            commands::updates::updates_status,
            commands::updates::updates_clear_skipped,
            startup::splash_state,
            startup::startup_workbench_ready,
            commands::window::dialog_window_open,
            commands::window::dialog_window_prewarm,
            commands::window::dialog_window_parked,
            commands::window::dialog_window_ready,
            commands::window::dialog_window_close,
            commands::window::dialog_window_message,
            commands::window::window_set_fullscreen,
            commands::window::window_is_fullscreen,
            commands::window::window_set_zoom,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Forge")
        .run(|app, event| {
            // macOS hands files and folders to the app ("Open With", the Dock icon) as an
            // open-file event, not as arguments; route them like a second launch.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &event {
                companion::handle_opened_urls(app, urls.iter().map(|u| u.as_str()));
            }
            let _ = (app, event);
        });
}

/// Startup step "Loading plugins": the settings listeners of the built-in plugins and the
/// servers they run (Browser Companion). Called once from the startup thread.
pub(crate) fn activate_plugins(app: &AppHandle) {
    // Forward settings changes to the UI.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if let Err(e) = handle.emit("settings://changed", change) {
                tracing::warn!("cannot emit settings change: {e}");
            }
        });

    // Flatpak: "Run tools on the host" (applied at startup in `AppState::new`).
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if change.key == forge_process::host::SETTING_KEY {
                commands::flatpak::apply_setting(change.value.as_bool());
            }
        });

    // Forge draws the title bars unless `appearance.windowControls` is `native`.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if change.key == commands::window::SETTING_KEY {
                let h = handle.clone();
                // Listeners run under the settings lock; read it on another thread.
                std::thread::spawn(move || commands::window::apply_decorations(&h));
            }
        });

    // Browser Companion server, restarted when its settings change. Only the first project
    // window runs it (the others would find its port taken).
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if (change.key == companion::KEY_ENABLED || change.key == companion::KEY_PORT)
                && !commands::project_windows::is_secondary()
            {
                companion::apply_server_settings(&handle);
            }
        });
    if !commands::project_windows::is_secondary() {
        companion::apply_server_settings(app);
    }

    // MCP server (Settings | Tools | MCP Server), restarted when it is turned on or off or
    // its port changes. Like the Browser Companion, only the first project window runs it.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if (change.key == commands::mcp::KEY_ENABLED || change.key == commands::mcp::KEY_PORT)
                && !commands::project_windows::is_secondary()
            {
                commands::mcp::apply_server_settings(&handle);
            }
        });
    if !commands::project_windows::is_secondary() {
        commands::mcp::apply_server_settings(app);
    }

    // Docker / Kubernetes reconnect when their settings change (they connect in the
    // "background services" step).
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if commands::services::affects_services(&change.key) {
                let h = handle.clone();
                // Listeners run under the settings lock; read them on another thread.
                std::thread::spawn(move || commands::services::reconfigure(&h));
            }
        });

    // The PHP import style (code style Imports tab, Auto Import) of the refactorings.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if commands::imports::affects_import_style(&change.key) {
                let h = handle.clone();
                // Listeners run under the settings lock; read them on another thread.
                std::thread::spawn(move || {
                    commands::imports::import_style(&h.state::<AppState>());
                });
            }
        });

    // Excluded folders (Settings | Directories, "Mark Directory as") reach the backend.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if commands::project_structure::affects(&change.key) {
                let h = handle.clone();
                // Listeners run under the settings lock; read them on another thread.
                std::thread::spawn(move || commands::project_structure::apply(&h));
            }
        });

    // Reconfigure (restart) the PHP language server when its settings or the enabled
    // plugins change. Listeners run under the settings lock, so the work happens on
    // another thread.
    let handle = app.clone();
    app.state::<AppState>()
        .write_settings()
        .subscribe(move |change| {
            if phpforge_lang_php::lsp::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::php::spawn_sync_lsp_server(&handle);
            }
            // rust-analyzer: Settings | Rust (features, check, proc macros, toolchain).
            if commands::rust::affects_analyzer(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::rust::spawn_sync_analyzer(&handle);
            }
            // Ruby LSP: Settings | Ruby (interpreter, environment, ruby-lsp, formatter).
            if commands::ruby::affects_lsp(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::ruby::spawn_sync_lsp(&handle);
            }
            // Eclipse JDT LS: JDKs, its installation and options, the Java plugin.
            if commands::java::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::java::spawn_sync_lsp_server(&handle);
            }
            // KotlinForge: kotlin-lsp / kotlin-language-server and their options.
            if commands::kotlin::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::kotlin::spawn_sync_lsp_server(&handle);
            }
            // CForge: profiles and toolchains change the CMake model; clangd follows them.
            if commands::cpp::affects_model(&change.key) {
                commands::cpp::invalidate();
            }
            if commands::cpp::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::cpp::spawn_sync_lsp_server(&handle);
            }
            // Scala: Metals and its options.
            if commands::scala::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::scala::spawn_sync_lsp_server(&handle);
            }
            // DotNetForge: the Roslyn server, the solution and the dotnet host.
            if commands::dotnet::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::dotnet::spawn_sync_lsp_server(&handle);
            }
            // Godot: the editor's GDScript language server.
            if commands::gamedev::affects_server(&change.key)
                || change.key == plugins::DISABLED_PLUGINS_KEY
            {
                commands::gamedev::spawn_sync_lsp_server(&handle);
            }
        });
}

#[cfg(test)]
mod bundle_tests {
    use std::path::Path;

    use tauri::utils::config::{BundleTypeRole, Config, HandlerRank};

    fn config() -> Config {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json"))
            .expect("tauri.conf.json");
        serde_json::from_str(&text).expect("tauri.conf.json is a valid Tauri config")
    }

    /// Forge registers as an editor for text and source files and as a handler of folders
    /// (Finder's Open With, Linux `inode/directory`), see docs/guide/user/open-from-the-os.md.
    #[test]
    fn registers_as_editor_for_text_files_and_folders() {
        let bundle = config().bundle;
        let assoc = bundle.file_associations.expect("fileAssociations");
        assert!(assoc.iter().all(|a| a.role == BundleTypeRole::Editor));
        let exts: Vec<String> = assoc
            .iter()
            .flat_map(|a| a.ext.iter().map(|e| e.0.clone()))
            .collect();
        for ext in ["txt", "md", "php", "ts", "lua", "json", "yaml"] {
            assert!(exts.iter().any(|e| e == ext), "{ext} is not associated");
        }
        let folder = assoc
            .iter()
            .find(|a| {
                a.content_types
                    .as_ref()
                    .is_some_and(|t| t.iter().any(|t| t == "public.folder"))
            })
            .expect("public.folder");
        // Forge is offered for folders, never made their default handler.
        assert_eq!(folder.rank, HandlerRank::Alternate);
        assert!(folder.ext.is_empty());
    }

    #[test]
    fn installer_files_exist_and_register_folders() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bundle = config().bundle;
        let hooks = bundle
            .windows
            .nsis
            .as_ref()
            .and_then(|n| n.installer_hooks.clone());
        let hooks = std::fs::read_to_string(dir.join(hooks.expect("NSIS hooks"))).unwrap();
        for key in ["Directory", "Directory\\Background"] {
            assert!(hooks.contains(&format!("\"{key}\" \"Open Folder in Forge\"")));
        }
        for key in [
            "Directory\\shell\\Forge",
            "Directory\\Background\\shell\\Forge",
            "*\\shell\\Forge",
        ] {
            assert!(
                hooks.contains(&format!("DeleteRegKey SHCTX \"Software\\Classes\\{key}\"")),
                "the uninstaller keeps {key}"
            );
        }
        let wix = &bundle.windows.wix.as_ref().expect("wix").fragment_paths;
        let fragment = std::fs::read_to_string(dir.join(&wix[0])).unwrap();
        assert!(fragment.contains("Directory\\Background\\shell\\Forge"));
        let deb = &bundle.linux.deb;
        let template =
            std::fs::read_to_string(dir.join(deb.desktop_template.as_ref().unwrap())).unwrap();
        let exec = template.lines().find(|l| l.starts_with("Exec=")).unwrap();
        assert!(exec.ends_with(" %F"), "{exec}");
        let mime = template
            .lines()
            .find(|l| l.starts_with("MimeType="))
            .unwrap();
        assert!(mime.contains("text/plain;") && mime.contains("inode/directory;"));
        for source in deb.files.values().chain(bundle.linux.rpm.files.values()) {
            assert!(dir.join(source).is_file(), "{}", source.display());
        }
    }
}
