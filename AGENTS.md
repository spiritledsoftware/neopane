# neopane

`neopane` in a terminal starts a background daemon (`src/daemon/serve.rs`) that runs one Neovim with external windows; in a pane of a built-in provider (Rex, tmux, zellij, herdr, the Herdr app or Tern) that provider shows each window in its own pane, and elsewhere the windows are drawn in the terminal. The layers:

- `src/nvim/windows.lua` runs inside Neovim and keeps every window external, except a hidden anchor per tab page. It tells the daemon about window changes with `<name>_*` notes, `<name>` being `NAME` in `src/name.rs`. `src/nvim/windows.rs` parses those notes, and tests it against a real Neovim.
- `src/daemon/` holds the daemon. After each Neovim flush, `Daemon::reconcile` gives new windows and float groups panes and hangs up the panes whose windows closed. It also places the panes of a tab page's windows in its tab page area, as the `<name>_layout` notes say, through the pane provider's `place_beside` and `resize` (`TabPlacement`).
- `src/cli/` parses the command line by hand: own options first, then Neovim's arguments, read by Neovim's rules (ADR 0014). `list`, `status` and `kill` send control requests (`src/daemon/control.rs`), which the daemon answers in `src/daemon/daemon/control.rs` from what it tracks, never asking Neovim; `src/cli/report.rs` prints their replies, its JSON only ever gaining fields. `open`, sent from a daemon's own `:terminal` (ADR 0015), is the exception: `src/daemon/daemon/open.rs` asks Neovim for the file's window without blocking the loop, and with `wait`, answers once Neovim's `<name>_done` note says the file is done.
- `src/config/` runs the user's config in a config child, the hidden `config-child` command, and checks what its `provider` returned with the daemon's own rules (ADR 0007). The child sends a plain tree back in a frozen encoding (`tree.rs`, `wire.rs`): a daemon reads answers from a newer binary after an upgrade in place.
- `src/attach/` defines the attach protocol: its frames, hello, pane ids and attach command (`docs/attach-protocol.md`).
- With no pane provider, or when one can't give a window a terminal, a new window is drawn in its origin pane, laid out as Neovim lays out splits: `src/daemon/pane_layout.rs` keeps each pane's layout of each tab page it holds, and `PaneView::frame_laid_out` draws the one it shows (ADRs 0009, 0012).
- `src/daemon/provider.rs` is the pane provider seam: the daemon asks a capability (`Ask`) and reads answers and events (`ProviderEvent`); `src/daemon/asks.rs` queues the asks, times them out and falls back. `src/providers/` holds the pane providers: Rex's, built in (`providers/rex/`), and the command runner (`providers/command/`), which runs a config's capability commands on a loop of its own, watched under `Token::Provider`; `docs/capabilities.md` is their contract. tmux's, herdr's, zellij's, the Herdr app's and Tern's are built in as tables (`src/config/builtin.rs`) whose every capability runs `{exe} provider builtin NAME CAPABILITY`, `{exe}` being the daemon's own binary: the hidden `provider builtin` command (`src/providers/builtin.rs`), which `main.rs` dispatches before the CLI parses anything, speaks the capability contract for each, in `src/providers/tmux/`, `src/providers/herdr/`, `src/providers/zellij/`, `src/providers/herdr_app/` and `src/providers/tern/` (ADR 0016; herdr's speaks its socket API, opens by moving a pane, ADR 0017, and places and resizes that way too, by way of a tab of its own and its split ids, ADR 0018; the Herdr app's, `herdr-app`, is not herdr's: it reads an hc core's JSON-RPC socket and acts through the `herdr-app` command, ADR 0019, opening beside with a split that runs the attach, its keep off, and sizing by weights, ADR 0020; Tern's speaks its Tern daemon's length-prefixed proto3 socket directly for one Tern window and edits `Structure` JSON via `SwapLayout`, ADR 0022). `providers/deadline.rs`, neutral but for the built-in providers alone, never the core, waits on a socket or a command with a deadline for them. A self-attach chooses the pane provider with the user's config, run in the config child on a thread of its own, else the built-in default, from its hello, its `inside` proofs on a thread of their own when the environment names several built-ins (`src/providers/choose.rs`, `config::default_of`), and the daemon confirms it with `find` and checks later attaches' reach (`src/daemon/daemon/choosing.rs`). `provider check` (`src/providers/check/`) chooses as a self-attach in its own terminal would, outside any daemon, asks only `find`, through the same seam, and reports it. The daemon holds one at a time, as a `Box<dyn PaneProvider>`: kept while a terminal in its reach is attached or on its way, dropped otherwise or when it is `Gone`; the next self-attach chooses again, and the panes attached before rejoin as `find` says. A pane provider's live layout (`src/daemon/live_layout.rs`) gives each pane its layout area: Neovim's screen is the current pane's, and each area has its own tabline panes (ADR 0008). Focus and `focus_direction` are asked through it too, one running and the newest waiting; `src/daemon/provider_focus.rs` tells the user's focus moves from the daemon's own landing. A pane provider that hears a move before it can tell where focus is says so (`ProviderEvent::FocusHeard`: the command runner's `events` line, waiting for a report), and the daemon's focus acts are parked until it tells, so the user's move stands (SPI-1190).
- `src/screen/` draws grids into panes. `src/rex/` is the Rex WebSocket client and knows nothing of `<name>`. `src/term/` handles key input and the terminal.

The core knows nothing of Rex, or of any other pane provider. Nothing in `src/daemon/`, `src/screen/`, `src/nvim/` or `src/term/` may name `crate::rex` or a pane provider's module (`crate::providers::rex`, and tmux's, zellij's, herdr's, the Herdr app's and Tern's); the core reaches them only through the neutral modules of `crate::providers` (`choose`, `command`, `tty`) and the `PaneProvider` trait, and a test in `tests/boundary.rs` fails if it does. `providers/tty.rs` proves a terminal by its device, or by its process's session leader, for any pane provider's `find`. Something only Rex needs goes in Rex's pane provider, behind a capability every pane provider could offer.

A new note is a change on both sides: `note` in `windows.lua`, and the parser in `windows.rs`.

Every user-visible name comes from `NAME` in `src/name.rs` (ADR 0005): Neovim variables, highlight groups, notes, Rex labels, log prefixes, file names. `windows.lua` gets it as an argument of its chunk.

## Tests

Keep the suite small — **when in doubt, leave a test out**. Write a test only when it proves something you cannot verify by reading the code: an end-to-end behaviour against a real component (Neovim, Ghostty golden frames, a real multiplexer, PTY/socket lifecycle), a non-obvious algorithmic or state-machine invariant where subtle bugs hide (split geometry, focus ordering, input/layout parsing), or a repo-wide architectural guard (`tests/boundary.rs`). Prove each behaviour once at the highest real layer, and skip mirror tests, error-wording assertions, mock-call choreography, and per-branch permutations.

## Verify

- Several agents share the machine, so run only the tests that cover your change, one target per run: prefer `cargo nextest run --test <file>` (the files in `tests/`) or `cargo nextest run --lib <name filter>` for a unit test in `src/` (nextest runs each test in its own process in parallel; raw `cargo test` falls back to `RUST_TEST_THREADS = "1"` from `.cargo/config.toml` and runs serially). Don't run `just test` or a whole `cargo test` / `cargo nextest run`; CI runs fmt, clippy and the full suite on Linux on every push to `main` and every PR, and the suite on macOS for PRs that change code (not drafts or bot bumps; `main` pushes skip macOS). Tests that need Neovim skip when `nvim` isn't installed, so a pass without `nvim` proves less; with `CI` set they panic instead. The Herdr app's tests (`tests/herdr_app.rs`) skip the same way without `hc` (CI installs it with `scripts/install-hc.sh`). Tern's live tests (`tests/tern.rs`) skip without `tern` (CI installs it with `scripts/install-tern.sh`).
- After changing what gets drawn (`src/screen/`, `PaneView`), run `scripts/golden.sh --test golden`, with a test-name filter after it for one frame. It checks every frame through Ghostty's emulator (`libghostty-vt`, prebuilt on macOS and built with Zig 0.17 on Linux). Don't use `just golden`: it reruns the full `just test` first. CI doesn't run the golden tests.
- Format your changed Rust files with `rustfmt --edition 2024 <file>`. Clippy has no per-file mode, so leave it, and `just lint`, to CI. `windows.lua` has no formatter config: keep its two-space hand formatting. If your edit tool reformats Lua, write the file from a shell command instead.

## Pull requests and releases

A PR's title is a Conventional Commit (`feat: …`, `fix(tmux): …`, `docs: …`; `feat!:` for a breaking change), and its body ends with `Fixes #123` when it closes an issue. The squash merge makes them the commit on `main`, which release-please reads: `feat` and `fix` decide the next version, and `feat`, `fix`, `perf`, `revert` and `docs` get a line in `CHANGELOG.md`. The `PR title` check fails any other title. Never edit the version in `Cargo.toml`, `CHANGELOG.md` or `.release-please-manifest.json` by hand: merging release-please's release PR does, and its release runs `.github/workflows/release.yml` (CONTRIBUTING.md, Releases).

## Running it live

The daemon focuses Rex blocks and switches tabs, so a test instance in the user's own Rex session steals their focus. Test live in a session of your own (`rex new`), or in a PTY with `REX_SESSION` pointing at it.

Each daemon keeps its files in `$NEOPANE_TMPDIR` (else `/tmp`) `/neopane-<uid>/<daemon name>/` (ADR 0004, `src/daemon/dir.rs`), locked with `flock` while it runs. It logs to `log` there, kept after it ends; the next daemon of that name renames it `log.1`.

Install with `just install`. On macOS, a binary overwritten in place is killed at launch because the kernel keeps the old file's code signature. A running daemon keeps the binary it started with, so restart neopane to pick up a new build.

## Neovim behaviour that shapes the design

- External windows always move to the current tab page, so `windows.lua` records each window's home tab itself.
- `:tabclose` closes the current window's floats first, then the tab's other windows, external ones included. `windows.lua` reopens external windows that belong to other tabs.
- Plugins that draw with editor-relative floats, such as smear-cursor.nvim, land in the wrong place, because Neovim can't know where a pane's window is. Neovim starts with `g:neopane` set so configs can turn them off.

## Agent skills

### Issue tracker

Issues live in GitHub Issues on `spiritledsoftware/neopane`, reached through the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default labels: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.
