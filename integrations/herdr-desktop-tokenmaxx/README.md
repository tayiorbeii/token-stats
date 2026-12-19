# `herdr-desktop-tokenmaxx` — Herdr Desktop (`dev.herdr.app`) Native GPUI Mod

Native JavaScript GPUI mod for **Herdr Desktop (`v0.1.21+`)** displaying live `ccstat quota` headroom, reset countdowns, surplus alerts, and one-click token-maxxing prompts on **macOS**, **Linux**, and **Windows**.

> Why a separate mod? Herdr Desktop runs its own GPUI mod runtime (`mods/` + `herdr-app.sock`), separate from the Herdr TUI socket (`herdr.sock`). See [`integrations/herdr-tokenmaxx`](../herdr-tokenmaxx/README.md) for the TUI plugin.

## Features

- **Compact Sidebar Card (`view: "sidebar"`)**: Theme-aware status dot, top surplus headline (`PUSH!`), compact provider remaining pills (`codex 5h 88% · agy 5h 85%`), proportional progress bar, and live reset countdowns.
- **Interactive Overlay Dashboard (`mod.open {"name": "tokenmaxx"}`)**: Full scrollable provider/window table, live refresh (`Refresh Live`), alert test (`Test Alert`), one-click **Copy Kickoff Prompt** to paste into flagship/fast-mode sessions, and **New Tab** shortcut.
- **Clickable In-App Toasts + Sound**: Reads OS-specific cache files (`~/Library/Caches/ccstat/quota-snapshot.json` on macOS, `~/.cache/ccstat/quota-snapshot.json` on Linux, `%LOCALAPPDATA%\ccstat\quota-snapshot.json` on Windows) and falls back to `ccstat quota --json` with independent 30-minute cooldown deduplication in `localStorage`. Clicking a toast opens the full quota dialog; `playSound("done" | "blocked")` cues urgency.
- **Opt-in Dock Badge (macOS)**: Set `"dockBadge": true` in layout props to display `"MAX"` when `push_hard` capacity is ready or `"!"` when throttled/exhausted.
- **Safe offline check (`checking()`)**: Passes `herdr-app check` with zero background spawns or file mutations.

## Install & Validate per Platform

First ensure `ccstat` is installed (`cargo install --path .`) and `herdr-app` is on `PATH`.

### macOS & Linux

App home defaults to `~/.config/herdr-app` (or `$XDG_CONFIG_HOME/herdr-app`, overridable via `$HERDR_APP_HOME`):

```bash
cd /path/to/token-stats
./integrations/herdr-desktop-tokenmaxx/install.sh --with-layout
```

Switch Herdr Desktop to the cloned personal layout (`layouts/main-tokenmaxx.json`) via the Command Palette or CLI:

```bash
herdr-app do layout.switch '{"name":"main-tokenmaxx"}'
```

### Windows (PowerShell)

App home defaults to `$env:APPDATA\herdr-app` (or `$env:HERDR_APP_HOME`):

```powershell
$AppHome = if ($env:HERDR_APP_HOME) { $env:HERDR_APP_HOME } else { "$env:APPDATA\herdr-app" }
$ModDst  = "$AppHome\mods\tokenmaxx"

New-Item -ItemType Directory -Force -Path "$AppHome\mods" | Out-Null
if (Test-Path $ModDst) { Remove-Item -Recurse -Force $ModDst }
Copy-Item -Recurse C:\path\to\token-stats\integrations\herdr-desktop-tokenmaxx $ModDst

# Validate mod before opening Herdr Desktop:
herdr-app check $ModDst
```

To add the sidebar meter on Windows without overwriting shipped `main.json`, copy `layouts\main.json` to `layouts\main-tokenmaxx.json`, insert the `block` object from [`layout-snippet.json`](./layout-snippet.json) right before the `sidebar-footer` node, and switch layout:

```powershell
herdr-app do layout.switch '{"name":"main-tokenmaxx"}'
```

> Note: On macOS/Linux/Windows, if `ccstat` is installed outside the default GUI `PATH`, pass `"ccstatBin": "/abs/path/to/ccstat"` in `layout-snippet.json` `props`.

> To show quota from a machine Herdr Desktop is connected to (for example, agents running on a Linux box while the window runs on a laptop), add `"machine": "<name from herdr-app machines>"` to the block's `props`. ccstat then runs on that machine, which needs `ccstat` installed on its login-shell `PATH` (or set `ccstatBin` to its path there).

### Provider credentials for a GUI-launched app (CLIProxyAPI and others)

Herdr Desktop's `exec` gets `HOME` and the **login shell's `PATH`**. On macOS, a Finder or Dock launch does **not** inherit other variables exported in `~/.zshrc` or `~/.bashrc`. So a key that lives only in a shell export (for example a CLIProxyAPI management key referenced through `management_key_env`) is invisible to the mod, even though `ccstat quota` works in your terminal.

Keep provider credentials in **ccstat's config file**, which reads the same way from GUI apps and terminals:

| OS | Path |
|---|---|
| macOS | `~/Library/Application Support/ccstat/config.toml` |
| Linux | `~/.config/ccstat/config.toml` |
| Windows | `%APPDATA%\ccstat\config.toml` |

[`ccstat-cliproxy.example.toml`](./ccstat-cliproxy.example.toml) shows the `[quota.cliproxy]` and `[[quota.cliproxy.hubs]]` keys. If you put `management_key` inline, `chmod 600` the file. Then run `ccstat quota --no-cache` once. The mod reads the refreshed cache (`quota-snapshot.json`) within one refresh tick and shows `cpa:<account>` rows.

Claude rows (`claude 5h`, `claude 7d`, `claude/fable 7d`, ...) are your Claude Code login's **real usage**, read with the login token ccstat finds in the macOS Keychain (`Claude Code-credentials`) or `~/.claude/.credentials.json`. The `security` lookup works from a GUI launch too. If the login token has expired, the mod keeps showing the last good reading until its window resets; run `claude` once to refresh. Only when no login is found does a `claude/est` row appear: a **local estimate** of the direct Claude plan's 5-hour block, built from `~/.claude` logs. Sessions sent through CLIProxyAPI (`~/.t3/claude-cliproxyapi`) are excluded because the hub bills them, and they appear as `cpa:<account>` rows instead. Estimate rows never raise alerts. A percentage ccstat cannot determine is shown as `n/a`, never as 0%.

## Trigger Refresh / Alert Externally

```bash
herdr-app do tokenmaxx.refresh
herdr-app do tokenmaxx.alert
```
