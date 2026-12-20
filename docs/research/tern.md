# Tern v1.0.0 session daemon and wire protocol

Primary-source facts for a `tern` pane provider, read directly from the cloned
`stencil-hq/tern` v1.0.0 repository (commit `2e1172e`). Paths below are
relative to that repo root; line numbers are exact at `2e1172e`.

Terms: "space" (UI/CLI: "session"), "tab", "pane" (UI/CLI: "block"), "split",
"window key", and "structure" are Tern's own words.

## 1. CLI mutation path (`app/tern/src/daemon/script.rs`)

- **Transport & role**: `Script::connect_in` connects over `daemon.sock` as
  `ClientKind::Cli` (`script.rs:514-540`, `client.rs:1279-1325`). It receives an
  id block of `ID_BLOCK = 1 << 32` ids starting at `welcome.ids`
  (`server.rs:202`, `server.rs:3401`). It calls `reload()` (`Request::Inspect`)
  immediately after welcoming.
- **No-layout / headless daemon**: `Script::apply_inspect` (`script.rs:583-605`)
  sets `held = inspect.layout.is_some()`, `revision = inspect.revision` (`0`
  when none kept), `structure = Structure::default()` (empty `spaces`, `tabs`,
  `panes`), and `published_layout = None`. `unknown_window` (`script.rs:133-163`)
  always allows the empty window key `""` even when `held == false` and no
  window is attached; non-empty keys fail with `NotFound` unless a non-CLI
  client shows that key, `held == true`, or `!panes.is_empty()`. With an empty
  structure, `new_session` pushes a `SavedSpace` and opens a tab; `new_tab`
  fails `"no such session"`, `split`/`focus` fail `"block <id> is in no tab"`.
- **Spawn ordering & rollback (`Script::commit`, `script.rs:942-1002`)**:
  - `new_session` (`script.rs:1066-1097`), `new_tab` (`script.rs:1129-1154`), and
    `split` (`script.rs:1161-1208`) all call `start()` (sending `Request::Spawn`
    with `cols: 80, rows: 24, theme: None`, `script.rs:885-938`) **before**
    calling `commit(&[block], edit)`.
  - Inside `commit`, if `!started.is_empty()`, it first calls
    `client.inspect()` as a fence ("A failed start is answered before this
    question", `script.rs:956`). It checks `client.updates()` for
    `Update::Failed { error, .. }`; on failure it calls `abandon(started, err)`.
  - **Subtlety**: `commit` refreshes `held`, `panes`, and `clients` from that
    fence `Inspect`, **not** `self.structure` or `self.revision` (it edits
    against the previously loaded `structure`/`revision`). If `swap_layout`
    returns `swapped: false`, it calls `reload()` and retries `edit` + `publish`
    in a loop until `SWAP_WITHIN = 10s` (`script.rs:86`, `script.rs:978-998`).
  - `publish()` (`script.rs:1012-1041`) skips sending if `reveal.is_none()` and
    `published_layout == Some(json)`. Otherwise it sends `Request::SwapLayout`
    (when `client.swaps_layouts()`). If `swap_layout` returns `Ok(Some(rev))`,
    it stores `revision = rev`, sets `held = rev != 0`, and clears
    `self.structure.reveal = None` before caching `published_layout`.
  - On any failure (spawn error, `edit` error, `SWAP_WITHIN` timeout, or IO
    error), `abandon(started, err)` (`script.rs:1054-1062`) sends
    `Request::Kill` for every id in `started`, then calls `reload()` to wait
    until the daemon ended them.
- **Close (`Script::close`, `script.rs:1215-1226`, `script.rs:1045-1052`)**:
  **Reverse order** from spawn — `commit(&[], |s| Ok(s.structure.close(pane, tab)))`
  publishes the structure **without** the pane first, then `end(&ended)` sends
  `Request::Kill` for each ended pane (always including `pane` even if it was
  in no tab) and calls `reload()`.
- **Move (`Script::move_block`, `script.rs:1232-1285`)**: mutates `Structure`
  via `commit(&[], ...)`: `move_beside`, `move_to_tab`, `move_to_new_tab`.
  Cross-window `Move::Window` publishes the destination structure first (which
  triggers pane handoff to the destination window key in `relay_key`), then
  removes the pane from the source structure.
- **Focus (`Script::focus`, `script.rs:1343-1352`, `script.rs:3152-3176`)**:
  `commit(&[], ...)` sets `tab.focus = pane` (unzooming if
  `tab.zoom_target()` changed; unstashing if `pane` is a PiP), updates
  `recent`, sets `space`, `active = Some(tab.id)`, and `reveal = Some(pane)`.
  Note: `focus()` does **not** skip publishing if the JSON matches
  `published_layout` because `had_reveal` is true (`script.rs:1013-1015`).

## 2. GUI reaction to `ClientKind::Cli` `SwapLayout`

- **Relay**: `Daemon::swap_layout` (`server/windows.rs:963-988`) checks
  `base.max(client.key.known) == now` (where `now = self.windows.revision_of(&window)`).
  If equal, it calls `relay_layout` → `relay_key` (`server/windows.rs:881-946`),
  which increments `revision` (or sets `0` and drops the stored layout when
  `!kept`, i.e., no pane ids, non-empty window key, no remote `shown`, and no
  empty kept sessions), sends `Reply::Layout { json, revision }` to every ready
  **window** (`c.conn.kind.is_window() && !c.key.every && c.key.window == window && id != by`),
  re-keys any panes taken from another window key (`relist`), stores `json`,
  and emits `Event::LayoutChanged { by }`.
- **Adopting `Update::Layout` (`session/attach.rs:2889-2936`)**:
  - Decodes `Structure`; skips if `spaces` is empty.
  - Saves `let reveal = structure.reveal;` before adopting.
  - If the window has unkept local edits (`unkept(host)`), rebases them via
    `layout_sync::rebase(&kept, &mine, structure)` (`session/layout_sync.rs:108-190`).
  - Calls `self.adopt(host, structure, Adopt::Update)` (`attach.rs:2207-2410`):
    - **Preserves window view**: For `Adopt::Update`, `space` and `active` stay
      at `(self.space, shown)` — **not** taken from `s.space`/`s.active`
      (`attach.rs:2368-2372`). `nav.recent` is also not overwritten
      (`attach.rs:2361`). Only if the shown session vanished does it fall back.
    - **Overwrites `tab.focus` and `tab.root`**: Each `Tab` is rebuilt with
      `root: t.root`, `focus: tag(t.focus)`, `zoomed: t.zoomed`, `pips`,
      `sheets` (`attach.rs:2320-2342`).
  - Then, `if let Some(pane) = reveal { self.focus(tag(pane)); }`
    (`attach.rs:2912-2914`). That switches `space`, `active`, and `tab.focus`
    to `pane`!
  - **Clearing `reveal`**: `Session::structure()` always emits `reveal: None`
    (`attach.rs:2098`), omitted from JSON (`skip_serializing_if = "Option::is_none"`,
    `attach.rs:615`). After adopting, the GUI records `own = self.structure(host)`
    as its `published` / `sync.confirmed` baseline (`attach.rs:2920-2928`,
    `session/hosts.rs:596-600`) so it does **not** bounce the sender's
    `space`/`active`/`reveal` back.
  - **Must non-focus `SwapLayout`s omit/clear `reveal`?** **Yes.** Any
    `SwapLayout` carrying `reveal: Some(p)` forces every attached window of
    that key to call `self.focus(p)` on adoption. `Script::apply_inspect` clears
    `structure.reveal = None` on load and after publishing (`script.rs:597`,
    `script.rs:1035`).
- **Editing `Split.ratio` via `SwapLayout`**:
  - On adoption, `Tab.root` is replaced with the new tree (`attach.rs:2335`),
    `self.touch()` runs (`attach.rs:2408`), and the stage re-lays out from
    `tab.root.layout(FULL)` (`view/stage.rs:2086`).
  - **Critical caveat on PTY resize**: `PaneLink::resize`
    (`daemon/client/shared.rs:1611-1625`) caches the new size locally but only
    sends `Request::Resize` to the daemon **if `self.shared.focused()` is
    true** (otherwise it waits for `claim_sizes` on focus/reconnect,
    `shared.rs:1541-1551`). Even when sent, the daemon only applies it if
    `holder == from` (`server.rs:2575`). Also, `grid::fit` holds telling the
    program when `screen.redraws_prompt()` for `PROMPT_HOLD_MS = 100.0` ms
    (`lib/termview/src/lib.rs:301`, `lib/termview/src/fit.rs:225-226`).
- **Adopting a `Spawn`ed pane inserted via `SwapLayout`**:
  - When `Daemon::spawn` succeeds, `started()` → `announce_with()`
    (`server.rs:3629-3694`) sends `Reply::Snapshot` (and `Reply::Synced` for
    `PULL_LEVEL` windows) to all ready windows of that key immediately.
  - When `SwapLayout` arrives, `adopt` → `restore_pane`
    (`attach.rs:3908-4010`) sees `pane.term.is_none() && pane.body.is_program()`
    and calls `daemon.take_terminal_meta(saved.id, config)`
    (`client.rs:1607`). If the snapshot is ready (or once restored off-thread
    with `RESTORE_JOBS = 2`, `client.rs:119`), `install_taken_terminal` attaches
    it. If a pane id is missing from the window's `panes`, `drop_missing_leaves`
    (`attach.rs:2412-2437`) drops it from the tree.
- **Publish promptness (no debounce)**:
  - `Tern::present(Change::Full)` (`view/mod.rs:1165-1168`) calls
    `self.session.publish()` directly on every full render — no debounce or
    throttle timer exists. `HostIds::publish` (`session/hosts.rs:585-593`)
    simply compares `json == self.published` and immediately sends
    `Request::SwapLayout` if changed.
  - Therefore focus changes, tab switches, space switches, zoom toggles, and
    split drags publish as soon as the frame runs `app.render()` (note: window
    resize also calls `publish()` from `view/window.rs:2173`).
  - **Caveat**: A window's `SwapLayout` carries `reveal: None` and emits
    `Event::LayoutChanged { by }` with no payload; subscribers must re-send
    `Request::Inspect` to read the new `Structure`.

## 3. Environment variables & identity on `Spawn`

- **Same env path for CLI and GUI**: Both call `Daemon::spawn` →
  `spawn_term` (`server.rs:3547-3579`, `server.rs:4077-4198`).
  - `TERM_PROGRAM=tern` and `TERM_PROGRAM_VERSION=<crate::VERSION>` are set by
    `profile::daemon_config` → `profile::config` (`app/tern/src/profile.rs:440-472`)
    and injected into the PTY by `lib/term/src/pty.rs:2139-2140`.
  - `spawn_term` always sets (`server.rs:4105-4115`):
    - `TERN_IDENTITY`: `identity.to_env()` (JSON `Identity`)
    - `TERN_PANE`: `spawn.pane.to_string()`
    - `TERN_PANE_SOCKET`: `self.socket`
    - `TERN_WINDOW_KEY`: `window` (the client's window key)
    - `TERN_WINDOW_SOCKET`: `""` (explicitly cleared so `tern open` goes to
      this daemon, not a single-window socket from the daemon's parent env)
- **Empty / missing `Spawn.cwd`** (`server.rs:4096-4103`):
  - `spawn.cwd == "~"` resolves to `settings.start_folder_dir()`.
  - Otherwise `expand_home(&spawn.cwd)` is used if `dir.is_dir()`; if empty
    (`Path::new("").is_dir()` is false) or nonexistent, it falls back to
    `crate::session::home_dir()`.
- **Identity (`app/tern/src/daemon/identity.rs`)**:
  - `Identity { hops: Vec<Hop> }` (1 to `MAX_HOPS = 8`, origin first, acting
    hop last).
  - `Hop { principal, method, from, host, user }`.
  - `Method` serializes kebab-case (`identity.rs:49-57`): `"local"`,
    `"ssh-key"`, `"tailscale"`. Proto enum: `METHOD_LOCAL = 1`,
    `METHOD_SSH_KEY = 2`, `METHOD_TAILSCALE = 3` (`daemon.proto:112-120`).
  - A local client sends `identity: None`; the daemon sets `self.local`
    (`Identity::local()`: single `Method::Local` hop, `from: ""`,
    `identity.rs:119-123`). `Daemon::hello` (`server.rs:3310-3314`) forces
    `ClientKind::Remote` iff `identity.is_some()` and refuses a local client
    claiming `ClientKind::Remote`.
  - **Remote panes in local `Inspect.panes`**: **Yes.** `Daemon::inspect`
    (`server.rs:3099-3105`) filters only on `key.sees(&p.window) && p.shadow.is_none()`,
    not on identity. A remote client attached to the same daemon and window key
    spawns panes whose `PaneInfo.identity` carries the remote hop (`ssh-key` or
    `tailscale`).
  - **Exact local check**: `pane.identity.hops.iter().all(|h| h.method == Method::Local)`
    (or equivalently check `acting().method == Method::Local` — note a chained
    remote-to-remote hop has the remote method on the last hop; checking the
    last hop tells how the client reached *this* daemon, checking all hops
    ensures origin was local too).
- **`TERN_WINDOW_KEY`**:
  - Empty string `""` for the first window (`server/windows.rs:285`,
    `script.rs:99-105`).
  - Extra windows opened with `Hello.fresh = true` get the lowest free integer
    string starting at `"2"` (`"2"`, `"3"`, ..., `server/windows.rs:564-570`).
  - Quick terminal uses reserved key `"quick"` (`daemon/mod.rs:812`).
- **`TERN_WINDOW_SOCKET` / `TERN_WINDOW_PANE`** (`daemon/open.rs:74-78`):
  - Used only in non-daemon single-window mode (headless `tern serve`, or a
    window running programs itself without a daemon). In daemon-managed panes,
    `TERN_WINDOW_SOCKET` is explicitly set to `""` (`server.rs:4112`) and
    `TERN_WINDOW_PANE` is not set.

## 4. Protocol version compatibility & wire format

- **Current level**: `wire::VERSION = 87` in released Tern `v1.0.0` (`02e75c1`; bumped to `88` in post-release `main` commit `2e1172e`, `daemon/wire/levels.rs:206`).
- **No gating on `Hello.version` for CLI ops**: `Daemon::hello`
  (`server.rs:3353-3358`) only logs `"client protocol level differs"` when
  `version != wire::VERSION`. Neither `SwapLayout`, `Subscribe`, `Inspect`,
  `Process`, `Spawn`, nor `Kill` checks `client.conn.version`. Compatibility
  follows proto3 rules (`daemon.proto:5-22`): unknown fields/oneofs are skipped.
- **Framing** (`daemon/wire/frame.rs:5-93`): 4-byte little-endian `u32` byte
  length prefix followed by raw proto3 payload (`MAX_FRAME = 256 << 20`,
  `levels.rs:634`).
- **Proto3 subset (`app/tern/proto/daemon.proto`, `package tern.daemon`)**:

  `ClientKind` (`daemon.proto:30-45`):
  - `CLIENT_KIND_UNSPECIFIED = 0`
  - `CLIENT_KIND_WINDOW = 1`
  - `CLIENT_KIND_CLI = 2`
  - `CLIENT_KIND_REMOTE = 3`
  - `CLIENT_KIND_TRAY = 4`

  `Method` (`daemon.proto:112-120`): `UNSPECIFIED = 0`, `LOCAL = 1`,
  `SSH_KEY = 2`, `TAILSCALE = 3`.
  `Hop` (`daemon.proto:124-135`): `1: string principal`, `2: Method method`,
  `3: string from`, `4: string host`, `5: string user`.
  `Identity` (`daemon.proto:139-141`): `1: repeated Hop hops`.

  `Request` (`daemon.proto:239-1062`) — relevant `oneof kind` tags:
  - `1: Hello { 1: uint32 version, 2: Identity identity, 3: ClientKind kind, 4: string window, 5: bool fresh, 6: bool every }`
  - `2: Spawn { 1: uint64 pane, 2: string cwd, 3: string program, 4: repeated string args, 5: uint32 cols, 6: uint32 rows, 7: Theme theme, 8: bool keep_open, 9: optional string prompt, 10: PluginLaunch plugin, 11: TabLimits limits, 12: optional uint64 reopens }`
  - `5: Kill { 1: uint64 pane }`
  - `15: Inspect { 1: uint64 id }`
  - `16: Process { 1: uint64 id, 2: uint64 pane }`
  - `21: Subscribe { 1: uint32 events }`
  - `74: SwapLayout { 1: uint64 id, 2: uint64 base, 3: string json }`

  `Reply` (`daemon.proto:1312-2110`) — relevant `oneof kind` tags:
  - `1: Welcome { 1: uint64 ids, 2: optional string layout, 3: uint32 panes, 4: Identity identity, 5: uint64 conn, 6: optional string build, 7: uint32 version, 8: optional string plugins, 9: optional string window, 10: optional uint32 cpus, 11: optional uint32 memory_mib }`
  - `7: Failed { 1: uint64 pane, 2: string error, 3: bool terminal, 4: uint64 restart_id }` (no request `id`!)
  - `11: Inspect { 1: uint64 id, 2: optional string layout, 3: repeated PaneInfo panes, 4: repeated ClientInfo clients, 5: uint64 revision }`
  - `12: Process { 1: uint64 id, 2: uint64 pane, 3: Proc child, 4: optional uint32 group, 5: Proc foreground }`
  - `15: Error { 1: uint64 id, 2: string error }`
  - `16: Event event`
  - `61: LayoutSwapped { 1: uint64 id, 2: bool swapped, 3: uint64 revision }`
  - (`6: Layout { 1: string json, 2: uint64 revision }` — **never** sent to `Cli`.)

  `ClientInfo` (`daemon.proto:1138-1149`):
  - `1: uint64 conn`, `2: Identity identity`, `3: ClientKind kind`,
    `4: uint64 since`, `5: optional string window`.

  `PaneInfo` (`daemon.proto:1152-1193`):
  - `1: uint64 pane`, `2: string program`, `3: repeated string args`,
    `4: string cwd`, `5: uint32 cols`, `6: uint32 rows`, `7: uint32 width`,
    `8: uint32 height`, `9: optional sint32 exited`, `10: Identity identity`,
    `11: bool keep_open`, `12: string title`, `13: bool followed`,
    `14: optional string omp_session_file`, `15: uint64 quiet_ms`,
    `16: bool working`, `17: bool hibernated`, `18: bool keep_awake`,
    `19: bool can_sleep`.

  `Proc` (`daemon.proto:1196-1205`):
  - `1: uint32 pid`, `2: string name`, `3: repeated string argv`,
    `4: optional string cwd`.

  `Event` (`daemon.proto:1208-1309`) — `oneof kind` tags:
  - `1: ClientConnected { 1: ClientInfo client }`
  - `2: ClientLeft { 1: ClientInfo client }`
  - `3: PaneSpawned { 1: uint64 pane, 2: uint64 by }`
  - `4: PaneResized { 1: uint64 pane, 2: uint32 cols, 3: uint32 rows }`
  - `5: PaneClosed { 1: uint64 pane, 2: uint64 by }`
  - `6: PaneExited { 1: uint64 pane, 2: sint32 status }`
  - `7: LayoutChanged { 1: uint64 by }`
  - `8: TitleChanged { 1: uint64 pane, 2: string title }`
  - `9: CwdChanged { 1: uint64 pane, 2: string cwd, 3: bool followed }`
  - `10: Bell { 1: uint64 pane }`
  - `11: PaneHibernated { 1: uint64 pane }`
  - `12: PaneWoke { 1: uint64 pane }`

  `Subscribe.events` bitmask (`daemon/wire/types.rs:283-336`):
  - `1 << 0` (`0x001`): `CLIENT_CONNECTED`
  - `1 << 1` (`0x02`): `CLIENT_LEFT`
  - `1 << 2` (`0x04`): `PANE_SPAWNED`
  - `1 << 3` (`0x08`): `PANE_RESIZED`
  - `1 << 4` (`0x10`): `PANE_CLOSED`
  - `1 << 5` (`0x20`): `PANE_EXITED`
  - `1 << 6` (`0x40`): `LAYOUT_CHANGED`
  - `1 << 7` (`0x80`): `TITLE_CHANGED`
  - `1 << 8` (`0x100`): `CWD_CHANGED`
  - `1 << 9` (`0x200`): `BELL`
  - `1 << 10` (`0x400`): `PANE_HIBERNATED`
  - `1 << 11` (`0x800`): `PANE_WOKE`
  - `ALL = (1 << 12) - 1 = 0xfff`

- **Correlation & unsolicited replies**:
  - `Inspect`, `SwapLayout`, and `Process` echo the client-chosen `uint64 id`
    on their matching reply or `Reply::Error { id, error }`.
  - Requests execute sequentially on the daemon's single loop; `Spawn` has no
    success reply and no request `id` on `Reply::Failed { pane, error, .. }`,
    so send `Inspect` as a fence right after `Spawn` (any `Failed` arrives
    before that `Inspect` reply, `script.rs:956`).
  - Unsolicited replies on a `ClientKind::Cli` connection: `Reply::Event` (only
    for subscribed bits, `server.rs:3196-3206`), `Reply::Failed` (for failed
    `Spawn`), and plugin reload broadcasts (`Reply::Plugins` with `id: 0`).
    `Reply::Layout` (`server/windows.rs:914-922`) and `broadcast_frame`
    (`server.rs:1309-1310`) check `client.conn.kind.is_window()` and are
    **never** sent to `Cli`.

## 5. `Structure` JSON schema, chrome/insets, special states & `neighbor_by`

- **`Node` & `Axis`** (`layout.rs:32-40`, `layout.rs:212-238`):
  - Serde externally tagged (default enum representation).
  - Leaf: `{"Leaf": 42}`
  - Split: `{"Split": {"id": 10, "axis": "Row", "ratio": 0.5, "a": <Node>, "b": <Node>}}`
  - `Axis` JSON strings are **`"Row"`** (side by side / vertical divider) and
    **`"Column"`** (stacked / horizontal divider) — confirmed by
    `session/layout_sync.rs:378-383`.
  - `MIN_RATIO = 0.1` (`layout.rs:124`); `MAX_DEPTH = 32` (`layout.rs:24`,
    auto-rebalanced when exceeded because JSON nesting limit is 128).
- **Minimal required fields**:
  - `Structure` (`session/attach.rs:593-633`, `#[serde(default)]`): all fields
    optional on decode, but a usable structure needs `spaces`, `space`, `tabs`,
    `active`, `panes`.
  - `SavedSpace` (`attach.rs:637-662`): `id`, `name`. (Optional defaulted:
    `key`, `locked`, `protected`, `folded`, `note`, `park`.)
  - `SavedTab` (`attach.rs:666-696`): `id`, `space`, `name` (`null` or string),
    `root`, `focus`, `zoomed`. (Optional defaulted: `color`, `limits`, `pips`,
    `sheets`, `files`.)
  - `SavedPane` (`attach.rs:700-807`): `id`, `cwd`, `command` (`null` or string).
    All other ~22 fields have `#[serde(default)]` and omit when absent/false/0.
  - `Pip` (`layout/pip.rs:138-167`): `pane`, `owner`, `corner` (`"TopLeft"` |
    `"TopRight"` | `"BottomLeft"` | `"BottomRight"`), `size` (`{"w":…,"h":…}`),
    `raised`. Optional: `focus_size`, `stashed` (`"Left"` | `"Right"`), `home`,
    `natural`.
- **Pixel rects, cols/rows, chrome & insets**:
  - **Defaults**:
    - `pane_headers`: **`PaneHeaders::Never`** (`settings/layout.rs:116-123`,
      `settings.rs:724`). When enabled (`Split` or `Always`), `.tn-head` is
      `30px` tall scaled by `zoom: var(--tn-zoom, 1)` (`styles/stage.css:109-118`).
    - `padding_x`, `padding_y`: **`10` px each side** (`settings.rs:101`,
      `settings.rs:635-638`, `settings.rs:1364-1366`).
    - `layout`: `Layout::Tiles` (`settings/layout.rs:36-38`); `density`:
      `Density::Compact` (`settings/theme.rs:226-231`).
    - Gaps (`settings.rs:1369-1383`): `Tiles` + `Compact` ⇒ `pane_gap = 6px`,
      `edge_gap = 1px`. `Islands` ⇒ `pane_gap = 8px`, `edge_gap = 8px`.
    - Divider line: `1px` visual line inside a `7px` hit grip
      (`styles/stage.css:1480-1515`), overlaid — does **not** take space from
      pane percentages.
    - Card inset (`styles/layouts.css:55-59`, `styles/style.css:140-159`):
      `--tn-gap = pane_gap * zoom`, `--tn-card-in = --tn-gap / 2`,
      `--tn-inset = max(1px, edge_gap * zoom)`. `.tn-stage` extends outward by
      `--tn-card-in` on all four sides and each `.tn-pane` has
      `padding: var(--tn-card-in)`, so every pane loses `pane_gap * zoom` total
      along each axis (half on each side, giving `pane_gap` between siblings and
      `edge_gap` at the outer edge).
  - **Grid sizing** (`lib/termview/src/fit.rs:254-267`):
    - `cols = floor((w - 2 * padding_x) / cell_w)` (clamped `>= 2`)
    - `rows = floor((h - 2 * padding_y) / cell_h)` (clamped `>= 1`)
  - **`PaneInfo.width`/`height` vs `cols`/`rows` vs `Structure.window`**:
    - `PaneInfo.width` / `height` are **`text_area_px()`** =
      `(cols * cell_px.width, rows * cell_px.height)` in **device pixels**
      (`lib/term/src/screen/modes.rs:121-126`, `lib/term/src/pty.rs:1635`,
      `lib/termview/src/fit.rs:193-198`), with `cell_px = round(m * ui.scale)`.
      They do **not** include padding, card gaps, or headers, and they are `0`
      if the pane was never sized by a focused window.
    - `Structure.window` is the window's content size `(w, h)` in **logical
      points** (`attach.rs:617-619`), which includes the tab bar (`40px * zoom`
      in `Tiles`, `styles/layouts.css:75-77`), optional widget bar
      (`26px * zoom`, `styles/style.css:156`), and sidebar/Files pane if open.
    - **Computing chrome/inset**: Because cell size, scale, font zoom,
      `pane_headers`, `padding_x/y`, and `pane_gap` are not in `Structure` or
      `Inspect`, exact chrome in cells cannot be derived from `Structure.window`
      alone — you can recover `cell_px` directly from `width / cols` and
      `height / rows` on any sized pane, and for sibling splits, the fixed
      per-pane pixel overhead is `(2 * padding_x + pane_gap)` (plus
      `30px` header height vertically if headed), which is **constant per pane**
      in the split tree ratios (so solving from `Structure` ratios + `PaneInfo`
      cols/rows handles non-default settings too, and note the `Tiles` card-gap
      makes outer fractions share `(pane_outer + pane_gap)` uniformly!).
- **Special states**:
  - **Zoom**: `tab.zoomed: bool` + `tab.focus: u64`. When zoomed, the GUI lays
    out `tab.focused_leaf()` (i.e. `tab.focus`, or its owner if `tab.focus` is
    a PiP) over `FULL` (`view/stage.rs:2082-2087`). `split` and `dock` and
    `float` set `tab.zoomed = false` (`script.rs:2513`, `script.rs:3003`,
    `script.rs:3061`); `focus` clears `tab.zoomed` only if `tab.zoom_target()`
    changes (`script.rs:3162-3165`); `close` clears `tab.zoomed` only if the
    closed pane was `tab.focus` (`script.rs:2553-2556`).
  - **PiPs**: `tab.pips: Vec<Pip>`, each bound to `pip.owner` (a leaf in
    `tab.root`). `pip.stashed: Option<Side>` (`Left`/`Right`) slides it off the
    edge. PiPs cannot be split (`script.rs:1166-1168`), nor moved onto directly
    (`script.rs:2812-2814`). Closing an owner rebinds its PiPs to `root.heir(gone)`;
    closing the last leaf lands the front unstashed PiP (highest `raised`) as
    the new root (`layout/pip.rs:212-231`).
  - **Covers**: `structure.covers: Vec<(block, under)>` (`attach.rs:607-610`).
    Closing `block` unparks `under` from `space.park` and replaces `block` with
    `under` in `tab.root`, rebinding PiPs (`script.rs:2568-2587`).
  - **Parked panes**: `space.park: Park { quiet: Vec<u64>, calling: Vec<u64>, labels: Vec<(u64, TabLabel)> }`
    (`session/park.rs:30-46`). Parked panes live in no tab and stay running.
  - **Sheets (Workplane)**: `tab.sheets: Vec<Sheet>` (`layout/sheet.rs:56-70`)
    holds terminal panes laid onto a Workplane tab's single root leaf. A
    Workplane leaf itself is `indivisible` (cannot be split/moved/floated,
    `script.rs:2376-2381`).
- **`Node::neighbor_by` algorithm (`layout.rs:869-898`)**:
  1. Compute `(panes, _) = self.layout(FULL)` in reading order (depth-first
     `a` then `b`).
  2. Filter candidates where `id != from`, touching `from`'s edge in `dir`
     (`|edge_a - edge_b| < EPS`, `EPS = 1e-4`), and perpendicular overlap
     `> EPS`.
  3. Iterate `panes.iter().rev()` with `max_by` (so equal keys pick the
     **first** pane in reading order):
     1. highest `recency(id)` (0 if never focused)
     2. largest perpendicular `overlap`
     3. smallest Euclidean `center.distance(from_center)`
  4. In `Session::focus_dir` (`session.rs:2817-2828`): if `tab.focus` is a PiP,
     it queries `t.root.neighbor_by(p.owner, dir, recency).or(Some(p.owner))`;
     otherwise `t.root.neighbor_by(t.focus, dir, recency)`. It does **not**
     short-circuit on `tab.zoomed` — moving to another leaf calls `focus(id)`,
     which unzooms automatically.

## 6. Headless daemon & CI installation

- **Headless lifecycle (`daemon/mod.rs:970-1025`, `daemon/server.rs:185-190`, `daemon/server/restart.rs:99-109`)**:
  - `tern daemon --socket <PATH>` binds `<PATH>` (creates lock file beside
    it), sets cwd to home dir, and serves until idle or stopped.
  - **No stdout readiness message**: callers must poll connecting to `<PATH>`
    (as `Client::connect_launched` does with `STARTUP = 2s`, `client.rs:123`,
    `client.rs:924-927`).
  - **Idle timers**: `FIRST_CLIENT = 60s` while no non-tray client has ever
    connected; once any non-tray client (`Window`, `Cli`, or `Remote`) joins,
    `self.life.joined = true` (`server.rs:3318`) and idle exit drops to
    `IDLE_EXIT = 10s` after no non-tray client is attached and no pane program
    is running (`restart.rs:107`).
  - **Stop signals**: `SIGTERM`, `SIGHUP`, `SIGINT` (`server.rs:4703`) write
    state and exit with `128 + signal` (`daemon/mod.rs:1020`).
  - **`TERN_DAEMON_SOCKET`**: overrides the default socket path
    (`daemon/mod.rs:803`, `daemon/mod.rs:858-873`).
  - **`TERN_CONFIG_DIR`**: relocates both settings and state dir
    (`daemon/state.rs:1132-1142`); note when `TERN_DAEMON_SOCKET` is set, the
    state file sits beside the socket as `<socket>.state` (`state.rs:1120-1122`).
- **CI installation (`install.sh`)**:
  - Invoked with `--version 1.0.0` (accepts `1.0.0`, `v1.0.0`, or `tern-v1.0.0`,
    `install.sh:81-87`).
  - Fetches `${TERN_BUILD_URL:-https://build.stencil.so}/api/products/tern/versions/${REQUESTED}/${TARGET}`
    (`install.sh:34`, `install.sh:343-345`), where `TARGET` is `macos-arm64` /
    `macos-x86_64` (`.zip` with `Tern.app`) or `linux-arm64` / `linux-x86_64` /
    `linux-musl-*` (`.tar.gz` with `tern/tern`; glibc >= 2.28 required,
    `install.sh:258-296`).
  - Verifies `${BUILD_URL}/web/tern/${VERSION}/tern-build-manifest.txt` and
    `.sig` with `openssl` against the pinned SPKI PEM key (`install.sh:92-104`,
    `install.sh:178-242`), then checks archive size and SHA-256 before
    unpacking (`install.sh:374-383`) and running `tern --version`
    (`install.sh:388-399`).
  - Honors `TERN_INSTALL_DIR` (macOS: parent dir for `Tern.app`; Linux: dir
    holding `tern`) and `TERN_BIN_DIR` (Linux: symlink dir, default
    `~/.local/bin`, `install.sh:327-333`).
  - **macOS symlink note**: `install.sh` does **not** create a `tern` symlink on
    macOS (Tern links it at first GUI launch, `install.sh:471`). A headless CI
    installer must keep `Tern.app` intact (for macOS code signature) and symlink
    `<bin>/tern -> <dir>/Tern.app/Contents/MacOS/tern`.
  - **Linux runtime deps (`tools/build/package-tern.sh:21-56`)**: `linux-x86_64`
    is built on AlmaLinux 8 (glibc `>= 2.28`); Wayland, `xkbcommon`, Vulkan, and
    WPE WebKit / WebKitGTK are all `dlopen`ed on demand for GUI/browser blocks,
    not required to run `tern daemon --socket ...` headlessly on `ubuntu-latest`.

## 7. Extra `Structure` mutation rules (`script.rs`, `layout/pip.rs`)

- **Minimal `SavedPane` (`script.rs:942-955`)**: `{ "id": <u64>, "cwd": <str>, "command": null }`. All other fields default via `#[serde(default)]`, and a pane with none of `browser`/`file`/`procs`/`git`/etc. set is recognized by `restore_pane` as `body.is_program()`.
- **Indivisible leaves (`script.rs:2366-2371`)**: a pane is indivisible (refused by `split` and `move`) when its `SavedPane` has non-null `workplane` or `plugin.fullscreen == true`.
- **`Node::heir` & focus on `close` (`layout/pip.rs:367-390`, `script.rs:2545-2565`)**:
  - `Node::heir(pane)` finds `sibling_side(pane)` (the direction from `pane` toward its parent-split sibling: `Right`/`Left` in `Row`, `Down`/`Up` in `Column`), then calls `neighbor(pane, dir).or_else(|| cycle(pane, -1).filter(|&p| p != pane))`. Used by `hand_over_pips` to rebind PiPs.
  - When closing a non-last leaf, `script.rs:2553-2558` moves `tab.focus` to `tab.root.cycle(pane, -1)` (previous leaf in reading order) and clears `tab.zoomed = false` if `tab.focus == pane`.
- **`structure.recent` (`script.rs:2481-2485`, `2657-2664`)**: JSON array of `[space_id, tab_id]` pairs, deduplicated by `space_id` and kept sorted. Removing a tab retains `t != tab.id` and updates `active` to the next (else previous) tab of the same `space`.
- **Uncover (`script.rs:2572-2590`)**: `structure.covers` is an array of `[block_id, under_id]` pairs. Closing `block_id` removes it from `covers`, removes `under_id` from `space.park` (`quiet`/`calling`/`labels`), replaces `block_id` with `under_id` in `tab.root`, rebinds `tab.pips`, and transfers `tab.focus` if `block_id` had it.
