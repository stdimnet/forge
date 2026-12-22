---
title: Plugin permissions
description: What third-party plugins may declare (files, network, programs, IDE actions, settings, editor), how the install prompt shows it, how Forge enforces each call, and how Safe Mode limits plugins.
order: 30
tags: [plugins, sdk, permissions, security, sandbox, safe mode]
---

# Plugin permissions

A plugin declares everything it needs outside its sandbox in `permissions`; the user sees the
list before installing (most sensitive first) and grants it as a whole. An update that asks for
more marks the new entries and must be accepted again.

```json
"permissions": {
  "fs": { "read": ["${project}"], "write": ["${pluginData}"] },
  "network": ["api.acme.dev", "*.cdn.acme.dev"],
  "process": ["git"],
  "commands": ["ReformatCode"],
  "settings": ["editor.font.*", "appearance.theme"],
  "editor": ["read", "write"]
}
```

| Permission | Values | Prompt line | Checked by |
| --- | --- | --- | --- |
| `process` | program names, no paths | Start programs (high) | `plugin_host_run` |
| `commands` | ids of IDE actions (`ReformatCode`, `Run`), each one named, no patterns | Run IDE actions (high) | `plugin_host_check_command` |
| `fs.write` | `${project}`, `${pluginData}`, optionally `/<sub folder>` | Write files (high in the project, low in its data folder) | `plugin_host_write_file` |
| `network` | host names; `*.example.com` covers subdomains only | Connect to the internet (medium) | `plugin_host_fetch` (also every redirect) |
| `editor: write` | | Edit the open file (medium) | the host |
| `fs.read` | as `fs.write`; writable scopes are readable | Read files (medium) | `plugin_host_read_file` |
| `settings` | keys or `prefix.*` | Read and change IDE settings (medium) | `plugin_host_setting_*` |
| `editor: read` | | Read the open file (low) | the host |

What needs no permission: the plugin's own settings (`<plugin id>.…`), its contributions,
balloons, tool window HTML, running its own commands and the [free actions](#ide-actions)
with `forge.commands.execute`, and icon themes. An icon theme is data: Forge itself reads the theme file and the `.svg` files it
names from the plugin's own package (nothing outside it, `icon_themes::theme_file_allowed`),
checks every SVG (size, no scripts, event handlers or external references) on install and
draws them as images.

## IDE actions

`forge.commands.execute(id)` runs an action as if the user had chosen it, so what a plugin
may run is limited:

- **Its own commands** (`contributes.commands`): always.
- **Free actions**: always. They show something and leave the next step to the user
  (`forge_plugins::permissions::FREE_ACTIONS`):
  - tool windows: `ActivateProjectToolWindow`, `ActivateBookmarksToolWindow`,
    `ActivateFindToolWindow`, `ActivateRunToolWindow`, `ActivateDebugToolWindow`,
    `ActivateProblemsViewToolWindow`, `ActivateStructureToolWindow`,
    `ActivateServicesToolWindow`, `ActivateVersionControlToolWindow`,
    `ActivateCommitToolWindow`, `ActivateDatabaseToolWindow`,
    `ActivateNotificationsToolWindow`, `ActivatePullRequestsToolWindow`,
    `ActivateTODOToolWindow`, `ActivateDocumentationToolWindow`,
    `ActivateInspectionResultsToolWindow`;
  - search and navigation popups: `SearchEverywhere`, `GotoClass`, `GotoFile`, `GotoSymbol`,
    `GotoLine`, `GotoAction`, `RecentFiles`, `RecentLocations`, `Switcher`,
    `FileStructurePopup`, `ShowBookmarks`, `Find`, `FindInPath`;
  - information at the caret: `QuickJavaDoc`, `ParameterInfo`, `ShowErrorDescription`;
  - dialogs: `ShowSettings`, `Help.KeymapReference`, `About`;
  - the window: `ToggleFullScreen`, `TogglePresentationMode`, `ToggleDistractionFreeMode`,
    `ToggleZenMode`, `HideAllWindows`, `HideActiveWindow`, `HideSideWindows`,
    `MaximizeToolWindow`, `JumpToLastWindow`, `ExpandAllRegions`, `CollapseAllRegions`,
    `ZoomInIdeAction`, `ZoomOutIdeAction`, `ResetIdeScaleAction`.
- **Every other action** (`ReformatCode`, `Run`, `SaveAll`, `Vcs.Push`,
  `ActivateTerminalToolWindow`, another plugin's command, …) only when its id is listed in
  `permissions.commands`. The install prompt shows the list as "Run IDE actions". `editor:
  write` does not include it: a plugin that may edit the open file could otherwise write a
  line and have an action run it. The call is rejected with
  `plugin … has no permission to run the action …` otherwise.

Use the PHPStorm action id; Forge follows it to the command that implements it.

## Enforcement

- The plugin's code runs in a sandboxed iframe with an opaque origin and
  `Content-Security-Policy: default-src 'none'`: it cannot reach Forge's DOM, Tauri's IPC,
  storage or the network. Every request goes through the host by `postMessage`.
- File paths must be absolute. Forge resolves `..` and symbolic links before comparing them
  with the granted folders, so a link inside an allowed folder cannot point outside of it.
- `${project}` is the open local project; without one (or for remote projects) no project
  scope applies. `${pluginData}` is `<data dir>/forge/plugin-data/<id>`, removed on uninstall.
- Network requests must be `http` or `https` to a granted host; IP addresses and other schemes
  are refused.
- Programs are found on `PATH` and run without a shell.
- Settings writes are checked against the setting's declared type, like the Settings dialog.
- Downloaded packages must match the permissions their marketplace listing showed, or the
  install is refused.

## Safe Mode

In an untrusted project ([Project trust](../../user/project-trust.md)) Forge refuses:

- loading plugins that declare `process` or a `${project}` write scope;
- `process.run` for every plugin;
- writing files inside the project.

Reading files and the other permissions still work, as reading does not run project code.
Icon themes load in Safe Mode too.

## Limits

API 1 grants permissions per plugin, not per call, and cannot narrow a scope after install
other than by uninstalling. Rust enforces file, network, program and settings access and
decides which IDE actions a plugin may run; editor access is enforced by the host in the
webview, which is the only place that has the editor.
