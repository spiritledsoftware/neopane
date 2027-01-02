# Architecture

Read when changing daemon, provider, CLI, or screen modules.

`neopane` in a terminal starts a background daemon (`src/daemon/serve.rs`) that runs one Neovim with external windows. In a pane of a built-in provider (Rex, tmux, zellij, herdr, the Herdr app, or Tern), that pane provider shows each window in its own pane; elsewhere the windows are drawn in the terminal. Contracts live in `docs/attach-protocol.md`, `docs/capabilities.md`, and `docs/config.md`.

## Neovim bridge

`src/nvim/windows.lua` runs inside Neovim and keeps every window external, except a hidden anchor per tab page. It tells the daemon about window changes with `<name>_*` notes, `<name>` being `NAME` in `src/name.rs` (ADR 0005). `src/nvim/windows.rs` parses those notes, and tests it against a real Neovim.

## Daemon & reconciliation

`src/daemon/` holds the daemon. After each Neovim flush, `Daemon::reconcile` gives new windows and float groups panes and hangs up the panes whose windows closed. It also places the panes of a tab page's windows in its tab page area, as the `<name>_layout` notes say, through the pane provider's `place_beside` and `resize` (`TabPlacement`).

## CLI & control

`src/cli/` parses the command line by hand: own options first, then Neovim's arguments, read by Neovim's rules (ADR 0014). `list`, `status`, and `kill` send control requests (`src/daemon/control.rs`), which the daemon answers in `src/daemon/daemon/control.rs` from what it tracks, never asking Neovim; `src/cli/report.rs` prints their replies, its JSON only ever gaining fields. `open`, sent from a daemon's own `:terminal` (ADR 0015), is the exception: `src/daemon/daemon/open.rs` asks Neovim for the file's window without blocking the loop, and with `wait`, answers once Neovim's `<name>_done` note says the file is done.

## Config child

`src/config/` runs the user's config in a config child, the hidden `config-child` command, and checks what its `provider` returned with the daemon's own rules (ADR 0007). The child sends a plain tree back in a frozen encoding (`src/config/tree.rs`, `src/config/wire.rs`): a daemon reads answers from a newer binary after an upgrade in place.

## Attach protocol

`src/attach/` defines the attach protocol: its frames, hello, pane ids, and attach command (`docs/attach-protocol.md`, ADR 0013). Each Neovim pane's terminal runs a helper (`<name> attach`) that connects to the daemon for one attach.

## Fallback pane layout

With no pane provider, or when one can't give a window a terminal, a new window is drawn in its origin pane, laid out as Neovim lays out splits: `src/daemon/pane_layout.rs` keeps each pane's layout of each tab page it holds, and `PaneView::frame_laid_out` draws the one it shows (ADRs 0009, 0012).

## Pane provider seam & built-ins

`src/daemon/provider.rs` is the pane provider seam: the daemon asks a capability (`Ask`) and reads answers and events (`ProviderEvent`); `src/daemon/asks.rs` queues the asks, times them out, and falls back.

`src/providers/` holds the pane providers:

- **Rex** (`src/providers/rex/`): built directly into neopane and never paired.
- **Command runner** (`src/providers/command/`): runs a config's capability commands on a loop of its own, watched under `Token::Provider`; `docs/capabilities.md` is their contract (ADR 0006).
- **Table-driven built-ins** (`src/config/builtin.rs`): tmux, herdr, zellij, the Herdr app, and Tern are built in as tables whose every capability runs `{exe} provider builtin NAME CAPABILITY`, `{exe}` being the daemon's own binary. The hidden `provider builtin` command (`src/providers/builtin.rs`), which `src/main.rs` dispatches before the CLI parses anything, speaks the capability contract for each, in `src/providers/tmux/`, `src/providers/herdr/`, `src/providers/zellij/`, `src/providers/herdr_app/`, and `src/providers/tern/` (ADR 0016):
  - **herdr** speaks its socket API, opens by moving a pane (ADR 0017), and places and resizes that way too, by way of a tab of its own and its split ids (ADR 0018).
  - **The Herdr app** (`herdr-app`, distinct from herdr) reads an hc core's JSON-RPC socket and acts through the `herdr-app` command (ADR 0019), opening beside with a split that runs the attach, its keep off, and sizing by weights (ADR 0020).
  - **Tern** speaks its Tern daemon's length-prefixed proto3 socket directly for one Tern window and edits `Structure` JSON via `SwapLayout` (ADR 0022).
- **Neutral helpers**:
  - `src/providers/tty.rs` proves a terminal by its device, or by its process's session leader, for any pane provider's `find`.
  - `src/providers/deadline.rs`, neutral but for the built-in providers alone, never the core, waits on a socket or a command with a deadline for them.

## Provider selection, live layout & focus

- **Selection**: A self-attach chooses the pane provider with the user's config, run in the config child on a thread of its own, else the built-in default, from its hello, its `inside` proofs on a thread of their own when the environment names several built-ins (`src/providers/choose.rs`, `config::default_of`), and the daemon confirms it with `find` and checks later attaches' reach (`src/daemon/daemon/choosing.rs`).
- **`provider check`** (`src/providers/check/`): chooses as a self-attach in its own terminal would, outside any daemon, asks only `find`, through the same seam, and reports it.
- **Lifetime**: The daemon holds one pane provider at a time, as a `Box<dyn PaneProvider>`: kept while a terminal in its reach is attached or on its way, dropped otherwise or when it is `Gone`; the next self-attach chooses again, and the panes attached before rejoin as `find` says.
- **Live layout**: A pane provider's live layout (`src/daemon/live_layout.rs`) gives each pane its layout area: Neovim's screen is the current pane's, and each area has its own tabline panes (ADR 0008).
- **Focus**: `focus` and `focus_direction` are asked through the pane provider too, one running and the newest waiting; `src/daemon/provider_focus.rs` tells the user's focus moves from the daemon's own landing. A pane provider that hears a move before it can tell where focus is says so (`ProviderEvent::FocusHeard`: the command runner's `events` line, waiting for a report), and the daemon's focus acts are parked until it tells, so the user's move stands (SPI-1190).

## Screen, Rex client & terminal

- `src/screen/` draws grids into panes.
- `src/rex/` is the Rex WebSocket client and knows nothing of `<name>`.
- `src/term/` handles key input and the terminal.

## ADR index

- `docs/adr/0001-neovims-screen-stays-the-rex-window.md`
- `docs/adr/0002-neorex-draws-the-built-in-tabline-itself.md`
- `docs/adr/0003-a-daemon-outlives-its-last-pane-only-while-neovim-has-unsaved-changes.md`
- `docs/adr/0004-daemons-are-found-by-name-in-a-per-user-directory-under-tmp.md`
- `docs/adr/0005-neorex-becomes-neopane-with-no-aliases-for-its-old-names.md`
- `docs/adr/0006-every-pane-provider-capability-is-an-optional-one-shot-command.md`
- `docs/adr/0007-the-users-own-lua-chooses-a-daemons-one-pane-provider.md`
- `docs/adr/0008-neovims-screen-is-the-size-of-the-current-panes-layout-area.md`
- `docs/adr/0009-neorex-not-neovim-lays-out-the-windows-a-pane-shows.md`
- `docs/adr/0010-a-float-group-with-no-float-group-pane-is-drawn-in-a-pane-on-a-screen-shrunk-to-fit-it.md`
- `docs/adr/0011-neovims-current-tab-page-follows-the-current-pane.md`
- `docs/adr/0012-a-tab-page-gets-a-tab-page-area-from-open-tab-page-else-stays-whole-in-the-pane-it-opened-in.md`
- `docs/adr/0013-a-pane-attaches-with-a-framed-hello-handing-its-terminal-over-on-unix-or-relaying-it.md`
- `docs/adr/0014-own-options-come-first-and-command-words-never-name-files.md`
- `docs/adr/0015-a-file-opened-from-a-daemons-own-terminal-is-waited-for.md`
- `docs/adr/0016-built-in-pane-providers-other-than-rex-are-tables-that-run-neopane-itself.md`
- `docs/adr/0017-herdrs-pane-provider-opens-a-terminal-in-a-new-tab-and-moves-it.md`
- `docs/adr/0018-herdrs-pane-provider-places-through-a-tab-of-its-own-and-sizes-by-its-split-ids.md`
- `docs/adr/0019-the-herdr-apps-pane-provider-is-a-built-in-of-its-own-named-herdr-app.md`
- `docs/adr/0020-the-herdr-apps-pane-provider-reads-the-hc-cores-socket-and-changes-the-window-through-herdr-app.md`
- `docs/adr/0021-a-neovim-panes-terminal-shows-the-program-status-of-its-terminal-buffers.md`
- `docs/adr/0022-terns-pane-provider-speaks-its-daemons-socket-for-one-tern-window.md`
