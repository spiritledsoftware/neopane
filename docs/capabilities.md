# Pane provider capabilities

What a command pane provider's capability is given, what it prints, and what
its exit status means. Decided in #86 and #93, recorded in ADR 0006;
choosing a pane provider is ADR 0007. `<name>` and `<NAME>` stand for the
tool's name, lower and upper case. The code is `src/providers/command/`; a
test checks every capability and variable it runs with appears here.

This is protocol 1: a command gets it as `<NAME>_PROTOCOL`, the highest
number both its table's `protocols` and the daemon list. New variables,
optional capabilities and JSON fields leave the number as it is; changing
the meaning of an existing one bumps it. A command ignores variables it
doesn't know.

## Running a command

A capability is an argv, run once, without a shell; all but `events`,
which runs for as long as the pane provider is chosen (see [Events](#events)).

- **Working directory:** the choosing attach's, or `/` if it has gone.
- **stdin** is `/dev/null`. **stdout** is a pipe the daemon reads for the
  opens (`open`, `open_beside`, `open_float`, `open_tab_page`), `find`,
  `report_layout` and `events`, and `/dev/null` for every other
  capability, whose output is ignored.
  **stderr** is always a pipe the daemon reads. No other descriptor is
  inherited.
- **Process group:** its own. Whatever it starts is in that group, unless it
  makes a group of its own.
- **Environment:** the choosing attach's, less `<NAME>` and every variable
  in the table below, whether this capability gets it or not, and every
  `<NAME>_ENV_*`. The rest stays, `<NAME>_CONFIG`, `<NAME>_PROVIDER` and
  `<NAME>_TMPDIR` among them. Then the capability's own variables are set,
  and always `<NAME>_CAPABILITY`, `<NAME>_PROTOCOL` and `<NAME>_EXE`.
- **Timeout:** each capability has a default, which the table's `timeouts`
  changes, up to 60 s. At its timeout the command's group gets SIGTERM, and
  SIGKILL 1 s later; the act has failed, whatever it does after.
- **Its end** is watched with the kernel's process-exit notification
  (kqueue's `EVFILT_PROC` on macOS and the BSDs, a pidfd on Linux), not
  SIGCHLD: the daemon ignores the signals it watches, and an ignored
  SIGCHLD reaps children by itself, losing their exit statuses.
- The daemon never waits on a command: a slow one holds up nothing but the
  acts queued behind it. Layout acts (every capability but `focus` and
  `focus_direction`) run one at a time, in order. `focus` and
  `focus_direction` run one at a time, the newest waiting in place of any
  older one.

| Capability | Timeout |
|---|---|
| `open`, `open_beside`, `open_float`, `open_tab_page` | 5 s |
| `find` | 3 s, its own retries included |
| `close`, `place_beside`, `resize`, `focus`, `focus_direction` | 2 s |
| `report_layout` | 1 s |

`events` has no timeout: it runs for as long as the pane provider is
chosen (see [Events](#events)).

## Exit statuses

| Status | Meaning |
|---|---|
| 0 | done |
| 69 (`EX_UNAVAILABLE`) | unsupported: the daemon asks this capability no more, and does without it |
| anything else, or killed by a signal | failed: the daemon does without it this time; the first failure of each capability shows in Neovim with its first stderr line |

A command that can't start, such as a program not found, is unsupported.
`find`'s statuses mean more: see [`find`](#find).

The first 64 KiB of stderr of each run goes to the daemon's log, line by
line.

## Output

The opens and `find` print a terminal's id as the first line of stdout. It
is trimmed of ASCII whitespace, and is at most 4 KiB, with no NUL, in UTF-8:
anything else fails the act. An empty first line, or no output, is no id:
the terminal opened, but the daemon can't close, place or focus it. The
rest of stdout is ignored, as is all of every other capability's but
`report_layout`'s and `events`'.

### `find`

`find` tells the daemon whether a terminal that attached is one of the
pane provider's, and its id. It runs for a terminal that attached of its
own accord (a self-attach), and for one the pane provider opened when it
has no id for it: one whose open printed none, or, in a pair, every one
(see [Pairs](#pairs)). It runs in the choosing attach's environment, so
`$TMUX_PANE` there is the choosing attach's: the attaching terminal's own
variables reach it only as `<NAME>_ENV_<VAR>`, one for each of the table's
`find_vars` the terminal has, its value as raw bytes. It also gets the
attach's `PANE`, `PID`, `TTY` and `TITLE`.

Before the first `find` for an attach, the daemon writes the **pane
title**, `<name>-` and the token of the pane id (`TITLE`), into the
terminal's title, as ordinary output: it saves the terminal's own title
first (`CSI 22;2 t`), then writes the title with `OSC 2`. When the pane
hangs up or detaches, the title is cleared (`OSC 2` with nothing), then the
saved one put back (`CSI 23;2 t`); a terminal that keeps no title stack,
such as Ghostty or WezTerm, is left with no title. `find` matches a window
whose title contains `TITLE`, retrying for a while, since a window manager
may not list a new window at once. An open gets the same title as `TITLE`,
so a terminal provider can make it the window's first title rather than
rely on the terminal honouring the escape code. Rex's built-in `find` needs
no title, so a Rex pane never gets one; nor does a terminal with no pane
provider.

What each answer means depends on whose terminal it is:

| Answer | (a) the choosing attach | (b) a later self-attach | (c) a terminal the pane provider opened |
|---|---|---|---|
| exit 0, a line | accepted; that id | in reach; that id | that id |
| exit 0, nothing | accepted; no id | in reach; no id | no id |
| exit 69, or can't start | accepted; no id; `find` isn't run again until the next choice | `find` isn't run until the next choice: reach rests on context variables alone; no id | no id |
| anything else, a signal, a timeout | refused: no pane provider, with a warning | out of reach | no id, still in reach |

"No id" means every act that needs one does without: new windows split
off the terminal's pane open unplaced, it is never focused, and its pane is
a layout area of its own.

### Reach

A terminal is in the pane provider's reach if the pane provider opened it,
it is the choosing attach's, or it passes the pane provider's checks. A
window opened from a pane out of reach is drawn in that pane, not in a
terminal of its own.

- **Context variables** (`context_vars`) come first: each must have the
  value it had in the choosing attach, compared as bytes, unset matching
  unset. A terminal that differs is out of reach, and `find` doesn't run.
- Then **`find`**, as its table above says.
- With neither, every terminal is in reach.

### Pairs

A pair, `{ terminal = T, layout = L }`, runs only `T`'s `open` and `close`,
and `L`'s `find`, `place_beside`, `resize`, `focus`, `focus_direction`,
`report_layout` and `events`, with `L`'s `context_vars` and `find_vars`.
The one-step capabilities (`open_beside`, `open_float`, `open_tab_page`)
come only from a table returned whole, so a pair opens, then places, and has
no tab page areas.

The id `T`'s `open` prints serves only `close`; with none, `close` doesn't
run. `L`'s `find` runs for every attach, even when `open` printed an id,
and the id it prints serves everything else.

### `report_layout`

`report_layout` prints the live layout as one JSON object, at most 1 MiB:
anything longer, or malformed, fails the act, and the daemon keeps the
last layout it read.

```json
{
  "areas": [
    {
      "id": "@1",
      "terminals": [
        {"terminal": "%1", "rect": [0, 0, 0.5, 1]},
        {"terminal": "%2", "rect": [0.5, 0, 0.5, 1]},
        {"terminal": "%3", "rect": [0.25, 0.25, 0.5, 0.5], "floating": true, "inset": [1, 1, 1, 1]}
      ]
    }
  ],
  "focus": "%2"
}
```

- `areas`: every layout area, such as a window or a tab of the
  multiplexer, with an `id` of the pane provider's own (a string) and its
  `terminals`. Neovim's screen is the size of the current pane's layout
  area, and each area has its own tabline panes.
- `terminal`: the id an open printed. Foreign panes, terminals that aren't
  Neovim panes, belong too: they take room in their area. A terminal
  hidden while another is zoomed or full screen goes in an area of its own
  id, not the zoomed one's.
- `rect`: `[x, y, w, h]`, as fractions of the area, from its top left:
  what the terminal takes of its area, including any cells named in
  `inset`. Rects need not tile: cells between terminals, such as tmux's
  separators, may belong to none.
- `floating` (default `false`): it floats over the area's tiled terminals.
- `inset` (default `[0, 0, 0, 0]`): cells at each edge of `rect` that aren't
  the terminal's, such as a pane's frame: left, top, right, bottom. A
  tiled terminal's inset counts toward its area's size: the area is the
  terminal's cells plus its inset, divided by its share of the area, on
  each axis. The terminal's content starts inside it, at the rect's top
  left moved by the inset's left and top: `open_float`'s `X`,`Y` count
  from there.
- `focus` (optional): the terminal the user types into. Without `events`,
  a change here is how the daemon learns the user moved focus. A report
  whose command started before a `focus` or `focus_direction` command
  ended may have read focus before that act landed: its `focus` is
  ignored, and the report the daemon runs after the act tells it.
- Unknown fields are ignored.

Without `events`, the daemon runs `report_layout` after each of its own
commands has ended, whether it worked or not (one past its timeout once it
has been killed), and after a terminal attaches, resizes, hangs up or
reports focus; never on a timer. With `events`, it runs it when `events`
says, and at each start and restart of `events`. Either way it is a layout act, run one at a time with the others, and
at most one waits. Exit 69 makes every pane its own layout area.

### Events

`events` is long-running: it starts when the pane provider is chosen, and
is killed, with its process group, when the daemon drops the pane provider
or ends. Each line it prints, up to 64 KiB (longer lines are dropped), has
the daemon run `report_layout` again. A line that is a JSON object may also
say:

```json
{"focus": "%2"}
{"closed": "%3"}
```

- `focus`: the user moved focus to this terminal.
- `closed`: this terminal closed. A move told less than 1 s after it, or
  on the same line, may be the pane provider's own, and isn't taken for
  the user's (see below).

Any other line, such as an empty one, only has the layout read again.

A line's `focus` may have been read before a `focus` or `focus_direction`
command landed, and still come after that command ended: followed as it
came, it would undo the daemon's own focus. How the daemon follows it
depends on `report_layout`.

**With `report_layout`**, the daemon follows a line's `focus` only as a
report says, the line having the daemon run one:

- A report that started after the last line, and after the last focus
  command ended, reads where focus is. The daemon follows its `focus`
  for the line's; or, if it gives none, fails, exits 69 or runs past its
  timeout, the line's own.
- A report that started before a focus command ended may have read
  focus before that command landed: whatever becomes of it, it tells
  nothing for the line, and the daemon runs another.
- A report that started after the last line, and after the last focus
  command ended, is also followed when its `focus` isn't the one the
  daemon last followed since a focus command ended. `events` need only
  name a focus when it changed from its own last line, which the daemon
  may not have followed.
- A line whose `focus` names a terminal the daemon doesn't know (the
  focus a report last told it, or one it asked focused since) holds the
  `focus` commands the daemon asks after it, until a report tells where
  focus is: if the user moved, as a window's terminal opened, the move
  stands and the newest `focus` command waiting is dropped; otherwise it
  runs then. The hold lasts while another command the report waits
  behind runs, or times out, then 1 s at most. It needs both `events` and
  `report_layout`; before a report has told any focus, a line only says
  where focus starts, and holds nothing. Nor does a line less than 1 s
  after a terminal closed, and a report ending a hold a terminal closed
  in, with a `focus` command waiting, isn't the user's move: a pane
  provider may move focus itself as a terminal closes.
- While one of the daemon's focus commands lands, a line or a report
  whose `focus` names a terminal the daemon doesn't know is the user's
  move, which that command may undo: the daemon follows it, and focuses
  it again once none lands, if it is a Neovim pane's terminal and no
  later move came. Not while a terminal closed as the command landed, or
  less than 1 s before it was asked. This too needs both `events` and
  `report_layout`.
- Once `report_layout` exits 69, it is run no more, and lines are
  followed as without it.

**Without `report_layout`**, the daemon follows a line's `focus` as it
comes, so a line read before one of its focus commands landed can undo
it.

When `events` ends, it starts again after 1 s, then 2 s, doubling up to
60 s; once it has run for 60 s, the wait is 1 s again. A restart that can't
start waits the same way. Exit 69, or a command that can't start the first
time, ends it for good: the daemon then runs `report_layout` as it would
without `events`.

## Built-in commands

A built-in pane provider other than Rex, such as tmux's, is a table whose
every capability runs `<name>` itself (ADR 0016):

```lua
find = { "{exe}", "provider", "builtin", "tmux", "find" },
```

- **Words:** `provider builtin NAME CAPABILITY`, hidden from help. The
  capability word wins over `<NAME>_CAPABILITY`.
- **Inputs:** only the variables this page documents for the capability,
  and the choosing attach's environment, such as `TMUX`.
- **Outputs:** the capability's stdout and exit status, as this page says.
  An unknown name, capability or extra word exits 69, unsupported, as does
  a capability the installed multiplexer is too old for.
- **Run by hand**, without `<NAME>_PROTOCOL`, it exits 2, saying a pane
  provider table runs it.

The words, inputs and outputs are frozen, and only ever gain forms: a
daemon upgraded in place runs a newer binary at `{exe}`. The commands it
runs, such as `tmux`'s, and its stderr are not.

### tmux

`<name>.builtin.tmux()`: every capability but `open`, on the tmux server
`TMUX` names. Every `tmux` call passes that socket with `-S`, and names the
pane or window it acts on with `-t`. A tmux window is a tab page area.

- `find`: the pane of the server whose tty is `TTY`, compared by device,
  as tmux itself tells a client inside it; `%N`, else exit 1. No context
  or find variables: `TMUX` leaks into terminals tmux doesn't run. It
  refuses tmux older than 3.2, naming the version, and a terminal of no
  pane with `this terminal (TTY) isn't a pane of the tmux server at
  SOCKET`. `<name>.inside.tmux` runs the same check.
- `open_beside`: `split-window -d`, `-h` or `-v` and `-b` from
  `DIRECTION`, `-l SIZE`, `-t ORIGIN`, running the attach command; prints
  the new pane's id.
- `open_float`: `new-pane -d -t ORIGIN` with `-x -y -X -Y`, running the
  attach command, its content on the float group: `X`,`Y` count from the
  top left of `ORIGIN`'s content, inside its inset, which is its
  `pane_left` and `pane_top`, and are made the window's from there. 3.7's flags give
  the content, a size under the window's; 3.8's give the frame, so it
  passes `X-1`, `Y-1`, `COLS+2`, `ROWS+2`. The frame stays: a float without
  one merges into the pane beneath. Prints the new pane's id; below 3.7,
  as `tmux -V` says, it exits 69.
- `open_tab_page`: `new-window -d -a` after `ORIGIN`'s window, running
  the attach command; prints the new pane's id. The session's current
  window stays: the daemon focuses the pane when Neovim goes to its tab
  page.
- `close`: `kill-pane`; done when the pane is already gone.
- `place_beside`: `join-pane -d`, `-h` or `-v` and `-b` from `DIRECTION`,
  `-l SIZE`, the terminal beside `ORIGIN`, without focusing it; then the
  `resize` below, since within one window the room the terminal leaves
  goes to its neighbour.
- `resize`: from `#{window_layout}`, read in tmux 3.8's JSON or the older
  string, the deepest split holding the terminal and `ORIGIN`; the
  terminal's part of it gets `SIZE` cells, by the border toward `ORIGIN`.
  One `resize-pane -x` or `-y` moves that border, on a pane of the part
  before it with no split of the same kind of its own, else on one of the
  part after it, when that part is the split's last. Where neither exists,
  as for `((P | A) / (X | Y)) | C | D`'s border before `C`, it exits 1.
  Under a top or bottom `pane-border-status`, `-y` on a pane by the status
  line sizes that pane's content, not its cell: when the pane resized is
  the other side's, the terminal's content comes a row short of `SIZE`,
  within the one cell.
- `focus`: `select-window` and `select-pane` on the terminal, in one tmux
  call, so every client on its session moves; never `switch-client`,
  which moves the most recently active client, whatever its session.
- `focus_direction`: `COUNT` steps in the window the most recently active
  client shows, else tmux's own current window, each a `select-pane -L`,
  `-R`, `-U` or `-D` only if the active pane isn't at that edge
  (`#{pane_at_left}` and the like), in one tmux call: tmux's own wraps
  round, this stops at the edge.
- `report_layout`: an area per window of the server, `@N`, a window
  linked into several sessions counted once, foreign panes included. Rects
  are each pane's content, as fractions of its window, with no inset; with
  `pane-border-status top`, a pane on the top row is reported from the top,
  one row taller, with an inset of 1 at the top. `focus` is the active pane
  of the window the most recently active client shows. A float is its
  frame, its content grown by a cell on each side, `"floating": true` with
  an inset of 1 all round; either may be partly off its window. In a
  zoomed window, `@N` holds only the panes it shows, the zoomed one at
  `[0, 0, 1, 1]`; the panes the zoom hides are in `@N~hidden`, where the
  unzoomed `#{window_layout}` has them, as their own `pane_*` are stale.
- `events`: one `tmux wait-for -E EVENT` waiter per event:
  `window-layout-changed`, `pane-resized`, `window-pane-changed`,
  `session-window-changed`, `client-session-changed`, `window-linked`,
  `window-unlinked`, `client-attached`, `client-detached` and
  `client-active`. An option that resizes panes, such as
  `pane-border-status`, ends only `pane-resized`. A waiter is no client:
  `session_attached`, `list-clients` and the user's hooks don't see it,
  and panes still get focus-out. Its first line, once tmux lists every
  waiter (`wait-for -E -l`, which names each by its client's pid) and none
  has woken for 30 ms, is where focus starts, `{"focus":"%N"}`, if a
  client shows any, else an empty line: either way the daemon reads the
  layout again, for what changed before they registered. A waiter that
  wakes is armed again; once no waiter has woken for 30 ms since the last
  was armed again (at most 250 ms) and tmux lists every waiter again, it
  prints `{"focus":"%N"}` if the focused pane, read as `report_layout`
  reads it, changed, else an empty line. A waiter failing
  within a second of starting is dropped; once every one is gone, it exits
  1. Below 3.8, as `tmux -V` says, it exits 69: the layout is then read
  after each act, and a focus move made with tmux's own keys is learned at
  the next key typed or focus report. Rejected: control mode (`tmux -C`),
  whose client counts as attached, runs the user's `client-attached` hooks
  and keeps every pane of its session from losing focus; and global
  hooks, which outlive a daemon killed.

`open_beside`, `place_beside`, `resize`, `close`, and `focus` on a hidden
pane unzoom its window, as tmux's own commands do; `open_tab_page` leaves
a zoom as it is.

### herdr

`<name>.builtin.herdr()`: `find`, `close`, `report_layout`, `open_beside`,
`open_tab_page`, `place_beside`, `resize`, `focus`, `focus_direction` and
`events`, on the herdr server whose socket
`HERDR_SOCKET_PATH` names, in its socket API: newline-delimited JSON, one
request per connection, a reply's fields it doesn't read ignored; `events`
holds its one connection open. Context variables
`HERDR_SOCKET_PATH`, find variables `HERDR_PANE_ID`: a herdr server is the
reach, its workspaces no boundary. Terminal ids are herdr pane ids, such as
`w1:p4`, which a live handoff keeps. A herdr tab is a layout area, and a
tab page area. herdr has one focus per server, not per client: `focus`,
`focus_direction` and herdr's own keys move every client attached.

- `find`: `ping` first, refusing a protocol below 22 (herdr 0.9.5's),
  naming both; a newer one is tried, with a line on stderr. Then
  `pane.process_info` for the attaching terminal's `HERDR_PANE_ID`
  (`<NAME>_ENV_HERDR_PANE_ID`), and the controlling terminal of its
  `shell_pid`, compared with `TTY` by device: herdr's own `tty` field is
  always empty, and `HERDR_PANE_ID` leaks into the panes of a tmux run in a
  herdr pane. The choosing attach's `HERDR_ENV` must be `1`. Where it can't
  be proved, the pane having no process or its terminal being unreadable,
  it trusts `HERDR_PANE_ID`, the pane being there, as Rex's trusts
  `REX_BLOCK`. Prints the pane id. It has 0.5 s. `<name>.inside.herdr`
  runs the same proof, unprovable being no.
- `open_beside`: exit 1, with `herdr tab w1:t1 is zoomed`, if `ORIGIN`'s tab
  is zoomed. Else `layout.apply` makes a tab (`focus:false`) in `ORIGIN`'s
  workspace, labelled `TITLE`, whose one pane runs the attach command from
  `ATTACH`, with no shell; `pane.move` puts that pane beside `ORIGIN`
  (`focus:false`), split right for `left` and `right`, down for `up` and
  `down`, its `ratio`, the first pane's share, `1 - RATIO`, or `RATIO` for
  `left` and `up`, clamped to 0.1–0.9; for `left` and `up`, `pane.swap`
  with `ORIGIN` as its source, which focuses it, then `pane.focus` gives
  the server's focus back if it was elsewhere. Last, the tab's root split
  (`path: []`) is set to the ratio it has, which has herdr resize the ptys
  a move leaves at their old size, and again 100 ms later, for a terminal
  that went to the alternate screen before a client drew it there. A
  `zoomed_tab` reply, or any failure after `layout.apply`, closes the pane
  made and exits 1; the requests have 4 s, and the close 0.5 s of its own.
  A `layout.apply` with no answer, or one that can't be read, closes the
  tab labelled `TITLE`, if herdr has it by then. Prints the pane id, which
  the move keeps. An attach command not UTF-8 exits 1: herdr's JSON can't
  carry it.
- `close`: `pane.close`; done when herdr says `pane_not_found`.
- `report_layout`: one `session.snapshot`: an area per tab of every
  workspace, its id the tab's, foreign panes included. Rects are herdr's,
  which take in a pane's frame, as fractions of the tab's area. Insets are
  an alternate-screen program's with herdr's default borders: `[1, 1, 1,
  1]` in a tab with a split, none for a lone pane; on the primary screen
  herdr keeps one more column on the right, for its scrollbar. In a zoomed
  tab, the zoomed pane, the tab's focused one, is alone in the tab's area at
  `[0, 0, 1, 1]`, its inset `[1, 1, 1, 1]` as herdr keeps its frame where
  the tab has others; the panes the zoom hides are in `<tab id>~hidden`,
  such as `w1:t2~hidden`, at the unzoomed rects herdr still gives them.
  herdr's zoom follows focus: focus moved within a zoomed tab leaves it
  zoomed on the pane focused, which the report shows alone.
  `focus` is the server's focused pane, which a close moves with no focus
  event: with `events`, a report's focus is the one the daemon follows.
- `open_tab_page`: `pane.get` for `ORIGIN`'s workspace, then `layout.apply`
  makes a tab there (`focus:false`), whose one pane runs the attach
  command from `ATTACH`, `sh` putting the pane on the alternate screen
  and then becoming it; prints its pane id. The pane is there before the
  daemon focuses it: one that leaves the primary screen as herdr answers
  `pane.focus` may keep the scrollbar's column short until the tab is
  next laid out, which `focus` sees to (SPI-1207). The server's focus
  stays: the daemon focuses the pane when Neovim goes to its tab page. A
  tab made by an apply that got no answer in its 4 s closes itself: the
  daemon gives the pane up, so its attach is refused, or ended as closed
  if it came first, and ends; herdr closes a pane whose command ended,
  and a tab with its last pane.
- `place_beside`: exit 1, with `herdr tab w1:t1 is zoomed`, if the tab of
  `ORIGIN` or of the terminal is zoomed, as herdr moves no pane into or out
  of one; and if the terminal is in another workspace than `ORIGIN`, as a
  move there would give it another id. From another tab, one `pane.move`
  beside `ORIGIN`, as `open_beside` moves its pane: split right or down, its
  `ratio` `1 - RATIO`, or `RATIO` and a `pane.swap` for `left` and `up`,
  then the tab's root split set to the ratio it has, twice. herdr refuses a
  move within one tab (`same_tab`), so from `ORIGIN`'s own tab it takes two:
  out to a new tab of the workspace (`new_tab`, `focus:false`), then beside
  `ORIGIN`; if the second fails, the terminal is left in that tab and it
  exits 1, with no way back: it stays there until the daemon asks again,
  which it does only once the tab page's windows change (SPI-1194). The
  server's focus stays where it was: the move back focuses the terminal only
  if it had the focus, and the swap's source is the terminal if it had the
  focus, else `ORIGIN`, the focus then put back if it was elsewhere. Last,
  with `SIZE`, the `resize` below, since within one tab the room the
  terminal leaves goes to its neighbour. The pane keeps its id. The tab it
  passes through may show in herdr's tab bar for a frame, as `open_beside`'s
  does. The requests have 1.5 s.
- `resize` (ADR 0018): `pane.layout` of the terminal's tab, whose split tree
  it reads from herdr's split ids: `split_<n>_root`, or `split_<n>_<bits>`,
  `<n>` the split's place in pre-order and the bits its
  `layout.set_split_ratio` path from the root, `0` into the first child and
  `1` into the second. herdr doesn't document them, so they are read
  strictly: an id of any other form, or splits and panes that aren't where
  their ids and herdr's rounding put them, exit 1, resizing nothing. The
  lowest split holding the terminal and `ORIGIN` gets the ratio that gives
  the terminal's part `SIZE` cells of content plus a frame of two cells for
  each pane across it, herdr's default borders, in one
  `layout.set_split_ratio`, which lays the tab out again; herdr keeps each
  part of a split at 10 % or more. `DIRECTION` must be along the split. A
  zoom stays as it is.
- `focus`: `pane.focus` on the terminal, which goes to its tab and
  workspace. Then, if the pane is alone in its unzoomed tab and its pty,
  as `TIOCGWINSZ` on its process's terminal has it, is one column
  narrower than its rect, a `pane.resize` of `amount` 0, which moves no
  split but has herdr lay the tab out again, every 10 ms until the pty
  fits, for at most 0.3 s: herdr may keep the scrollbar's column from a
  pane that went to the alternate screen as the focus came (SPI-1207).
- `focus_direction`: `COUNT` steps of `pane.focus_direction`, the first
  from the server's focused pane as `session.snapshot` has it, each after
  from the pane the last landed on. Where herdr answers `no_neighbor`, at
  the tab's edge, it stops, done; a step that moves nothing for any other
  reason exits 1, with herdr's reason.
- `events`: one `events.subscribe`, held open, to `pane.focused`,
  `pane.exited`, `pane.closed`, `pane.moved`, `pane.created`,
  `layout.updated`, `tab.focused`, `tab.closed` and `workspace.focused`
  (herdr names them with an underscore in the events it sends,
  `pane_focused`).
  - **First line:** where focus starts, `{"focus":"w1:p4"}`, if herdr has a
    focused pane.
  - **Closes:** `pane.exited` and `pane.closed` print `{"closed":"w1:p4"}`.
  - **Focus** is never read from an event: herdr sends them out of causal
    order, a `pane.focused` before the `pane.created` of its pane. After a
    focus event, or a close (`pane.exited`, `pane.closed`, `tab.closed`),
    which moves the server's focus with no focus event, it reads a fresh
    `session.snapshot` on a connection of its own, and adds `"focus"` to
    the line only when the focused pane isn't the last it printed. A focus
    event that adds nothing prints nothing; a read that fails, a bare
    line, the report it has the daemon run telling focus.
  - **Other events** print a bare line, as does an event of a kind it
    didn't subscribe to. Zooming and unzooming, with herdr's keys or its
    API, send `layout.updated`. A JSON line that is no event is skipped.
  - **Its end:** exit 1, never 69, when herdr ends the subscription: an
    `events_lost` error, the connection closed, as every connection is at
    a live handoff, a line that isn't JSON, or no herdr to subscribe to.
    The daemon starts it again.

### zellij

`<name>.builtin.zellij()`: every capability but `open`, `place_beside`,
`resize` and `events`, on the zellij session `ZELLIJ_SESSION_NAME` names. Every
call is `zellij --session "$ZELLIJ_SESSION_NAME" action …` in the choosing
attach's environment, whose `ZELLIJ_SOCKET_DIR` and `HOME` find the
session, less `ZELLIJ_PANE_ID`, which zellij takes as the pane issuing the
action. Context variables `ZELLIJ_SESSION_NAME` and `ZELLIJ_SOCKET_DIR`;
find variable `ZELLIJ_PANE_ID`. Terminal ids are `terminal_N`; a foreign
plugin pane is `plugin_N`. A zellij tab is a tab page area. zellij acts for
the client that last pressed a key: until one has, a focus act moves no
client, and with no client attached, `focus_direction` fails.

- `find`: zellij 0.46.0 or newer, else `zellij 0.45.1 is older than
  0.46.0`. Then a proof from the process table, as zellij tells no pane's
  tty or pid: `<NAME>_ENV_ZELLIJ_PANE_ID` and `ZELLIJ_SESSION_NAME` set, a
  `TTY`, and `PID`'s session leader on that tty, a child of a process whose
  name holds `zellij`, as anything zellij starts in a pane is; a process
  table it can't read trusts the variables. Then `list-panes` listing the
  pane, not exited. Prints `terminal_N`, else exits 1.
  `<name>.inside.zellij` runs the proof alone, running no zellij command.
- `open_beside`: `new-pane --no-focus --close-on-exit --name <name>
  --direction right|down -- ATTACH…`, with `ZELLIJ_PANE_ID` the origin's
  number, which splits the origin, wherever it is, moving no client's
  focus. zellij splits only right or below, halving the origin: for `left`
  or `up`, `move-pane --pane-id NEW left|up` then swaps the new pane with
  the origin, its one neighbour that side; a swap that fails leaves it
  right or below, says why on stderr, and still prints the id. `SIZE` is
  ignored. A split fails while the origin's tab shows its floating panes,
  and may still start its command: so first, `list-panes` and `list-tabs`
  saying the origin's tab shows them, they are hidden around the split and
  its swap (`hide-floating-panes` and `show-floating-panes --tab-id`);
  hiding them failing fails the open, with no split. Every step but
  showing them again is done within 3 s, then that within 1 s more, so
  the floats are shown again before the 5 s timeout: a step past its time
  is killed, and any left, the swap say, skipped. Prints `terminal_N`.
  A `new-pane` killed at its time may have opened its pane all the same,
  running the attach with an id nobody was told: the open has failed, so
  the daemon has given the pane up. An attach that comes after the
  failure is refused, its pane id expired; one that came before it is
  ended as closed when it comes. Either way the attach exits, and
  `--close-on-exit` closes the pane.
- `close`: `close-pane --pane-id`, which is done for a pane already gone.
  If it fails, it is done when `list-panes` doesn't list the pane, or when
  zellij says the session isn't there (`There is no active session!`, or
  `Session 'NAME' not found` with others running), as its panes aren't
  either; else, the listing failing too, it exits 1.
- `open_float`: `new-pane --floating --pinned true --no-focus
  --close-on-exit --name <name> -x -y --width --height -- ATTACH…`, with
  `ZELLIJ_PANE_ID` the origin's number, which opens it in the origin's
  tab, moving no client's focus. zellij shows a tab's floats only while
  one of them has focus, and focusing a tiled pane hides them: the float
  is pinned, shown whichever pane has focus, as a Neovim float is shown
  whichever window is current. The flags are the float's frame, in cells
  of the screen, as `list-panes` gives the origin's content: its top left
  moved by `X`,`Y`, less a cell, and `COLS`+2 by `ROWS`+2, a left or top
  under 0 made 0. zellij keeps a float inside its tab; nothing corrects
  it after, as the next `report_layout` says where it went. `AREA_BOUNDS`
  is ignored. Prints `terminal_N`.
- `open_tab_page`: `new-tab --close-on-exit --no-focus -- ATTACH…`, a
  tab after the last, moving no client: the daemon focuses its pane when
  Neovim goes to its tab page. `new-tab` prints the tab's id, and with no
  client attached prints one and makes nothing: so it prints the tab's
  terminal pane, as `list-panes` lists it, and without one exits 1, `zellij
  made no tab (id N)`. The tab is made from the user's tab template, such
  as a `new_tab_template` of several panes, the attach in its bare one: of
  several, it prints the one whose `terminal_command`, the words joined by
  spaces, is the attach's, and with none such exits 1, rather than take a
  pane of the user's.
- `focus`: `focus-pane-id`, which goes to the pane's tab; a pane already
  focused, exit 2 with `Pane Terminal(N) is already focused` on stderr, is
  done, and any other failure is one. Focusing a float shows its tab's
  floats, and a tiled pane hides them.
- `focus_direction`: `move-focus DIRECTION`, `COUNT` times, one call each.
  It never wraps: at the tab's edge it moves nowhere.
- `report_layout`: `list-panes --json`, `list-tabs --json --all` and
  `list-clients`; an area per tab, `tab_N`, by its stable id. Its extent
  starts at the top left of the tab's tiled selectable panes and is the
  tab's viewport in size, so the tab and status bars, which can't be
  selected, are outside it. Every selectable pane is in it; one zellij
  suppresses, hidden in a stack or replaced in place, isn't. Each rect is
  the pane's frame; its inset is the frame less the content on each edge,
  such as `[0, 1, 1, 0]` for a tiled pane's title row and the separator on
  its right, `[1, 1, 1, 1]` for a float, which is `"floating": true` whether
  its tab shows its floats or not: `list-panes` doesn't tell a pinned float,
  shown either way, from a hidden one. In a tab with a pane full screen
  (`is_fullscreen_active`), `tab_N` holds that pane, at `[0, 0, 1, 1]`, and
  the floats; the tab's other tiled panes are in `tab_N~hidden`, at the
  rects `list-panes` gives them, where they are without it. The full screen
  pane is the one `is_fullscreen` and the size of the viewport, as
  `is_fullscreen` is true of any pane a client has focused. `focus` is the
  pane of the one client `list-clients` lists; with none or several, none,
  as zellij doesn't say which the user types in, and none, said on stderr,
  if `list-clients` fails. Not `is_focused`, which is true of a pane any
  client ever focused.

No `place_beside` or `resize`: zellij moves a pane only by swapping it with
a neighbour, and resizes only by steps of 5 % of the tab. No `events`:
zellij's command line streams no layout or focus change, so a focus move
made with zellij's keys is learned at the next report, such as the one a
pane's focus report has the daemon run.

### Herdr app

`<name>.builtin.herdr_app()`, its table named `herdr-app` (ADRs 0019 and
0020): `find`, `close`, `open_beside`, `open_tab_page`, `report_layout`,
`focus`, `focus_direction` and `resize`, for now, on the hc core whose
socket `HC_TERMINAL_SOCKET` names and the Herdr app window under
`HERDR_APP_HOME` (else `~/.config/herdr-app`). Context variables
`HC_TERMINAL_SOCKET` and `HERDR_APP_HOME`, find variable
`HC_TERMINAL_ID`: the core and the app's home are the reach, a Herdr app space no boundary. Terminal ids are hc
terminal addresses, such as `t7`, opaque strings; the core's `doc.get
{name: "herdr-app"}` is the only map from a terminal to its Herdr app
pane, a block of the doc.

- **The core:** JSON-RPC 2.0, one JSON value a line, on one connection
  held for every request of a capability, `hello` first. It speaks
  protocol generation 1 and needs only the methods a capability calls, as
  `hello`'s `methods` lists them; on a core of another generation, or
  lacking one, a capability exits 69 (`find` refuses, below), naming it
  and both versions, the core's from `hello` and the app's from `herdr-app
  --version`, within the capability's time: `the hc core has no
  terminal.kill (hc core 0.1.21, herdr-app 0.1.16)`. Lines that answer no
  request of its own, such as event notifications, are skipped.
- **The window:** `herdr-app ARGS…`, in the choosing attach's environment,
  answering one JSON object, found on `PATH`, else at
  `~/.local/bin/herdr-app`, where an installed Herdr.app keeps it; else
  none, `no herdr-app on PATH, nor at /Users/me/.local/bin/herdr-app`,
  which `find` refuses with and `open_beside`, `open_tab_page`, `focus`
  and `focus_direction` exit 69 with; `report_layout` reports without a
  focus.
  `close` never runs it but for a version. With no window under its home,
  `herdr-app` exits 2, saying so on stderr. A window act is `herdr-app do
  COMMAND JSON`. A command a capability acts with that the app lacks, or an
  argument of it, exits 69, as a method the core lacks does: `herdr-app
  has no pane.split (hc core 0.1.21, herdr-app 0.1.16)`, `herdr-app's
  pane.split takes no argv (…)`; only a `pane.swap`, or a `layout.resize`,
  `open_beside` lacks warns instead.

- `find`: `HC_TERMINAL_ID` (`<NAME>_ENV_HC_TERMINAL_ID`) must name a
  terminal of this machine: a remote space's, `machine/t7`, is refused.
  Then `hello`, as above, with `terminal.get` and `doc.get`;
  `terminal.get` finds the terminal `live`, and the controlling terminal
  of its `pid` is `TTY`, compared by device, as `HC_TERMINAL_ID` passes on
  to the panes of a multiplexer run in the pane; exactly one block of the
  doc shows it, in any space, the doc read again every 25 ms while it
  shows in none, as the app writes a new terminal's block only once the
  core has started it; and `herdr-app status` answers. Where its
  process or its tty can't be read, it trusts `HC_TERMINAL_ID`, the
  terminal being live in a pane. Every other failure refuses (exit 1), a
  missing method or `herdr-app` too, as exit 69 from `find` would accept
  the terminal. Prints the address. It has 2.5 s.
  `<name>.inside.herdr_app` runs the same proof in 0.5 s, unprovable
  being no.
- `close`: `terminal.kill`; done when the core answers the terminal's
  record, finished, or `not_found`; any other error exits 1. Killing a
  terminal closes its pane, and a terminal running an attach hangs up.
- `open_beside` (ADR 0020): `doc.get`, `ORIGIN`'s one block, else exit 1
  with `t7 has no Herdr app pane` or `t7 shows in 2 Herdr app panes`. Then
  `herdr-app do pane.split {direction, pane, argv}` of that pane, `right`
  for `left` and `right`, `down` for `up` and `down`, its `argv` the
  attach command from `ATTACH`, run with no shell; the new pane takes the
  window's focus, which stands, and halves the origin's room. Right
  after, the core's `terminal.keep {terminal, keep: false}` of the new
  terminal, so the core gives it no shell again once lost, as when a
  signal kills the attach; only the panes it opens, and a failure warns
  on stderr. (`herdr-app do
  terminal.keep {terminal, place}` is another thing, never called.) The
  doc must then show the new terminal in one block, read again every
  25 ms for up to a second while it shows in none; else it kills the
  terminal, on a connection of its own with 0.5 s, and exits 1. For
  `left` and `up`, `herdr-app do pane.swap {pane, direction}` swaps the
  new pane with the origin's, the focus staying with it; a failure warns,
  leaving it right or below. A split refused, past its time, or whose
  answer names no terminal exits 1, killing nothing: a pane made all the
  same runs an attach whose pane id the daemon has given up, which is
  refused, or hung up if it had attached, and exits, closing the pane.
  Last, with `RATIO`, the new pane gets `RATIO` of the weight it and
  `ORIGIN`'s pane have together, set as `resize` below sets them; `SIZE`
  and the chrome are ignored. From the doc that showed its block, read again
  after a swap that worked; a failure warns, leaving the halves the split
  made. What it warns of goes on stderr, after the failure's own words if
  it fails. The requests share 4 s. Needs `doc.get`, `terminal.keep` and
  `terminal.kill`. Prints the new terminal's address. An attach command
  not UTF-8 exits 1: JSON can't carry it. A split into a zoomed tab
  unzooms it.
- `open_tab_page`: a Herdr app tab is a tab page area. `tab.new` with an
  `argv` runs it through the login shell and keeps that shell after it, so
  the tab is made bare and the attach split into it:
  1. `hello`, with `doc.get`, `terminal.kill` and `terminal.keep`;
  2. `ORIGIN`'s space, from the one block of the doc showing it (none or
     several exits 1);
  3. `herdr-app do tab.new {focus: false, space}`, with no `argv`;
  4. `pane.split {direction: "right", pane, argv: ATTACH…}` into the new
     tab's pane, its shell's block in the doc, running the attach with no
     shell;
  5. `terminal.kill` of that shell, leaving the attach the tab's one pane,
     so the tab closes when the attach ends;
  6. the core's `terminal.keep {keep: false}` of the attach, so it ends
     with the core rather than coming back as a shell.

  The shown tab and focused pane stay as they were; the new tab's focused
  pane is the attach. If no block of the doc shows the shell or the attach
  within 1 s, it is killed and the open exits 1; a split that fails kills
  the shell and exits 1. Killing what it made has 0.5 s more, on a
  connection of its own. If the shell's kill fails, the tab keeps a login shell and won't
  close when the attach ends; that, and a keep that fails, is only said on
  stderr, after the failure if the open fails. A command or argument
  `herdr-app` doesn't know exits 69, naming it and both versions, as does
  no `herdr-app`, naming where it looked. Prints the attach's terminal. It
  has 4 s.
- `report_layout`: `doc.get` and `terminal.list`, then `herdr-app
  status`. A Herdr app tab is a layout area: an area per tab of every
  space, its id the tab's (`tb…`). Each rect is the pane's outer share of
  its tab, from the doc's weights alone (a node with no `size` weighs 1),
  as the weights share the panes' outer extent, chrome included. A mod's
  pane is a foreign pane, by its pane id (`p…`). Each inset is the pane
  chrome in cells, the same for every pane: the measured, 5 columns and 4
  rows at font size 14 and zoom 1, scaled by `status`'s `font_size` alone
  (taken as 14 outside 4 to 200), unless the shown tab's cells tell
  another more than a cell away: the window's `zoom` and `ui_font_size`
  are left to them. They tell it on each axis by least squares, a pane's cells
  plus the chrome being its share of the tab's outer extent, from the live
  terminals with cells along it, when their shares differ by a quarter or
  more; a solve outside 0 to twice the measured is taken for cells it
  can't use, as a zoomed pane's. A hidden tab's cells are never read: they
  may be stale, or the 120x40 of a tab never shown. The app doesn't say
  where in the chrome the content starts: the inset splits it evenly, the
  odd cell right and top, `[2, 2, 3, 2]` at font size 14. So the area,
  cells plus inset over share, is the same from every pane of a tab within
  rounding: the app rounds each pane to whole cells, which may put it
  about 1 ÷ its share cells off.
  - A node sized in pixels takes room its siblings' weights don't share:
    their rects, and those of every pane under them, are approximate, and
    their cells tell no chrome. A terminal under such a node, its room
    unknown in shares, is in a layout area of its own, its id the pane's,
    at `[0, 0, 1, 1]` with no inset.
  - So is a terminal two blocks of the doc show, counted over every block
    as `focus` counts them, its area's id its first block's pane id. Its
    blocks are foreign panes by their pane ids, but for one sized in
    pixels, which is none.
  - A tab whose tree can't be read, such as one with a node of a type it
    doesn't know, is left out, said on stderr (`herdr-app report_layout:
    tab tb… left out: unknown node type "stack"`); each terminal whose
    block there can still be read, by its pane id, is in an area of its
    own as above. A doc without spaces or tabs, or a tab without an id,
    fails the report.
  - `focus` is what status's `focused_pane` shows: its terminal, or its
    pane id for a mod. With no window answering, there's none, said on
    stderr.
  - No zoom: neither the doc nor `status` shows it, so a zoomed tab is
    reported unzoomed, and Neovim's screen is the whole tab's while one
    pane fills it.
- `focus`: the window has one focus, its focused pane. `pane.focus` of the
  terminal's one pane, which shows its tab; a terminal no block shows, or
  two, exits 1. Needs `doc.get`.
- `focus_direction`: `pane.go`, `COUNT` times, about 9 ms each, after the
  core's `hello`, so a core of another generation exits 69. It goes to the
  neighbour on that side focused most recently, not the nearest, and at
  the tab's edge moves nowhere, done.
- `resize`, in `report_layout`'s model, which it needs, as the daemon
  sizes only the panes a layout report places: a pane's outer extent is
  its share of its tab, from the weights, times the tab's, and its cells
  that less the chrome. `doc.get`, the one block of the terminal and of
  `ORIGIN`, in one tab, and the lowest split holding both, which must be
  a `row` for `left` and `right`, a `column` for `up` and `down`; else
  exit 1. Its two children holding them, the terminal's part and
  `ORIGIN`'s, get the ratio that gives the terminal's part `SIZE` cells
  and the chrome of each pane along it, held to leave each part its
  chrome and a cell, out of the pair's outer extent: their share of the
  tab, by the weights of every split along the axis over them, times the
  tab's extent. A node with a weight it can't read, or sized in pixels,
  among the pair or in a split along the axis over them, exits 1,
  resizing nothing: their share can't be told; one sized in pixels in a
  split across the axis is no matter. Then `herdr-app status`, which must
  name the shown tab (a `status` the app lacks exits 69), and
  `terminal.list` measure the window. Every tab has the same room, so
  the shown tab's cells measure any tab, a hidden one's too, whose own
  cells may be stale. The tab's extent along the axis is the cells plus
  chrome of the panes a line across the shown tab crosses, through the
  middle of one of them: such a line crosses the whole tab however its
  panes are split, so cells laid out by the weights before a
  `layout.resize` just sent, which the app may not have applied, tell it
  as well. Of the lines whose panes are all measured (live cells, not
  under or beside a node in pixels, not shown twice), it takes the one
  crossing the fewest; with none, it exits 1.
  - The chrome is `report_layout`'s, but while the shown tab is zoomed,
    which `report_layout` doesn't know: then, as `tabs.<tab>.zoomed` in
    the app's `view.json` under its home says, the zoomed pane fills the
    tab and the others' cells are stale, so it alone measures the window,
    its cells plus chrome the tab's extent, and the chrome is the
    measured, scaled by the font size, one pane being too few to solve
    it. No `view.json`, or no zoom there, is none; one that can't be read
    exits 1.
  - In a split of two, one `layout.resize` of the terminal's part against
    `ORIGIN`'s sets the ratio; in one of three or more, one of each, the
    terminal's part first, keeping their sum so the split's other
    children keep their room, unless the second fails, which exits 1 and
    leaves the first set, the sum not kept. Weights keep six decimals;
    one already so isn't set again.
  - As herdr's `resize` adds its frame, `ORIGIN`'s part takes what is
    left, so it comes short of Neovim's by about a chrome for each pane
    along the split, where Neovim has a one-cell separator.
  - A `layout.resize` the app lacks, or its `weight`, exits 69. Needs
    `doc.get` and `terminal.list`. It has 1.5 s.

No `events`, for now: the core sends no focus event. `pane.focus`,
`pane.go` and a tab's selection send the panes' programs focus reports,
and a pane's focus report has the daemon run `report_layout`, so a focus
move made with the app's own keys is learned at that report. Whether a
mouse click between panes sends focus reports is unchecked; if it
doesn't, a click is learned only at the next report something else has
the daemon run.

### Tern

`<name>.builtin.tern()`, its table named `tern` (ADR 0022): `find`, `close`,
`open_beside`, `open_tab_page`, `place_beside`, `resize`, `focus`,
`focus_direction`, `report_layout` and `events`, speaking the Tern daemon's
Unix socket (`TERN_PANE_SOCKET`) directly as `ClientKind::Cli` using 4-byte
little-endian length-prefixed proto3 frames and in-place `Structure` JSON
mutations via optimistic-concurrency `SwapLayout`. Context variables
`TERN_PANE_SOCKET` and `TERN_WINDOW_KEY` (empty string for the first Tern
window), find variable `TERN_PANE`: one Tern window is reach, its Tern spaces
no boundary. Terminal ids are Tern pane ids (`u64` decimal strings). Requires
Tern daemon protocol level 87 (Tern v1.0.0) or newer: below 87, `find` refuses
(exit 1) and all other capabilities exit 69.

- `find`: `TERN_PANE` (`<NAME>_ENV_TERN_PANE`) as `u64`, non-empty
  `TERN_PANE_SOCKET`, present `TERN_WINDOW_KEY` (`""` allowed), and a
  character-device `TTY`. `Hello { version: 87, kind: Cli, window }` checks
  protocol `>= 87`; `Inspect` finds the Tern pane live (`exited` unset);
  `Process` proves `child.pid`'s controlling terminal matches `TTY` by
  device before polling `Structure` (unreadable pid/tty trusts `TERN_PANE`
  with a stderr warning); then confirms the Tern pane appears in some Tern
  tab's `root`, `pips` or `sheets` (polling `Inspect` every 25 ms up to 1 s
  within 2.5 s; parked panes are refused). Local PTYs opened by remote Tern
  clients (`ssh-key`/`tailscale`) are accepted. `<name>.inside.tern` runs
  the same proof within 0.5 s, unprovable being no.
- `open_beside`: preflights `ORIGIN` as a tiled non-indivisible leaf
  (refusing Tern PiPs, sheets, Workplanes, fullscreen plugins, and split
  depth past 32), allocates pane and split ids from `Welcome.ids`, sends
  `Request::Spawn` with direct UTF-8 argv from `ATTACH` and `keep_open:
  false`, fences with `Inspect` to catch id-less `Reply::Failed`, commits
  via CAS `SwapLayout` (4 s budget, omitting `reveal`, clearing
  `tab.zoomed`, clamping `RATIO` to `0.1..=0.9`, preserving focus), and
  sends `Request::Kill` on a fresh connection (0.5 s) if either the fence
  or committing fails.
- `open_tab_page`: same spawn/fence/CAS/rollback flow, inserting a new
  `SavedTab` right after `ORIGIN`'s Tern tab in `ORIGIN`'s Tern space,
  keeping `active`, `space`, focus and zoom unchanged.
- `place_beside`: single CAS `SwapLayout` (1.5 s, omitting `reveal`)
  measuring the Tern window from the pre-move `Structure` and `Inspect.panes`,
  detaching `TERMINAL` (handling Tern PiP rebind via `Node::heir`, focus via
  `cycle(-1)` + unzoom while preserving `TERMINAL`'s focus on same-tab moves,
  sole-leaf Tern tab removal / Tern PiP landing + `active`/`space`/`recent`
  repair) and splicing it beside `ORIGIN` in `DIRECTION`, sizing with `SIZE`
  when the active Tern tab has measured Tern panes (else `RATIO`), and
  clearing `dst_tab.zoomed`. Preserves the Tern pane id.
- `resize`: finds the lowest `Split` holding `TERMINAL` and `ORIGIN` along
  `DIRECTION`, computes Tern tab outer extent via a line sum across the
  active Tern tab's measured Tern panes (`exited` unset, `width > 0`,
  `height > 0`) plus solved chrome (or the zoomed Tern pane alone when
  zoomed), and sets `Split.ratio` for `SIZE` plus the subtree's chrome
  (`0.1..=0.9`), falling back to `RATIO` when unmeasured (e.g. headless
  Tern daemons or unfocused unsized Tern windows). Leaves `tab.zoomed`
  unchanged.
- `close`: reverse order (`SwapLayout` first — uncovering parked `covers`
  panes, rebinding/landing Tern PiPs, removing sheets or sole-leaf Tern
  tabs, updating `tab.focus` and `active`/`recent`, omitting `reveal` —
  then idempotent `Request::Kill` if live). Exits 0 when already absent
  from both `Structure` and `Inspect.panes`.
- `report_layout`: an area `tab_<id>` per Tern tab across all Tern spaces,
  including non-terminal leaves as foreign panes; zoomed Tern tabs place
  `tab.focused_leaf()` alone at `[0, 0, 1, 1]` and hidden leaves in
  `tab_<id>~hidden`; Tern PiPs and Workplane sheets get own single-pane
  areas (`pip_<pane>`, `sheet_<pane>`). Solves constant per-pane chrome by
  least squares from the active unzoomed Tern tab's measured Tern panes
  when shares differ by `>= 0.25` (bounded `0..=12` cols, `0..=8` rows,
  split evenly with odd cell right/top), else `[0, 0, 0, 0]`. `focus` is
  the active Tern tab's `tab.focus`.
- `focus`: CAS `SwapLayout` locating `TERMINAL` in `root`, `pips` or
  `sheets`, setting `tab.focus`, unstashing and raising a Tern PiP above
  its siblings, unzooming if `zoom_target()` changed, updating sorted
  `recent`, setting `space`, `active`, and `reveal: Some(TERMINAL)`.
- `focus_direction`: computes `COUNT` steps locally on the active Tern
  tab's split-tree rects using Tern's `Node::neighbor_by` geometry (`EPS =
  1e-4`, largest perpendicular overlap → smallest center distance → first
  in reading order), stopping at Tern tab edges, stepping from a Tern PiP
  via its owner, and moving & unzooming from a zoomed Tern tab; commits one
  `SwapLayout` with `reveal` only if focus moved.
- `events`: subscribes (`PANE_SPAWNED | PANE_RESIZED | PANE_CLOSED |
  PANE_EXITED | LAYOUT_CHANGED`) before initial `Inspect`, prints the
  initial focus line, filters cross-window noise via `Inspect.revision`
  and per-window tracked panes, emits `{"closed":"<id>"}` (with `"focus"`
  on the same line when `LayoutChanged` sees a non-parked Tern pane removed
  from `Structure`, suppressing the trailing `PaneClosed` duplicate),
  `{"focus":"<id>"}`, or a bare line, and exits 1 (never 69) on EOF or
  error after startup.

No `open_float`: Tern PiPs snap to four corners of an owner leaf and grow
1.5× on focus, so float groups are drawn in window panes instead.

## Placeholders

Every variable but `<NAME>_ENV_*` is also a placeholder: a whole argv word,
the lower-cased rest of its name in braces. `{terminal}` is
`<NAME>_TERMINAL`.

- Every capability gets `{capability}`, `{protocol}` and `{exe}`.
- `{attach}` alone becomes several words: the attach command's.
- A value the act doesn't have becomes one empty word.
- `{{name}}` passes `{name}`.
- A placeholder inside a longer word passes as written, with a warning when
  the config is checked. Other braces, such as tmux's `#{pane_id}`, are
  never looked at.
- A whole-word placeholder the capability isn't given makes the config
  check ignore that capability, with a warning.

## Capabilities

| Capability | Inputs | What it does |
|---|---|---|
| `open` | `attach` `attach_json` `title` `pane` `cols` `rows` | opens a terminal running the attach command, wherever the pane provider puts one, and prints its id |
| `open_beside` | `attach` `attach_json` `title` `pane` `origin` `direction` `size` `ratio` `cols` `rows` | opens it beside `origin`, on side `direction`, and prints its id |
| `open_float` | `attach` `attach_json` `title` `pane` `origin` `x` `y` `cols` `rows` `origin_cols` `origin_rows` `area_bounds` | opens it floating over `origin`, at `x`,`y` and `cols` x `rows`, and prints its id |
| `open_tab_page` | `attach` `attach_json` `title` `pane` `origin` `cols` `rows` | opens it in a new tab page area, and prints its id |
| `close` | `terminal` | closes the terminal; must succeed on one already gone |
| `find` | `pane` `pid` `tty` `title`, and `<NAME>_ENV_<VAR>` for each of `find_vars` | prints the attaching terminal's id (see [`find`](#find)) |
| `place_beside` | `terminal` `origin` `direction` `size` `ratio` | moves the terminal beside `origin`, on side `direction` |
| `resize` | `terminal` `origin` `direction` `size` `ratio` | sets the terminal's share of the split it makes with `origin`, the terminal across it |
| `focus` | `terminal` | makes the terminal the one the user types into, wherever it is |
| `focus_direction` | `direction` `count` | moves focus `count` steps in `direction` |
| `report_layout` | | prints the live layout (see [`report_layout`](#report_layout)) |
| `events` | | prints a line whenever the layout or focus changes (see [Events](#events)) |

Without `open_beside`, the daemon runs `open`, then `place_beside` once the
terminal has printed its id and attached.

## Variables

Each is `<NAME>_` and the name below.

| Variable | Format | Meaning |
|---|---|---|
| `CAPABILITY` | e.g. `open_beside` | the running capability |
| `PROTOCOL` | integer | the table's agreed number |
| `EXE` | path | the absolute path of the daemon's own binary, symlinks resolved, as it was when the daemon started: what a [built-in command](#built-in-commands) runs. Where it can't be found, a command naming `{exe}` can't start |
| `ATTACH` | one string | the attach words joined by spaces, each in single quotes unless it holds only `[A-Za-z0-9_@%+=:,./-]`; `eval "set -- $<NAME>_ATTACH"` gets them back |
| `ATTACH_JSON` | compact JSON array | the same words |
| `TITLE` | e.g. `<name>-k3j9x2qpa8` | the pane title |
| `PANE` | e.g. `12-k3j9x2qpa8` | the pane id the attach command names |
| `TERMINAL` | as an open or `find` printed it | the terminal acted on |
| `ORIGIN` | terminal id | the origin pane's terminal (for `open_float`, the current pane's); for `resize`, the terminal across the split |
| `DIRECTION` | `left`, `right`, `up`, `down` | a split: which side of `ORIGIN` the terminal goes or is on; `focus_direction`: where focus moves |
| `SIZE` | integer, cells | the terminal's size along the split |
| `RATIO` | e.g. `0.5`, `0.3333` | the terminal's share of the room it splits with `ORIGIN`: at most 4 decimals, a `.`, no exponent |
| `COLS`, `ROWS` | integer, cells | `open`, `open_beside`: a guess at the new terminal's size, its share beside its origin pane; `open_tab_page`: the origin's layout area; `open_float`: the float group's size |
| `X`, `Y` | integer, may be negative | the float group's top-left, in cells from the top-left of `ORIGIN`'s content: its `rect`'s top-left, as `report_layout` gives it, moved right and down by its `inset`'s left and top |
| `ORIGIN_COLS`, `ORIGIN_ROWS` | integer, cells | `ORIGIN`'s size |
| `AREA_BOUNDS` | `x,y,w,h`, each as `RATIO` | the float as fractions of `ORIGIN`'s layout area; unset outside a live layout |
| `COUNT` | integer, 1–20 | `focus_direction`'s steps |
| `PID` | integer | the attaching helper's process id |
| `TTY` | path | the attaching terminal's tty; empty where it has none |
| `ENV_<VAR>` | raw bytes | the attaching terminal's value of `VAR`, one of `find_vars`; unset where it has none. A variable only, never a placeholder |
