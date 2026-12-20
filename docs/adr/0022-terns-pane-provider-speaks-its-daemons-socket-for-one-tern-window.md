# Tern's pane provider speaks its daemon's socket directly, for one Tern window

The built-in `tern` pane provider (`BuiltinTable::Tern`, `src/providers/tern/`)
speaks the Tern daemon's Unix socket (`TERN_PANE_SOCKET`) directly as a
`ClientKind::Cli` client using a small hand-written proto3 codec (no `prost`
dependency) and in-place `serde_json::Value` (`preserve_order`) edits to the
Tern window's `Structure` JSON via optimistic-concurrency `SwapLayout`, rather
than shelling out to the `tern` CLI. It requires protocol level `87` (Tern
v1.0.0) or newer, scopes its reach to one Tern window (`TERN_PANE_SOCKET` and
`TERN_WINDOW_KEY`, with `find_vars = ["TERN_PANE"]`), implements all ten
non-float capabilities (`find`, `close`, `open_beside`, `open_tab_page`,
`place_beside`, `resize`, `focus`, `focus_direction`, `report_layout`,
`events`), and omits `open_float`.

Unlike `herdr-app` (ADR 0020), whose core's doc is private to the GUI app,
Tern's own `tern` CLI mutates `Structure` over `daemon.sock` through
`SwapLayout` (`app/tern/src/daemon/script.rs`). Speaking the same protocol
directly removes the `tern` CLI's limitations — login-shell wrapping on every
launch, two-direction splits with fixed 0.5 ratios, no `resize` or
edge-stopping `focus_direction`, non-idempotent `close`, and locating the
`tern` binary — while keeping zero extra crate dependencies and preserving any
unknown proto3 and JSON fields across future Tern releases.

- **One Tern window is reach.** Each `TERN_WINDOW_KEY` (`""` for the first Tern
  window, `"2"`, … for extra Tern windows) owns an independent `Structure`,
  revision counter, and focus, and `Hello.window` binds a connection to one key.
  Scoping reach to `(TERN_PANE_SOCKET, TERN_WINDOW_KEY)` maps 1:1 to a single
  unambiguous `focus` for `report_layout`, atomic `SwapLayout` edits, and
  cross-window noise filtering in `events` (ignoring `Event::LayoutChanged`
  from other window keys whenever `Inspect.revision` is unchanged). Tern spaces
  within that Tern window are no boundary.
- **Spawn-before-layout and reverse-order close.** `open_beside` and
  `open_tab_page` preflight `ORIGIN` via `Inspect`, then `Request::Spawn`
  (direct `program` + `args`, `keep_open: false`), fence with `Inspect` to
  catch any id-less `Reply::Failed`, commit via CAS `SwapLayout` (omitting
  `reveal`, preserving focus), and `Request::Kill` on failure. `close` runs in
  reverse — CAS `SwapLayout` removing the Tern pane (including Tern's `covers`,
  Tern PiP rebind/landing, sole-leaf Tern tab cleanup, and focus-heir rules),
  then idempotent `Request::Kill`.
- **Synthetic geometric `focus_direction`.** The Tern daemon exposes no
  directional focus RPC (`tern ctl focus` requires a live GUI Tern window and
  obeys user `focus_edge` wrapping/tab-crossing). `focus_direction` computes
  all `COUNT` steps locally on the active Tern tab's split-tree rects using
  Tern's `Node::neighbor_by` geometry (stopping at Tern tab edges, unzooming
  when moving off a zoomed Tern pane) and commits one `SwapLayout` with
  `reveal: Some(landed)`.
- **No `open_float`.** Tern PiPs are bound to an owner leaf, snapped to one of
  four corners, and auto-grow `1.5×` on focus, so they cannot honor Neovim's
  `(X, Y, COLS, ROWS)` float group placement; float groups draw cleanly in
  window panes (ADR 0010). Existing Tern PiPs and Workplane sheets are reported
  in their own single-pane areas (`pip_<pane>`, `sheet_<pane>`) so they never
  corrupt tiled areas.
- **Measured-pane chrome with `RATIO` fallback.** Tern's default `pane_headers`
  is `Never` (with 10 px padding and 6 px tiles gap), and an unfocused Tern GUI
  window defers sending `Request::Resize` to the Tern daemon. `report_layout`
  solves constant per-pane chrome by least squares only from the active
  unzoomed Tern tab's measured Tern panes (`exited.is_none() && width > 0 &&
  height > 0`) whose shares differ by `>= 0.25`, bounded to `[0, 12]` cols and
  `[0, 8]` rows, falling back to `[0, 0, 0, 0]`. `resize` computes tab extent
  via a line sum across the active Tern tab's measured Tern panes (or zoomed
  Tern pane alone) plus chrome, falling back to `RATIO` clamped to `0.1..=0.9`
  whenever measured cells are absent (as in headless Tern daemons or unsized
  Tern windows).

## Considered Options

- **Shelling out to the `tern` CLI (or a hybrid socket + CLI provider).** Every
  `tern split`/`new` wraps commands in the user's login shell (`-c`), splits
  only right/down at ratio 0.5, lacks `resize` and edge-stopping
  `focus_direction`, fails exit 1 when closing a missing pane, and requires
  locating `tern` on `PATH` or inside `Tern.app`. Once the daemon socket client
  exists for reads and `events`, `SwapLayout` is one extra message.
- **Adding `prost` / `prost-build` for `daemon.proto`.** Pulls a large codegen
  and protobuf runtime dependency tree into `Cargo.toml` for ~7 request/reply
  messages whose proto3 wire layout is small and frozen (never renumbered).
- **Whole Tern daemon as reach (`TERN_PANE_SOCKET` only).** Multiple OS windows
  have separate `Structure`s and simultaneous focuses, which clashes with
  `report_layout`'s single `focus` and forces multi-window polling and
  subscription demultiplexing.
- **Mapping `open_float` to Tern PiP.** Corner-snapping and focus-triggered
  `1.5×` growth place Neovim pickers in the wrong spot and resize them on focus.
- **Floor at protocol level `62` (`SwapLayout` introduction).** Pre-1.0 builds
  between 62 and 87 carry unverified `Structure` JSON and env drift; Tern v1.0.0
  is level `87`.

## Consequences

- `neopane`'s `config::named` matches Tern when `TERM_PROGRAM == "tern"`,
  `TERN_PANE` and `TERN_PANE_SOCKET` are non-empty, and `TERN_WINDOW_KEY` is
  present (empty string allowed for window 1), proved last among multiplexers
  and terminal apps (`tmux`, `herdr`, `zellij`, `herdr-app`, `tern`, then
  `rex`). `find` and `inside.tern` do not require `TERM_PROGRAM == "tern"`,
  prove the PTY via `Request::Process` (`tty::of_pid(child.pid) ==
  tty::of_path(attach_tty)`), accept local PTYs created by remote Tern clients
  (`ssh-key`/`tailscale`), and accept PiPs/sheets while refusing parked panes.
- Protocol levels below `87` fail `find` (exit 1) and exit `69` in all other
  capabilities; levels `>= 87` are accepted without warning because proto3 and
  in-place `serde_json::Value` mutation preserve unknown fields.
- Non-focus `SwapLayout` calls must omit/clear `reveal`, because Tern's GUI
  adopts `reveal: Some(pane)` by switching space, tab, and focus to that pane;
  `focus` and `focus_direction` always publish with `reveal: Some(pane)`.
- Headless `tern daemon --socket ...` supports every capability end-to-end
  without a GUI window, enabling live integration tests (`tests/tern.rs`) on
  macOS and Linux CI runners.
