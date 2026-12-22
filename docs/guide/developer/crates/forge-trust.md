---
title: forge-trust
description: Project trust and Safe Mode - trusted projects and locations, path keys for local and remote projects, the Safe Mode flag and which programs count as project code.
order: 242
tags: [crate, rust, trust, safe mode]
---

# forge-trust

`crates/forge-trust` — Project trust and Safe Mode: trusted projects and locations, and what
may run.

## Purpose

The logic behind [Project trust and Safe Mode](../../user/project-trust.md):

- `TrustStore { projects, locations }` is `<config dir>/forge/trusted-projects.toml`
  (`TrustStore::default_path`, `load`, `save`). `reason(project)` says why a project is
  trusted (`TrustReason::Project` or `Location { location }`), `check(project)` builds the
  `TrustCheck` the dialog and banner show (key, display text, parent folder for "Trust
  projects in …"). `trust`, `distrust`, `add_location` (expands `~`, refuses relative paths
  and file system roots) and `remove_location` edit it.
- Keys: `local_key(path)` is the canonical local path (symlinks resolved, no Windows `\\?\`
  prefix); `remote_key(user, host, port, path)` is `ssh://user@host:port/path`.
  `normalize` cleans separators, `.` and `..`; `contains(location, project)` matches whole path
  components on the same machine (case-insensitive for local paths on Windows); `display`
  shows remote keys as `user@host:/path`.
- `SafeMode` is the shared flag of the open project; `check(what)` returns the error
  `refusal(what)` while it is on.
- `runs_project_program(root, program, args)` tells whether a command starts a program from
  the project (the program, a path argument or an option value such as `--require=…` lies
  inside `root`). It compares with `forge_core::paths::is_within`: the spelling (Windows'
  `\\?\` prefix, `\` and `/`, `..`, letter case on Windows and macOS and for drive paths) and
  what this machine resolves (symlinks, `/proc/self/root/…`), so remote roots still work by
  their spelling; `server_runs_project_code(id)` lists catalog language servers that execute
  project files (`SERVERS_RUNNING_PROJECT_CODE`; DotNetForge adds `roslyn` and `fsautocomplete`, which load MSBuild projects).
  A path below `/proc` or `/dev/fd` always counts as the project's (`/proc/self/cwd/tool` names
  another file in the process that starts in the project folder).
- `safe_server_args(id, command, args)`: the arguments a server starts with in Safe Mode
  when they differ: clangd loses `--query-driver` (the compilers it would run take a
  `-specs` file from the project's `.clangd`). `SAFE_SERVER_ENV` is set for every server
  then: Windows' switch that keeps `cmd.exe` and Node.js from looking for programs in the
  folder the server starts in, the project's.
- `neutral_dir()`: an empty folder in Forge's cache to start the user's own tools in for an
  untrusted project (`python -c "import debugpy"`, rustup's proxies), which read files of the
  folder they start in. The app's `state::neutral_dir(&BackendInfo)` is the one to call from
  a command: for a remote project it answers `/`, the folder that exists on the host.
  `SafeMode::flag()` shares the switch with `forge_core::Settings`
  (`follow_safe_mode`), so an untrusted project's settings name no program.
- `ssh_session_needs_confirmation(safe_mode, SshTarget)`: an SSH terminal session to a
  deployment server (`SshTarget::ProjectServer`, defined in the project's files) needs the
  user's confirmation in Safe Mode; the user's own SSH configurations
  (`SshTarget::UserConfiguration`) never do. `ssh_confirmation_required(server)` is the error
  `terminal_open` returns without it.

## IPC

`app/src-tauri/src/commands/trust.rs`: `trust_check({ path })`, `trust_status()`,
`trust_project({ path?, location? })`, `trust_locations()`, `trust_location_add({ path })`,
`trust_location_remove({ key })`; `trust://changed` carries the open project's status.
`AppState::safe_mode` is set when a project opens (`refresh_safe_mode`) and every command that
starts project programs calls `AppState::require_trusted`; the LSP manager's launcher is
wrapped by `SafeModeLauncher`.

## Dependencies

`forge-core` (errors), `serde`, `toml`, `dirs`.

## Tests

Unit tests in `src/lib.rs`: normalization, remote keys, locations and their hosts, parent
locations, the store round trip, roots and relative paths, Safe Mode errors and project
program detection. `commands::trust` tests the app state following the store.
