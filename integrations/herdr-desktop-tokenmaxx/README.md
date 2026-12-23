# `herdr-desktop-tokenmaxx` — Herdr Desktop (`dev.herdr.app`) Native GPUI Mod

Native JavaScript GPUI mod for **Herdr Desktop (`v0.1.21+`)** displaying live `ccstat quota` headroom, reset countdowns, surplus alerts, and one-click token-maxxing prompts on **macOS**, **Linux**, and **Windows**.

> Why a separate mod? Herdr Desktop runs its own GPUI mod runtime (`mods/` + `herdr-app.sock`), separate from the Herdr TUI socket (`herdr.sock`). See [`integrations/herdr-tokenmaxx`](../herdr-tokenmaxx/README.md) for the TUI plugin.

## Features

- **Compact Sidebar Card (`view: "sidebar"`)**: Theme-aware status dot, top surplus headline (`PUSH!`), compact provider remaining pills (`codex 5h 88% · agy 5h 85%`), proportional progress bar, and live reset countdowns.
- **Token budget dialog (`mod.open {"name": "tokenmaxx"}`)**: A 900×680 dialog with a fixed header (title, **Copy kickoff prompt**, Refresh, `⋯`, close) and key-hint footer; everything between scrolls as one region. It opens on a compact summary, one line per item under **USE NOW** (windows ccstat paces as push/surplus), **EASE OFF** (throttle or an empty login window) and **MODEL CAP** (an empty per-model cap such as Fable), for example `Claude Work 1 · 5 hours   88% left · 2h 54m`, at most four per group and then `+N more`, which scrolls to the first hidden login. The plain-words reason ("ahead of weekly pace") sits in each line's tooltip; a login's `· 1 reset available` stays visible. The Model cap tooltip names the tradeoff, for example another seat's Fable allowance versus that seat's 5h window, and says "other models still available" only when that seat's account windows have quota. Its **Compare Fable allowances** toggle (named after the capped model) highlights the matching cap rows across logins and never switches accounts. Below the summary, every login is a rounded card in a fixed order (Claude logins by account, then Codex, Antigravity, Copilot, others such as Command Code), two columns once the dialog is wider than about 1000px, titled in title case (`Claude · A`) with a plan badge when ccstat reports one and a muted scope line where model caps exist. Each window takes two lines: its name over a muted reset line (`Resets in 3d 17h`, exact local time such as `Fri 10:52` in the tooltip), a rounded bar coloured by ccstat's pacing state with an even-pace tick, and one value (`12% left`); model caps sit under their window. A verdict (Use now, Ease off, Empty, Capped) shows only when a window is not on pace, and a small `Bar: quota left · tick: time left` key sits above the cards. A login with saved resets (`reset_credits` in `ccstat quota --json`) shows a muted `1 reset` pill (tooltip: usable, saved, expiry, windows cleared) that becomes an accent `reset expires tomorrow` pill when a usable reset expires within 48h. ccstat's raw verdict key (`push_hard`) appears only in tooltips. Windows without reset data sit in a collapsed drawer that shows the count and lists each window when opened. A Command Code window past its included quota reads "Included quota capped · extra credits may be used" while it has a credit balance. Send test alert and New tab sit in the `⋯` menu. Keys: `R` refresh, `C` copy the kickoff prompt, `Esc` close.
- **Clickable In-App Toasts + Sound**: Reads OS-specific cache files (`~/Library/Caches/ccstat/quota-snapshot.json` on macOS, `~/.cache/ccstat/quota-snapshot.json` on Linux, `%LOCALAPPDATA%\ccstat\quota-snapshot.json` on Windows) and falls back to `ccstat quota --json` with independent 30-minute cooldown deduplication in `localStorage`. Clicking a toast opens the full quota dialog; `playSound("done" | "blocked")` cues urgency. A sidebar card sends them by default; `"toastOwner": false` in its layout props turns them off.
- **Editable kickoff prompt**: **Edit kickoff prompt** in the dialog's `⋯` menu (or `Tokenmaxx: Edit Kickoff Prompt` in the command palette) opens the template in a text box with **Save Prompt** and **Reset to Default**. **Copy kickoff prompt** fills that template with live quota through `ccstat quota prompt`. The template is shared with Pi and the Herdr TUI plugin (see [the kickoff prompt](../../README.md#the-kickoff-prompt)). Herdr Desktop loads mod changes when it opens a new copy of the mod, so after updating, reopen the dialog; the sidebar card picks them up when Herdr restarts.
- **Clickable In-App Toasts + Sound**: Reads OS-specific cache files (`~/Library/Caches/ccstat/quota-snapshot.json` on macOS, `~/.cache/ccstat/quota-snapshot.json` on Linux, `%LOCALAPPDATA%\ccstat\quota-snapshot.json` on Windows) and falls back to `ccstat quota --json` with independent 30-minute cooldown deduplication in `localStorage`. Clicking a toast opens the full quota dialog; `playSound("done" | "blocked")` cues urgency. A sidebar card sends them by default; `"toastOwner": false` in its layout props stops its automatic toasts (an explicit **Test Alert** still toasts). The dock badge follows `dockBadge` on its own, whether or not the card owns toasts.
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

> To show quota from a machine Herdr Desktop is connected to (for example, agents running on a Linux box while the window runs on a laptop), add `"machine": "<name from hc machine ls>"` to the block's `props`. ccstat then runs on that machine, which needs `ccstat` installed on its login-shell `PATH` (or set `ccstatBin` to its path there). `machine` must be a machine name (a non-empty string), or `null` (or absent) for this computer; any other value shows a config error instead of quietly reading local data. A card's details dialog always uses that card's target. A dialog opened from the command palette or a toast (Herdr can't pass props to those) uses the `machine` and `ccstatBin` of the most recently refreshed mounted sidebar card, fixed when the dialog opens; with no sidebar card refreshed in the last 90 seconds it runs locally. A remote sidebar card's headline starts with `[<machine>]`, the dialog header names the machine it is reading (`local` or `on <machine>`, also while loading or after an error), and toasts from a remote card start with `[<machine>]` (unprefixed toasts are local). Alert cooldowns are tracked per machine. An overlay block with its own `machine` or `ccstatBin` prop uses those instead.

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
herdr-app do tokenmaxx.prompt   # open the kickoff prompt editor (handled by the sidebar card)
```
