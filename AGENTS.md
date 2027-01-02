# neopane

`neopane` in a terminal starts a background daemon (`src/daemon/serve.rs`) that runs one Neovim with external windows; in a pane of a built-in provider (Rex, tmux, zellij, herdr, the Herdr app or Tern) that provider shows each window in its own pane, and elsewhere the windows are drawn in the terminal. Read `docs/agents/architecture.md` when changing daemon, provider, CLI, or screen modules; contracts: `docs/attach-protocol.md`, `docs/capabilities.md`, `docs/config.md`.

The core knows nothing of Rex, or of any other pane provider. Nothing in `src/daemon/`, `src/screen/`, `src/nvim/` or `src/term/` may name `crate::rex` or a pane provider's module (`crate::providers::rex`, and tmux's, zellij's, herdr's, the Herdr app's and Tern's); the core reaches them only through the neutral modules of `crate::providers` (`choose`, `command`, `tty`) and the `PaneProvider` trait, and a test in `tests/boundary.rs` fails if it does. Something only Rex needs goes in Rex's pane provider, behind a capability every pane provider could offer.

A new note is a change on both sides: `note` in `windows.lua`, and the parser in `windows.rs`.

Every user-visible name comes from `NAME` in `src/name.rs` (ADR 0005): Neovim variables, highlight groups, notes, Rex labels, log prefixes, file names. `windows.lua` gets it as an argument of its chunk.

## Tests

Keep the suite small — **when in doubt, leave a test out**. Write a test only when it proves something you cannot verify by reading the code: an end-to-end behaviour against a real component (Neovim, Ghostty golden frames, a real multiplexer, PTY/socket lifecycle), a non-obvious algorithmic or state-machine invariant where subtle bugs hide (split geometry, focus ordering, input/layout parsing), or a repo-wide architectural guard (`tests/boundary.rs`). Prove each behaviour once at the highest real layer, and skip mirror tests, error-wording assertions, mock-call choreography, and per-branch permutations.

## Verify

- Targeted tests only: prefer `cargo nextest run --test <file>` (the files in `tests/`) or `cargo nextest run --lib <name filter>` for a unit test in `src/` (nextest runs each test in its own process in parallel; raw `cargo test` falls back to `RUST_TEST_THREADS = "1"` from `.cargo/config.toml` and runs serially). Don't run `just test` or a whole `cargo test` / `cargo nextest run`; CI runs fmt, clippy and the full suite on Linux on every push to `main` and every PR, and the suite on macOS for PRs that change code (not drafts or bot bumps; `main` pushes skip macOS). Tests that need Neovim skip when `nvim` isn't installed, so a pass without `nvim` proves less; with `CI` set they panic instead. The Herdr app's tests (`tests/herdr_app.rs`) skip the same way without `hc` (CI installs it with `scripts/install-hc.sh`). Tern's live tests (`tests/tern.rs`) skip without `tern` (CI installs it with `scripts/install-tern.sh`).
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
