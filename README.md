# Roostly

**A Linux terminal for people who work with AI coding agents.**

Roostly combines a modern tabbed terminal, persistent sessions, and first-class support for
terminal-based agent CLIs. Close the window, reopen it, and your shells are still there. Tabs can
show when an agent needs confirmation, hit an error, finishes, or is working, and the built-in
statistics page tracks input/output token usage per session and project.

## Highlights

- **Persistent sessions.** A small daemon (`termd`) owns the PTYs. The GUI can be closed,
  restarted, or crash without killing your shells. Layout, scrollback, and attention state are
  restored on reconnect.
- **Project-style tabs and panes.** Tabs can be renamed and reordered by drag and drop. Split any
  pane horizontally or vertically and resize the ratio by dragging the divider.
- **Attention badges for agents.** Tabs show `?` for confirmation/input, `!` for errors, `✓` for
  done, and `*` while an agent is working. The focused pane shows a message chip with the source
  (hook, adapter, or screen heuristic).
- **Hooks and plugins.** The `roostly-notify` helper integrates with Claude Code, opencode, and
  Codex. Screen heuristics act as a fallback for CLIs without hooks.
- **Token statistics.** Input and output tokens are recorded as deltas in a local JSONL file and
  shown in a dashboard with period filters, KPI cards, daily activity, a weekly heatmap,
  project/session breakdowns, and CSV export.
- **English and Spanish UI.** The interface starts in English and includes a complete Spanish
  translation. Switch languages at runtime from **View → Language** or **Preferences**.
- **Modern terminal interaction.** Mouse selection, double-click word selection, triple-click line
  selection, context menus, middle-click primary paste, bracketed paste, and wheel scrolling that
  works inside full-screen TUIs.
- **Image paste.** Copy an image and press `Ctrl+V`; Roostly saves it as a PNG and inserts its path
  so agent CLIs can attach it.
- **Careful defaults.** Local-only Unix socket, no telemetry, no network calls, and configurable
  retention for usage records.

## Requirements

- Linux with X11 or Wayland.
- Rust 1.90 or newer (edition 2024).
- OpenGL support for the `glow` renderer.
- A clipboard tool is not required: Roostly reads text and images through `arboard`. Individual
  CLIs may still use their own clipboard helpers for their native image flows.

## Install

```bash
git clone https://github.com/jaaparenas/roostly.git
cd roostly
./packaging/install.sh
roostly
```

The install script builds the release binaries and installs:

- `~/.local/bin/roostly`
- `~/.local/bin/roostly-notify`
- `~/.local/share/applications/roostly.desktop`

The session daemon is embedded in the `roostly` binary and starts automatically (`roostly --termd`).
No separate daemon installation is needed.

## Development

```bash
cargo run -p roostly
cargo test --workspace
cargo build --release -p roostly
```

The workspace layout:

```
crates/app       GUI (eframe/egui)
crates/termd     PTY + vt100 + journal + persistent session daemon
crates/core      workspace, settings, paths, split geometry
crates/protocol  versioned daemon protocol and event types
crates/notify    roostly-notify helper and agent adapters
integrations/    Claude Code, opencode, and Codex examples
packaging/       install script and desktop entry
```

## First run and state

By default Roostly stores its state in XDG directories:

- State: `$XDG_STATE_HOME/roostly` (usually `~/.local/state/roostly`)
- Runtime socket/pid: `$XDG_RUNTIME_DIR/roostly` (usually `/run/user/<uid>/roostly`)
- Usage events: `<state>/usage/events.jsonl`
- Pasted images: `<state>/paste/`
- Daemon logs: `<state>/logs/termd.log`

Overrides for development or isolated profiles:

```bash
ROOSTLY_STATE_DIR=/tmp/roostly-state \
ROOSTLY_RUNTIME_DIR=/tmp/roostly-run \
cargo run -p roostly
```

Sessions inherit `ROOSTLY_SESSION_ID`, `ROOSTLY_SOCKET`, `ROOSTLY_STATE_DIR`, and
`ROOSTLY_SESSION_LABEL`, so tools running inside a pane can report attention, labels, activity, and
usage back to the daemon.

## Working with agent CLIs

The `roostly-notify` helper sends events to the daemon over the local Unix socket. Typical calls:

```bash
roostly-notify attention --kind confirmation --message "Allow npm install?"
roostly-notify usage --input 1200 --output 340
roostly-notify clear
roostly-notify label "api"
```

The helper understands Claude Code hooks (`Notification`, `PermissionRequest`, `Stop`,
`SessionEnd`), an opencode plugin (`permission.asked/replied`, `question.*`, `session.idle/error`),
and Codex hooks (`PermissionRequest`, `Stop`, `SessionEnd`). Usage is read from transcripts or
rollout files by offsets, so restarting the GUI does not double count.

Quick installation:

```bash
# Claude Code: merge this file into ~/.claude/settings.json
integrations/claude-code/settings.example.json

# Codex: merge this file into ~/.codex/hooks.json
integrations/codex/hooks.example.json

# opencode: install the plugin
mkdir -p ~/.config/opencode/plugins
cp integrations/opencode/roostly-status.js ~/.config/opencode/plugins/
```

If a CLI has no hooks installed, the screen-pattern fallback still detects common confirmation
prompts. The ready-to-copy examples are in [`integrations/`](integrations/).

## Attention model

Each session has its own attention state in the daemon. Priority is:

```
NeedsConfirmation > Error > NeedsInput > Done > Working
```

- The active tab also shows its badge; the focused pane adds a message chip with the detail.
- Writing to a pane dismisses its attention by default (configurable).
- `Ctrl+Shift+A` jumps to the next pending tab.
- Attention survives closing and reopening the GUI because it lives in the daemon.

## Statistics

Open **View → Statistics** (`Ctrl+Shift+S`):

- Period filters: Today, Last 7 days, Last 30 days, All time.
- KPI cards: input, output, total, sessions, turns.
- Daily activity chart with input/output series.
- “When they work” weekly heatmap by local weekday and hour.
- Breakdown by project/session label and by session.
- CSV export to `usage/export-<timestamp>.csv`.
- Configurable retention in months; old and corrupt records are pruned at startup.

Only input and output token quantities are tracked. Cost estimation and per-model grouping are out
of scope for this version.

## Tabs and panes

- **New tab:** `Ctrl+Shift+T` or the `+` button.
- **Rename tab:** `F2` or double-click the tab title.
- **Reorder tabs:** drag a tab title to a new position. A line marks the insertion point; the order
  is saved in `workspace.json`.
- **Close tab:** `×` on the tab or right-click → Close.
- **Split right:** `Ctrl+Shift+D`; **split down:** `Ctrl+Shift+B`.
- **Focus panes:** `Ctrl+Alt+arrow keys`.
- **Close pane:** `Ctrl+Shift+W`.
- **Resize:** drag the divider between panes.

Right-click a tab for New/Rename/Close, or right-click a pane for Copy, Paste, Select all, New tab,
Split, Close pane, Preferences, and Statistics.

## Mouse, copy, and paste

- Drag to select text; double-click selects a word; triple-click selects a line.
- `Ctrl+Shift+C` copies the selection, or the visible screen if there is no selection.
- `Ctrl+V` / `Ctrl+Shift+V` pastes text; the middle mouse button pastes the X11 primary selection.
- Right-click opens the contextual menu.
- Wheel scrolling moves the terminal scrollback for normal shells. In full-screen TUIs (opencode,
  Claude Code, `less`, `vim`, …) the wheel is forwarded as SGR mouse events so the application
  scrolls its own view. `Shift+PgUp` / `Shift+PgDn` also works inside those apps.
- Copying an image and pressing `Ctrl+V` saves it under `<state>/paste/` and inserts the absolute
  path into the prompt. Agent CLIs that accept local image paths (Claude Code, opencode) show it as
  an attachment.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| New tab | `Ctrl+Shift+T` |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Rename tab | `F2` or double-click |
| Next attention | `Ctrl+Shift+A` |
| Statistics | `Ctrl+Shift+S` |
| Preferences | `Ctrl+,` |
| Split right / down | `Ctrl+Shift+D` / `Ctrl+Shift+B` |
| Close pane | `Ctrl+Shift+W` |
| Focus panes | `Ctrl+Alt+←/→/↑/↓` |
| Copy / paste | `Ctrl+Shift+C` / `Ctrl+V` or `Ctrl+Shift+V` |
| Paste image | `Ctrl+V` with an image in the clipboard |
| Scrollback | wheel, `Shift+PgUp/PgDn`, `Shift+Home/End` |
| Zoom in / out / reset | `Ctrl++` / `Ctrl+-` / `Ctrl+0` |
| Keyboard shortcuts | `F1` |
| Quit | `Ctrl+Shift+Q` |

## Preferences

Open with `Ctrl+,` or **Edit → Preferences**:

- Interface language: System, English, Español.
- Show token usage in panes.
- Screen-based attention heuristic.
- Dismiss attention when writing to a pane.
- Usage retention in months.
- Data path and privacy note.

## Architecture

```
┌─────────────────────────────┐
│  roostly (GUI, eframe/egui) │
└──────────────┬──────────────┘
               │ Unix socket (protocol v3)
┌──────────────▼──────────────┐
│  termd                      │
│  PTY · vt100 · journal      │
│  attention · usage · labels │
└──────────────┬──────────────┘
               │
      local state directory
```

The GUI is a thin client. The daemon owns the PTYs and the authoritative terminal state, so the GUI
can reconnect without losing sessions. The daemon binds a private Unix socket in the runtime
directory, and the protocol is versioned (`PROTOCOL_VERSION = 3`). The workspace schema is versioned
separately (`schema_version = 2`).

## Data and privacy

- All state is local.
- The daemon listens on a Unix socket, not a network port.
- No telemetry is collected by Roostly.
- Agent transcripts are read locally and only token counts are stored.
- Usage records can be pruned by age; pasted images are pruned to the most recent 100 files.
- Clipboard access is user-initiated (copy/paste, middle-click, image paste).

## Scope

Roostly is a local Linux terminal focused on persistent sessions and coding-agent workflows.

**Supported:** Linux with X11 or Wayland, local PTYs, tabs and splits, persistent sessions, English
and Spanish UI, attention badges and hooks/plugins, token statistics, mouse/clipboard handling, and
image paste by path.

**Not in scope:** Windows and macOS, remote session management, terminal graphics protocols
(Kitty/iTerm2/Sixel), cost estimation, cloud sync, team collaboration, and a plugin marketplace.

**Known limitations:** screen-pattern attention is best effort; image attachment depends on the
receiving CLI; workspace and protocol schemas may evolve during the 0.x series; only input/output
token quantities are tracked; pasted images are pruned to the 100 most recent files.

## License

MIT — see [`LICENSE`](LICENSE).

Copyright (c) 2026 Jorge Arenas.
