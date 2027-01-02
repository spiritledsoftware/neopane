-- neopane in Neovim: every window except one hidden anchor per tab page is
-- external, shown in its own Rex pane. Run once with nvim_exec_lua(tool,
-- tool_title, chan, cols, rows), `tool` the tool's name and `tool_title`
-- it capitalised; returns { first window, its anchor }.
local tool, tool_title, chan, cols, rows = ...
local api = vim.api
local M = {}
_G[tool] = M

-- tells the daemon: the note `<tool>_<method>`. Dropped once its channel is
-- gone, as Neovim exits: an error then waits at a prompt no one answers, and
-- Neovim never exits.
local function note(method, ...)
  pcall(vim.rpcnotify, chan, tool .. '_' .. method, ...)
end

-- tab page -> anchor window
local anchors = {}
-- the window last reported as current
local last
-- the window last entered, known at once, while `last` waits for the report
local entered
-- the buffer a window a pane could show showed last, for a new window
-- once none is left
local last_buf
-- tab page with a place of its own -> { back = the window current before
-- it }: one made after setup, or one Neovim started with, as `-p` and a
-- session open them, from when it first became current. Its windows show in
-- a tab page area, or whole in the pane it opened in, and it closes with the
-- last.
-- The record also holds its window layout, as the daemon is told of it, and
-- how many of its windows are being reopened (`reopening`).
local floating = {}
-- the tab pages Neovim started with that haven't been current yet, but the
-- first: tab page -> true
local unvisited = {}
-- a tab page without a tab page area -> its window layout, as the daemon is
-- told of it: the daemon decides which tab pages it places
local layouts = {}
-- window -> the tab page it belongs to: the one it was made in, or its
-- origin's for a split. External windows follow the current tab page, so
-- that's the only way to tell whose they are.
local home = {}
-- float -> the tab page it opened in, once it has been carried out of it
-- (see `M.carry`)
local float_home = {}
-- tab page -> its own window focused last, which names its tabline label
local focused = {}
-- closing a window because its pane went away
local closing_ours = false
-- the tab page closing, with every window in it
local closing_tab
local group = api.nvim_create_augroup(tool, {})

local function is_anchor(win)
  for _, a in pairs(anchors) do
    if a == win then return true end
  end
  return false
end

local function anchor_of(tab)
  local a = anchors[tab]
  if a and api.nvim_win_is_valid(a) then return a end
  anchors[tab] = nil
end

-- a window a pane shows: external, or ordinary and not an anchor
local function shown(win)
  if not api.nvim_win_is_valid(win) or is_anchor(win) then return false end
  local c = api.nvim_win_get_config(win)
  return c.external or c.relative == ''
end

-- The tab page `win` belongs to, for the tabline: its home tab page; for a
-- float on a window, that window's; for another ordinary float, the one it
-- floats in. Nil for an external window with no home.
local function tab_of(win)
  local c = api.nvim_win_get_config(win)
  if c.external then return home[win] end
  if c.relative == 'win' and c.win and api.nvim_win_is_valid(c.win) then return tab_of(c.win) end
  if c.relative ~= '' then return float_home[win] or api.nvim_win_get_tabpage(win) end
  return home[win] or api.nvim_win_get_tabpage(win)
end

-- The tab page whose tabline label counts `win`, as `tab_of` says. Nil for an
-- anchor, and a window that takes no focus or is hidden.
local function counts_for(win)
  if not api.nvim_win_is_valid(win) or is_anchor(win) then return end
  local c = api.nvim_win_get_config(win)
  if c.focusable == false or c.hide then return end
  return tab_of(win)
end

-- `win` took focus: it names its tab page's label from now on. Not while a
-- tab page closes, which passes focus through each of its windows, other tab
-- pages' that followed into it too.
local function note_focus(win)
  local tab = not closing_tab and counts_for(win)
  if tab then focused[tab] = win end
end

-- Tab page `tab`'s own window focused last, if `keep` keeps it, else the
-- first of `wins`, its own windows in Neovim's order, that a pane shows.
local function own_focused(tab, wins, keep)
  local f = focused[tab]
  if f and api.nvim_win_is_valid(f) and keep(f) and counts_for(f) == tab then return f end
  for _, win in ipairs(wins) do
    if shown(win) then return win end
  end
end

-- a window of tab page `tab`'s own, its label counting it or not; not an anchor
local function any_own(tab)
  for _, win in ipairs(api.nvim_list_wins()) do
    if not is_anchor(win) and tab_of(win) == tab then return win end
  end
end

-- Each tab page's own windows: tab page -> { wins = the windows its label
-- counts, in Neovim's order, label = the one it names }. That's its own
-- window focused last, else its first shown one, else any of its own, else
-- the first Neovim keeps in it. Not the one Neovim remembers for it: that
-- may be an external window sitting in another tab page, and
-- nvim_tabpage_get_win() ends Neovim then (0.12.6).
local function own_windows()
  local by_tab = {}
  for _, tab in ipairs(api.nvim_list_tabpages()) do by_tab[tab] = { wins = {} } end
  for _, win in ipairs(api.nvim_list_wins()) do
    local mine = by_tab[counts_for(win) or 0]
    if mine then mine.wins[#mine.wins + 1] = win end
  end
  for tab, mine in pairs(by_tab) do
    mine.label = own_focused(tab, mine.wins, counts_for) or any_own(tab) or api.nvim_tabpage_list_wins(tab)[1]
  end
  return by_tab
end

local function others_shown(win)
  for _, w in ipairs(api.nvim_list_wins()) do
    if w ~= win and shown(w) then return true end
  end
  return false
end

local making_anchor = false

-- an anchor's own buffer: a scratch one, wiped once another replaces it
local function anchor_buf()
  local buf = api.nvim_create_buf(false, true)
  vim.bo[buf].bufhidden = 'wipe'
  vim.b[buf][tool .. '_anchor'] = true
  return buf
end

-- window -> its pane: `w` x `h`, the rows and columns, statusline included.
-- Layout plugins move windows back into Neovim's layout (see `restore`), so
-- it also has `fight`: `restored`, when we put it back (ms), `off_until`,
-- until when we leave it alone, and `off_for`, how long that was the last time.
local panes = {}
-- window -> { w, h }, statusline included: the size Neovim gave it itself, as
-- last told the daemon, until the daemon sizes it again
local reported_sizes = {}
-- window -> { w, h }: the size Neovim gave a window not yet external as
-- windows split or the screen changed. Another size when it's adopted is one
-- Neovim gave it as asked, as `:split | resize 8` does, and is told.
local laid_sizes = {}
-- when the user last typed, or a pane was resized (ms)
local last_activity = 0
-- statusline formats we've set, to tell them from ones the user set
local ours = {}
-- laststatus=3 was set, and is 2 while neopane runs: every pane shows the one
-- statusline a global one would, the current window's
local mirroring = false
-- window -> { text = the current window's statusline we last gave it, own = what
-- it showed before }
local copied = {}
-- float -> the local statusline it had before we hid it while mirroring
local hidden_stl = {}

local function now_ms()
  return vim.uv.hrtime() / 1e6
end

-- the window's pane, made if need be
local function pane_of(win)
  panes[win] = panes[win] or { fight = { restored = {}, off_until = 0, off_for = 0 } }
  return panes[win]
end

-- we've stopped putting `win` back in its pane for a while
local function waiting(win)
  local p = panes[win]
  return p ~= nil and now_ms() < p.fight.off_until
end

-- edgy.nvim lays windows out again on every resize, and its animation never
-- settles with external windows. It leaves ones marked like this alone.
local function keep_edgy_out(win)
  vim.w[win].edgy_disable = true
end

local function local_stl(win)
  return api.nvim_get_option_value('statusline', { win = win, scope = 'local' })
end

local function set_local_stl(win, stl)
  api.nvim_set_option_value('statusline', stl, { win = win, scope = 'local' })
end

local function has_statusline(win)
  return vim.go.laststatus ~= 0 and local_stl(win) ~= ''
end

-- What a global statusline shows in `win`: the current window's own, which
-- lualine's globalstatus keeps up to date. Nil if that's `win` itself, or the
-- current window isn't a pane (a float, say) or has none: `win` keeps what it
-- shows.
local function global_line(win)
  local cur = api.nvim_get_current_win()
  if cur == win or not shown(cur) then return end
  local stl = local_stl(cur)
  if stl ~= '' then return stl end
end

-- Gives external `win` a local statusline, as they only show those: the global
-- one, or the current window's while mirroring.
local function give_statusline(win)
  local cur = local_stl(win)
  local line = mirroring and global_line(win)
  if line then
    if cur ~= line then set_local_stl(win, line) end
    local c = copied[win]
    copied[win] = { text = line, own = (c and c.text == cur) and c.own or cur }
    return
  end
  local c = copied[win]
  if c and c.text == cur and win == api.nvim_get_current_win() then
    -- the copy of another window's statusline isn't the current window's
    cur = c.own
    set_local_stl(win, cur)
    copied[win] = nil
  end
  if cur ~= '' and (mirroring or not ours[cur]) then return end
  local want = vim.go.laststatus == 0 and '' or vim.go.statusline
  if want ~= '' then ours[want] = true end
  if cur ~= want then set_local_stl(win, want) end
end

-- Each pane's statusline is its own again: what it showed before a copy.
-- Each float's we hid, too, unless it was set since.
local function stop_mirroring()
  mirroring = false
  for win, c in pairs(copied) do
    if api.nvim_win_is_valid(win) and local_stl(win) == c.text then set_local_stl(win, c.own) end
  end
  copied = {}
  for win, stl in pairs(hidden_stl) do
    if api.nvim_win_is_valid(win) and local_stl(win) == '' then set_local_stl(win, stl) end
  end
  hidden_stl = {}
end

-- the text's height: what's left of the pane after the statusline, if it has
-- one
local function text_height(win, h)
  return math.max(h - (has_statusline(win) and 1 or 0), 1)
end

-- hl_attr_define's names for what nvim_get_hl tells of a highlight
local attr_names = {
  fg = 'foreground', bg = 'background', sp = 'special', blend = 'blend',
  bold = 'bold', italic = 'italic', reverse = 'reverse', strikethrough = 'strikethrough',
  underline = 'underline', undercurl = 'undercurl', underdouble = 'underdouble',
  underdotted = 'underdotted', underdashed = 'underdashed', altfont = 'altfont',
  dim = 'dim', blink = 'blink', conceal = 'conceal', overline = 'overline',
}

-- what a group with `nocombine` keeps of the groups under it
local colors = { foreground = true, background = true, special = true, blend = true }

-- The highlight groups `names` make, lowest first, combined as a statusline
-- combines them, in hl_attr_define's terms. A group with `nocombine` replaces
-- the flags under it, bold and the like, but not the colours it sets none of.
local function combined_hl(names)
  local a = vim.empty_dict()
  for _, name in ipairs(names) do
    local hl = api.nvim_get_hl(0, { name = name, link = false })
    if hl.nocombine then
      for k in pairs(a) do
        if not colors[k] then a[k] = nil end
      end
    end
    for k, v in pairs(hl) do
      if attr_names[k] then a[attr_names[k]] = v end
    end
  end
  return a
end

-- What fills the rest of `win`'s statusline: 'fillchars' "stl", or "stlnc"
-- for a window not current
local function stl_fill(win, current)
  local fcs = api.nvim_get_option_value('fillchars', { win = win })
  return fcs:match('%f[%w]' .. (current and 'stl' or 'stlnc') .. ':([^,]+)') or ' '
end

-- The statuslines Neovim would draw windows `wins`, which at 'laststatus' 0
-- it draws none for and the daemon does (ADR 0009). Returns { attrs, lines }:
-- `attrs` the highlights, in hl_attr_define's terms, and each line { win,
-- cells }, its cells { text, its highlight's index in `attrs` from 0 } as
-- many as the window is wide, "" the right half of a wide character. As
-- Neovim draws them, the text is made printable, and the highlight in effect
-- at its end fills the rest.
function M.statuslines(wins)
  local attrs, ids = {}, {}
  local function id_of(names)
    local key = table.concat(names, ',')
    if not ids[key] then
      attrs[#attrs + 1] = combined_hl(names)
      ids[key] = #attrs - 1
    end
    return ids[key]
  end
  local cur = api.nvim_get_current_win()
  local lines = {}
  for _, win in ipairs(wins) do
    if api.nvim_win_is_valid(win) then
      local w = api.nvim_win_get_width(win)
      local base = id_of({ win == cur and 'StatusLine' or 'StatusLineNC' })
      local fmt = api.nvim_get_option_value('statusline', { win = win })
      if fmt == '' then fmt = api.nvim_get_option_info2('statusline', {}).default end
      local ok, st = pcall(api.nvim_eval_statusline, fmt, { winid = win, maxwidth = w, highlights = true })
      if not ok then st = { str = '', highlights = {} } end
      local cells, hl = {}, base
      -- the text from byte `from` to `to` in highlight `hl`, printable
      local function put(from, to)
        for _, ch in ipairs(vim.fn.split(vim.fn.strtrans(st.str:sub(from + 1, to)), '\\zs')) do
          local cw = api.nvim_strwidth(ch)
          if cw > 0 and #cells + cw <= w then
            cells[#cells + 1] = { ch, hl }
            if cw == 2 then cells[#cells + 1] = { '', hl } end
          end
        end
      end
      local at = 0
      for _, h in ipairs(st.highlights) do
        if h.start > at then
          put(at, h.start)
          at = h.start
        end
        hl = id_of(h.groups or { h.group })
      end
      put(at, #st.str)
      local fill = { stl_fill(win, win == cur), hl }
      while #cells < w do cells[#cells + 1] = fill end
      lines[#lines + 1] = { win, cells }
    end
  end
  return { attrs, lines }
end

-- At 'laststatus' 0 Neovim redraws nothing when a statusline only the daemon
-- draws changes: it's told, and asks for them again. A clock in one waits
-- for the next redraw.
local function note_statuslines()
  if vim.go.laststatus == 0 then note('statuslines') end
end
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'statusline', 'fillchars', 'laststatus', 'modified' },
  callback = note_statuslines,
})
api.nvim_create_autocmd({ 'WinEnter', 'BufEnter', 'ModeChanged' }, {
  group = group,
  callback = note_statuslines,
})
-- Neovim 0.12; 0.13 removed BufModifiedSet and fires OptionSet for 'modified'.
pcall(api.nvim_create_autocmd, 'BufModifiedSet', {
  group = group,
  callback = note_statuslines,
})

local refresh_layout

--- Sizes external `win` to fill `w` x `h`, statusline included. A size
--- Neovim gave it since its tab page's layout was told is told first: the
--- fit may be for an older size of its pane, landing after Neovim resized
--- the window again, and would put it back before it was told.
function M.size(win, w, h)
  if not shown(win) then return end
  local p = pane_of(win)
  local tab = p.w and tab_of(win)
  if tab then refresh_layout(tab) end
  -- a pane the user resized is no fight
  if p.w ~= w or p.h ~= h then last_activity = now_ms() end
  -- remembered while we wait, for when the window goes back in its pane
  p.w, p.h, p.neovim_gave = w, h, nil
  reported_sizes[win] = nil
  if waiting(win) then return end
  give_statusline(win)
  local th = text_height(win, h)
  -- every resize redraws the window
  if api.nvim_win_get_width(win) == w and api.nvim_win_get_height(win) == th then return end
  api.nvim_win_set_config(win, { width = w, height = th })
end

local function refit()
  for win, p in pairs(panes) do
    if api.nvim_win_is_valid(win) then M.size(win, p.w, p.h) else panes[win] = nil end
  end
end

-- Fits the windows to their panes again, once however many statuslines change
-- meanwhile: refit's own writes fire OptionSet too.
local refit_pending = false
local function request_refit()
  if refit_pending then return end
  refit_pending = true
  vim.schedule(function()
    local ok, err = pcall(refit)
    refit_pending = false
    if not ok then error(err, 0) end
  end)
end

-- Most nodes a layout can have for the daemon to read, a row, a column or a
-- window each. The same as `Layout::MAX_NODES` in windows.rs.
local MAX_LAYOUT_NODES = 63

-- A tab page's `layout`: nested windows { win, w, h } and rows and
-- columns { dir, kids, w, h }, in cells. Once a window is external it's out
-- of winlayout(), so the layout is kept here, and told to the daemon as it
-- changes. `told` is what it last heard, flattened.

-- the width and height of a row or column `dir` of `kids`
local function extent(dir, kids)
  local w, h = 0, 0
  for _, kid in ipairs(kids) do
    if dir == 'row' then
      w, h = w + kid.w, math.max(h, kid.h)
    else
      w, h = math.max(w, kid.w), h + kid.h
    end
  end
  return w, h
end

-- Scales `node` to `w` x `h`, keeping the shares of what's in it. Every kid
-- keeps a cell, so a row of many in one column gets wider than `w`.
local function fit_node(node, w, h)
  local old_w, old_h = math.max(node.w, 1), math.max(node.h, 1)
  node.w, node.h = w, h
  if not node.kids then return end
  local row = node.dir == 'row'
  local total, old_total = row and w or h, row and old_w or old_h
  local used = 0
  for i, kid in ipairs(node.kids) do
    local size = i == #node.kids and total - used or math.floor((row and kid.w or kid.h) * total / old_total + 0.5)
    size = math.max(size, 1)
    used = used + size
    if row then fit_node(kid, size, h) else fit_node(kid, w, size) end
  end
  node.w, node.h = extent(node.dir, node.kids)
end

-- `node` of an earlier layout without the windows in `drop` and any gone
local function prune(node, tab, drop)
  if not node.kids then
    if not drop[node.win] and shown(node.win) and home[node.win] == tab then return node end
    return
  end
  local kids = {}
  for _, kid in ipairs(node.kids) do
    kid = prune(kid, tab, drop)
    if kid then kids[#kids + 1] = kid end
  end
  if #kids <= 1 then return kids[1] end
  node.kids = kids
  node.w, node.h = extent(node.dir, kids)
  return node
end

-- The width and the height Neovim gave external `win`, not us fitting it to
-- its pane: each nil where it's the pane's. Once Neovim gave it one since
-- its pane's size was last set, noted in `p.neovim_gave`, any other is
-- Neovim's too, its pane's own included: the pane may not have followed the
-- first yet.
local function sized_by_neovim(win)
  local p = panes[win]
  -- one waiting to be put back isn't fitted to its pane, whatever size it has
  if not p or not p.w or waiting(win) then return end
  local w, h = api.nvim_win_get_width(win), api.nvim_win_get_height(win)
  local gave = p.neovim_gave or {}
  local by_w = w ~= p.w or (gave.w ~= nil and w ~= gave.w)
  -- the pane's rows are the text and a statusline, which may come or go
  local by_h = math.abs(h - text_height(win, p.h)) > 1 or (gave.h ~= nil and h ~= gave.h)
  w, h = by_w and w or nil, by_h and h or nil
  p.neovim_gave = { w = w or gave.w, h = h or gave.h }
  return w, h
end

-- Resizing as Neovim resizes a window of a split: frame_setwidth,
-- frame_setheight, frame_new_width and frame_new_height in its window.c. It
-- counts a frame's cells with the separator right of each window, but at the
-- right edge, and the statusline below it; ours are the windows' alone, so
-- they're added here. `dir` is 'row' for widths, 'col' for heights. Returns
-- `set`, which gives the window at the end of `chain`, the nodes from `root`
-- down, `size` cells along `dir`. 'winfixwidth' and 'winfixheight' aren't
-- modelled: a window with them gives and takes cells as any other.
local function resizer(root)
  -- node -> { right, bottom }: at the right edge, at the bottom
  local edges = {}
  local function mark(node, right, bottom)
    edges[node] = { right, bottom }
    for i, kid in ipairs(node.kids or {}) do
      local last = i == #node.kids
      mark(kid, right and (node.dir ~= 'row' or last), bottom and (node.dir ~= 'col' or last))
    end
  end
  mark(root, true, true)

  local function least(dir)
    return math.max(dir == 'row' and vim.go.winminwidth or vim.go.winminheight, 1)
  end
  -- the cells of a window's frame along `dir` that aren't the window's
  local function extra(node, dir)
    if dir == 'row' then return edges[node][1] and 0 or 1 end
    local ls = vim.go.laststatus
    return (edges[node][2] and (ls == 0 or ls == 3)) and 0 or 1
  end
  -- a frame's cells along `dir`, and the fewest it can have
  local function size(node, dir)
    if not node.kids then return (dir == 'row' and node.w or node.h) + extra(node, dir) end
    local n = 0
    for _, kid in ipairs(node.kids) do
      n = node.dir == dir and n + size(kid, dir) or math.max(n, size(kid, dir))
    end
    return n
  end
  local function min(node, dir)
    if not node.kids then return least(dir) + extra(node, dir) end
    local n = 0
    for _, kid in ipairs(node.kids) do
      n = node.dir == dir and n + min(kid, dir) or math.max(n, min(kid, dir))
    end
    return n
  end

  -- frame_new_width and frame_new_height: `node` gets `cells`, the last of
  -- a row or column first, then those before it
  local function new(node, dir, cells)
    if not node.kids then
      local n = math.max(cells - extra(node, dir), 1)
      if dir == 'row' then node.w = n else node.h = n end
      return
    end
    if node.dir ~= dir then
      for _, kid in ipairs(node.kids) do new(kid, dir, cells) end
    else
      local more = cells - size(node, dir)
      local i = #node.kids
      if more > 0 then new(node.kids[i], dir, size(node.kids[i], dir) + more) end
      while more < 0 and i >= 1 do
        local kid = node.kids[i]
        local old = size(kid, dir)
        new(kid, dir, math.max(old + more, min(kid, dir)))
        more = more + old - size(kid, dir)
        i = i - 1
      end
    end
    node.w, node.h = extent(node.dir, node.kids)
  end

  -- frame_setwidth and frame_setheight: node `at` of `chain` gets `cells`,
  -- from the frames after it in its row or column, then those before it;
  -- across one, the whole of it does
  local function set(chain, at, dir, cells)
    local node = chain[at]
    if at == 1 or size(node, dir) == cells then return end
    local parent = chain[at - 1]
    if parent.dir ~= dir then return set(chain, at - 1, dir, math.max(cells, min(parent, dir))) end
    local i
    for k, kid in ipairs(parent.kids) do
      if kid == node then i = k end
    end
    local room
    for run = 1, 2 do
      room = 0
      for _, kid in ipairs(parent.kids) do
        room = room + size(kid, dir) - (kid == node and 0 or min(kid, dir))
      end
      if cells <= room then break end
      if run == 2 then
        cells = room
        break
      end
      -- not enough room: make the row or column holding it bigger first
      set(chain, at - 1, dir, cells + min(parent, dir) - least(dir) - 1)
    end
    local take = cells - size(node, dir)
    new(node, dir, cells)
    for _, step in ipairs({ 1, -1 }) do
      local k = i + step
      while parent.kids[k] and take ~= 0 do
        local kid = parent.kids[k]
        local has, fewest = size(kid, dir), min(kid, dir)
        if has - take < fewest then
          take = take - (has - fewest)
          new(kid, dir, fewest)
        else
          new(kid, dir, has - take)
          take = 0
        end
        k = k + step
      end
    end
    parent.w, parent.h = extent(parent.dir, parent.kids)
  end

  return function(chain, dir, cells)
    local win = chain[#chain]
    set(chain, #chain, dir, cells + extra(win, dir))
    for at = #chain - 1, 1, -1 do
      chain[at].w, chain[at].h = extent(chain[at].dir, chain[at].kids)
    end
  end
end

-- Takes the sizes Neovim gave the external windows in `node` since, as
-- Neovim would have resized them were they in its layout (see `resizer`).
-- `chain` holds the nodes from the root of the layout down to `node`.
local function take_sizes(node, chain, set)
  chain = chain or { node }
  set = set or resizer(node)
  if not node.kids then
    if not api.nvim_win_get_config(node.win).external then return end
    -- only along the sizes Neovim gave: the other may be a pane's that differs
    local w, h = sized_by_neovim(node.win)
    if #chain == 1 then
      node.w, node.h = w or node.w, h or node.h
      return
    end
    if w and w ~= node.w then set(chain, 'row', w) end
    if h and h ~= node.h then set(chain, 'col', h) end
    return
  end
  for _, kid in ipairs(node.kids) do
    chain[#chain + 1] = kid
    take_sizes(kid, chain, set)
    chain[#chain] = nil
  end
  node.w, node.h = extent(node.dir, node.kids)
end

-- `node` of winlayout() as one of ours. The anchor stands for the windows
-- already external, which are `external`.
local function layout_from_winlayout(node, anchor, external)
  if node[1] == 'leaf' then
    local win = node[2]
    local w, h = api.nvim_win_get_width(win), api.nvim_win_get_height(win)
    if win ~= anchor then return { win = win, w = w, h = h } end
    if external then fit_node(external, w, h) end
    return external
  end
  local kids = {}
  for _, child in ipairs(node[2]) do
    local kid = layout_from_winlayout(child, anchor, external)
    if kid and kid.dir == node[1] then
      vim.list_extend(kids, kid.kids)
    elseif kid then
      kids[#kids + 1] = kid
    end
  end
  if #kids <= 1 then return kids[1] end
  local w, h = extent(node[1], kids)
  return { dir = node[1], kids = kids, w = w, h = h }
end

-- the windows in winlayout() `node`, added to `set`
local function winlayout_windows(node, set)
  if node[1] == 'leaf' then
    set[node[2]] = true
  else
    for _, kid in ipairs(node[2]) do winlayout_windows(kid, set) end
  end
  return set
end

-- the windows in one of our layouts, added to `set`
local function layout_windows(node, set)
  if node.kids then
    for _, kid in ipairs(node.kids) do layout_windows(kid, set) end
  else
    set[node.win] = true
  end
  return set
end

-- puts window `new` where `old` is in one of our layouts, `node`
local function swap_win(node, old, new)
  if node.win == old then node.win = new end
  for _, kid in ipairs(node.kids or {}) do swap_win(kid, old, new) end
end

-- node kind (0 window, 1 row, 2 column), then its window or kid count, its
-- width and height, then its kids
local function flatten(node, out)
  if node.kids then
    vim.list_extend(out, { node.dir == 'row' and 1 or 2, #node.kids, node.w, node.h })
    for _, kid in ipairs(node.kids) do flatten(kid, out) end
  else
    vim.list_extend(out, { 0, node.win, node.w, node.h })
  end
  return out
end

-- The record holding tab page `tab`'s layout: its floating one, else one of
-- its own while it's open.
local function layout_record(tab)
  if floating[tab] then return floating[tab] end
  if not api.nvim_tabpage_is_valid(tab) then return nil end
  layouts[tab] = layouts[tab] or {}
  return layouts[tab]
end

-- Takes tab page `tab`'s layout from winlayout(), while its windows aren't
-- external, and from what it was and the sizes Neovim has since given
-- external ones; tells the daemon if it changed. Not while any of its windows
-- is being reopened.
function refresh_layout(tab)
  local t = layout_record(tab)
  if not t or (t.reopening or 0) > 0 or not api.nvim_tabpage_is_valid(tab) then return end
  local anchor = anchor_of(tab)
  local node = vim.fn.winlayout(api.nvim_tabpage_get_number(tab))
  local ordinary = winlayout_windows(node, {})
  ordinary[anchor or 0] = nil
  local earlier = t.layout
  local known = earlier and layout_windows(earlier, {}) or {}
  local any_new = false
  for win in pairs(ordinary) do any_new = any_new or not known[win] end
  local latest
  if earlier and anchor and not any_new then
    -- making windows external moves the others about, so their sizes in
    -- winlayout() aren't the ones they were given
    latest = prune(earlier, tab, {})
    if latest then take_sizes(latest) end
  else
    -- without an anchor, nothing is external: winlayout() has it all
    earlier = anchor and earlier and prune(earlier, tab, ordinary)
    if earlier then take_sizes(earlier) end
    latest = layout_from_winlayout(node, anchor, earlier or nil)
  end
  t.layout = latest
  local flat = latest and flatten(latest, {}) or {}
  -- more than the daemon reads: it's told there's none, and places nothing
  if #flat > 4 * MAX_LAYOUT_NODES then flat = {} end
  local key = table.concat(flat, ',')
  if t.told == key or (t.told == nil and #flat == 0) then return end
  t.told = key
  note('layout', tab, flat)
end

-- after the command that changed it, which may change it more
local function schedule_layout(tab)
  local t = layout_record(tab)
  if not t or t.pending then return end
  t.pending = true
  vim.schedule(function()
    t.pending = false
    if layout_record(tab) == t then refresh_layout(tab) end
  end)
end

-- The sizes of the windows not yet external, after Neovim has laid them out
-- again: for a new window, a new screen size, or one made external.
local function note_laid_sizes()
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    if shown(win) and not api.nvim_win_get_config(win).external then
      laid_sizes[win] = { api.nvim_win_get_width(win), api.nvim_win_get_height(win) }
    end
  end
end

--- Makes ordinary `win` external at `w` x `h`, giving its tab page an anchor first.
function M.adopt(win, w, h)
  if not shown(win) or waiting(win) or api.nvim_win_get_config(win).external then return end
  local was = laid_sizes[win]
  laid_sizes[win] = nil
  local cols, rows = 0, 0
  if was then
    local now = { api.nvim_win_get_width(win), api.nvim_win_get_height(win) }
    if now[1] ~= was[1] then cols = now[1] end
    if now[2] ~= was[2] then rows = now[2] end
  end
  keep_edgy_out(win)
  local tab = api.nvim_win_get_tabpage(win)
  -- before it leaves winlayout()
  refresh_layout(tab)
  if not anchor_of(tab) then
    making_anchor = true
    anchors[tab] = api.nvim_open_win(anchor_buf(), false, { split = 'left', win = win })
    making_anchor = false
  end
  give_statusline(win)
  api.nvim_win_set_config(win, { external = true, width = w, height = text_height(win, h) })
  local p = pane_of(win)
  p.w, p.h, p.neovim_gave = w, h, nil
  if cols ~= 0 or rows ~= 0 then
    if rows ~= 0 then rows = rows + (has_statusline(win) and 1 or 0) end
    note('resized', win, cols, rows)
  end
  -- the windows left in the layout took its place: no size asked of them
  note_laid_sizes()
end

api.nvim_create_autocmd({ 'WinNew', 'VimResized' }, { group = group, callback = note_laid_sizes })
-- options that take or give rows of the screen
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'cmdheight', 'showtabline', 'laststatus' },
  callback = note_laid_sizes,
})
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev) laid_sizes[tonumber(ev.match)] = nil end,
})

-- Layout plugins such as edgy.nvim move windows back into Neovim's own
-- layout, as `wincmd J` does, on every resize. A window with a pane that has
-- been moved back is made external again.
--
-- A plugin that moves it back every time we put it in its pane would fight
-- us forever. That's `max_restores` restores within `fight_ms`, with nothing
-- typed and no pane resized since the first: then we leave the window alone
-- for a while, twice as long each time, and try again after. An error while
-- restoring waits `retry_ms`.
-- The README gives these numbers: 5 times in 2 seconds, then 2 s, 4 s, up to a minute.
local max_restores = 5
local fight_ms = 2000
local retry_ms = 500
local min_off_ms = 2000
local max_off_ms = 60000

local check_lost

-- `win` has a pane and isn't in it, and we aren't waiting to try again
local function is_lost(win)
  return shown(win) and not waiting(win) and not api.nvim_win_get_config(win).external
end

-- Looks again for lost windows once `p` has waited `delay` ms.
local function wait_for(p, delay)
  p.fight.off_until = now_ms() + delay
  local function again()
    -- the timer's clock can be a little behind ours
    local left = p.fight.off_until - now_ms()
    if left > 0 then return vim.defer_fn(again, math.ceil(left) + 1) end
    check_lost()
  end
  vim.defer_fn(again, delay + 10)
end

local function restore_one(win, p)
  local f = p.fight
  local now = now_ms()
  -- a fight is restores since the user last did anything
  local recent = vim.tbl_filter(function(t) return t > last_activity and now - t < fight_ms end, f.restored)
  local last = f.restored[#f.restored]
  if last and now - last > max_off_ms then f.off_for = 0 end
  if #recent >= max_restores then
    f.restored = {}
    f.off_for = math.min(math.max(f.off_for * 2, min_off_ms), max_off_ms)
    return wait_for(p, f.off_for)
  end
  table.insert(recent, now)
  f.restored = recent
  M.adopt(win, p.w, p.h)
end

local function restore()
  for win, p in pairs(panes) do
    if not api.nvim_win_is_valid(win) then
      panes[win] = nil
    elseif is_lost(win) and not pcall(restore_one, win, p) then
      wait_for(p, retry_ms)
    end
  end
end

local restore_queued = false
-- whenever Neovim waits for input: plugins move windows inside their own
-- autocommands, and often with 'eventignore' set. Schedules only when a
-- window is lost: SafeState fires again after every scheduled callback.
function check_lost()
  if restore_queued then return end
  for win in pairs(panes) do
    if is_lost(win) then
      restore_queued = true
      vim.schedule(function()
        restore_queued = false
        restore()
      end)
      return
    end
  end
end
api.nvim_create_autocmd({ 'SafeState', 'WinResized' }, { group = group, callback = check_lost })
-- keys the user typed, not ones a plugin runs with :normal or feedkeys
vim.on_key(function(_, typed)
  if typed ~= '' then last_activity = now_ms() end
end, api.nvim_create_namespace(tool))

--- Closes `win`, whose pane went away. Unsaved changes stay in its buffer.
function M.close(win)
  if not api.nvim_win_is_valid(win) then return end
  closing_ours = true
  pcall(api.nvim_win_close, win, true)
  closing_ours = false
  note_laid_sizes()
end

--- The windows a self-attached pane could take: the current window, then
--- each tab page's own in tab page order, each in window order. A flat list,
--- the current window first, never empty.
function M.windows()
  local by_tab = {}
  for _, win in ipairs(api.nvim_list_wins()) do
    if shown(win) then
      local tab = tab_of(win) or api.nvim_win_get_tabpage(win)
      by_tab[tab] = by_tab[tab] or {}
      table.insert(by_tab[tab], win)
    end
  end
  local out = { api.nvim_get_current_win() }
  for _, tab in ipairs(api.nvim_list_tabpages()) do
    for _, win in ipairs(by_tab[tab] or {}) do out[#out + 1] = win end
  end
  return out
end

--- A self-attached pane takes `win`, an unshown window, at `w` x `h`: it
--- becomes external and current, its home tab page too. Returns it, or 0 if
--- it's gone.
function M.show(win, w, h)
  if not shown(win) then return 0 end
  -- the terminal is its tab page's place: it never moves into a tab page area
  if home[win] then unvisited[home[win]] = nil end
  -- `win` and its home tab page become current, carried floats moving in
  M.go(win)
  if api.nvim_win_get_config(win).external then
    M.size(win, w, h)
  else
    M.adopt(win, w, h)
  end
  return win
end

api.nvim_create_autocmd({ 'BufEnter', 'WinEnter' }, {
  group = group,
  callback = function()
    if shown(api.nvim_get_current_win()) then last_buf = api.nvim_get_current_buf() end
  end,
})

--- A self-attached pane's new window, external at `w` x `h` and current, in
--- the current tab page: on `file`, if given, its cursor on `line`, else on
--- the buffer the current window shows, as :split opens it. Returns it.
function M.open(file, line, w, h)
  if file == vim.NIL then file = nil end
  if line == vim.NIL then line = nil end
  local cur = api.nvim_get_current_win()
  if not shown(cur) and last and shown(last) then cur = last end
  local buf = shown(cur) and api.nvim_win_get_buf(cur)
  -- none left: the buffer last shown, unless it was deleted since; unloaded,
  -- as 'nohidden' leaves it, it's loaded again
  if not buf and last_buf and api.nvim_buf_is_valid(last_buf) and vim.bo[last_buf].buflisted then
    buf = last_buf
  end
  buf = buf or api.nvim_create_buf(true, false)
  local view = shown(cur) and api.nvim_win_call(cur, vim.fn.winsaveview)
  -- made with no autocommands, so it's noted before one can flush a redraw
  -- that shows it: its pane is the one that asked. WinNew, then entering
  -- it, follow as they would have.
  local config = { external = true, width = w, height = math.max(h - 1, 1), noautocmd = true }
  local win = api.nvim_open_win(buf, false, config)
  note('opened', win)
  api.nvim_win_call(win, function() api.nvim_exec_autocmds('WinNew', { modeline = false }) end)
  api.nvim_set_current_win(win)
  keep_edgy_out(win)
  home[win] = api.nvim_get_current_tabpage()
  if file then
    local ok, err = pcall(vim.cmd.edit, { args = { file }, magic = { file = false } })
    if not ok then api.nvim_echo({ { tostring(err), 'ErrorMsg' } }, true, {}) end
    if line then
      local last_line = api.nvim_buf_line_count(api.nvim_win_get_buf(win))
      api.nvim_win_set_cursor(win, { math.min(line, last_line), 0 })
    end
  elseif view then
    vim.fn.winrestview(view)
  end
  M.size(win, w, h)
  return win
end

--- Fits the floats hanging from editor floats `tops` to `w` x `h` at `row`,
--- `col` on the screen, as their float group pane was resized to. `cur` is
--- where they are now: row, col, width, height. Returns whether it moved
--- anything.
function M.place_group(tops, row, col, w, h, cur)
  local set = {}
  for _, t in ipairs(tops) do set[t] = true end
  -- a snacks picker lays itself out again from its root box's size
  local ok, Snacks = pcall(require, 'snacks')
  if ok and type(Snacks) == 'table' and Snacks.picker then
    for _, p in ipairs(Snacks.picker.get() or {}) do
      local l = p.layout
      if l and l.root and set[l.root.win] then
        local o = l.opts.layout
        o.width, o.height, o.row, o.col = w, h, row, col
        l:update()
        return true
      end
    end
  end
  -- one float on its own grows by what its pane grew
  if #tops ~= 1 or not api.nvim_win_is_valid(tops[1]) then return false end
  local win = tops[1]
  local c = api.nvim_win_get_config(win)
  if c.relative ~= 'editor' then return false end
  api.nvim_win_set_config(win, {
    relative = 'editor',
    row = c.row + row - cur[1],
    col = c.col + col - cur[2],
    width = math.max(1, c.width + w - cur[3]),
    height = math.max(1, c.height + h - cur[4]),
  })
  return true
end

-- the layout node holding `win`: 'row' or 'col', and whether `win` is first
local function placement(win)
  local function find(node)
    if node[1] == 'leaf' then return end
    for i, c in ipairs(node[2]) do
      if c[1] == 'leaf' and c[2] == win then return node[1], i == 1 end
      local dir, first = find(c)
      if dir then return dir, first end
    end
  end
  return find(vim.fn.winlayout(api.nvim_tabpage_get_number(api.nvim_win_get_tabpage(win))))
end

-- before it's adopted, so its pane opens where Neovim put the window
api.nvim_create_autocmd('WinNew', {
  group = group,
  callback = function()
    if making_anchor then return end
    local win = api.nvim_get_current_win()
    local dir, first = placement(win)
    if not dir then
      -- the first window of a new tab page, as :tabnew, Neogit and Diffview
      -- open. External windows follow the current tab page, so it opens
      -- over them: its windows get a tab page area, or the pane of the
      -- window it opened from.
      local tab = api.nvim_win_get_tabpage(win)
      if api.nvim_win_get_config(win).relative == '' and not anchor_of(tab) then
        floating[tab] = floating[tab] or { back = last }
        home[win] = tab
        note('split', win, false, false, (last and shown(last)) and last or 0, tab)
        schedule_layout(tab)
      end
      return
    end
    -- split off the window current before, which :split makes the previous
    -- window. nvim_open_win doesn't, as Neogit opens its commit view, so `#`
    -- is then whatever was before that, maybe another tab page's external
    -- window. A split starts on its origin's buffer: if `#` doesn't show it,
    -- the window entered last does, or the one last current.
    local buf = api.nvim_win_get_buf(win)
    local function shows_buf(w)
      return w and w ~= win and shown(w) and api.nvim_win_get_buf(w) == buf
    end
    local from = vim.fn.win_getid(vim.fn.winnr('#'))
    if not shows_buf(from) then
      if shows_buf(entered) then
        from = entered
      elseif shows_buf(last) then
        from = last
      elseif from == win then
        from = 0
      end
      -- else `#` stays, though it isn't the origin: a split made from a
      -- window never entered, as nvim_open_win in nvim_win_call makes one
    end
    local tab = home[from] or api.nvim_win_get_tabpage(win)
    home[win] = tab
    -- Neovim doesn't keep the scroll when splitting an external window
    if shows_buf(from) then
      local view = api.nvim_win_call(from, vim.fn.winsaveview)
      vim.fn.winrestview(view)
    end
    note('split', win, dir == 'row', first, shown(from) and from or 0, floating[tab] and tab or 0)
    schedule_layout(tab)
  end,
})

-- The window a buffer opened in `tab`'s anchor goes to: the one last
-- current, if it's that tab page's, else the tab page's own focused last,
-- else its first shown. Never one 'winfixbuf' keeps on its buffer.
local function anchor_target(tab)
  local function takes(win)
    return shown(win) and tab_of(win) == tab and not vim.wo[win].winfixbuf
  end
  for _, win in ipairs({ last or 0, focused[tab] or 0 }) do
    if takes(win) then return win end
  end
  for _, win in ipairs(api.nvim_list_wins()) do
    if takes(win) then return win end
  end
end

-- Pickers that open a file in the last ordinary window that isn't showing
-- a file can pick an anchor, as snacks.nvim's does when the pane shows oil
-- or a dashboard: nothing would show it. Moves such a buffer, with its view,
-- to a pane of the tab page, the one the user was in if it can, and gives
-- the anchor a scratch buffer again. Focus, if on the anchor, goes with it.
-- Returns whether it moved one.
local function evict(tab)
  local a = anchor_of(tab)
  if not a then return false end
  local buf = api.nvim_win_get_buf(a)
  if vim.b[buf][tool .. '_anchor'] then return false end
  local to = anchor_target(tab)
  if not to then return false end
  local view = api.nvim_win_call(a, vim.fn.winsaveview)
  -- :buffer, as the picker meant to, keeps the jump list; :hide, so a
  -- modified buffer it replaces stays, hidden, even with 'nohidden'. If it
  -- fails anyway, as for a modified one 'bufhidden' would unload, the buffer
  -- stays where it is.
  if not pcall(api.nvim_win_call, to, function() vim.cmd('hide buffer ' .. buf) end) then return false end
  api.nvim_win_call(to, function() vim.fn.winrestview(view) end)
  -- only once the pane shows it: one with 'bufhidden' set would go, hidden
  api.nvim_win_set_buf(a, anchor_buf())
  if api.nvim_get_current_win() == a then api.nvim_set_current_win(to) end
  return true
end

local evict_pending = false
local function evict_all()
  evict_pending = false
  for tab in pairs(anchors) do evict(tab) end
end
-- after the command, which may still move the cursor in it
api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function()
    if making_anchor or evict_pending then return end
    evict_pending = true
    vim.schedule(evict_all)
  end,
})

-- The window of tab page `tab` to go to: its own a pane shows focused last,
-- else its first a pane shows.
local function own_window(tab)
  local mine = own_windows()[tab]
  return mine and own_focused(tab, mine.wins, shown)
end

-- the windows panes show, as the daemon last said; until it says, those
-- fitted to panes
local in_panes
-- The windows of each pane holding several tab pages, as the daemon last
-- said
local held_by_pane = {}

--- The panes holding several tab pages hold `panes` now, a list of windows
--- each.
function M.panes_hold(panes)
  held_by_pane = panes
end

-- window -> when it was last current, counted: reported current, or current
-- as its tab page was left, as Neovim keeps a tab page's last current window
local current_at, current_count = {}, 0
-- how often the closed windows' counts go
local prune_every = 256
local function was_current(win)
  current_count = current_count + 1
  current_at[win] = current_count
  -- now and then, the closed ones go; a window reopened takes its own on
  if current_count % prune_every == 0 then
    for w in pairs(current_at) do
      if not api.nvim_win_is_valid(w) then current_at[w] = nil end
    end
  end
end
api.nvim_create_autocmd('TabLeave', {
  group = group,
  callback = function()
    local win = api.nvim_get_current_win()
    if shown(win) then was_current(win) end
  end,
})

-- The windows of the pane holding `win`, if it holds several tab pages
local function pane_holding(win)
  for _, wins in ipairs(held_by_pane) do
    if vim.tbl_contains(wins, win) then return wins end
  end
end

-- Tab page `tab`'s window last current among `wins`, a pane's, if any
local function last_current_of(wins, tab)
  local to, at = nil, -1
  for _, w in ipairs(wins) do
    if shown(w) and tab_of(w) == tab and (current_at[w] or 0) > at then
      to, at = w, current_at[w] or 0
    end
  end
  return to
end

-- the window `M.go` made current, its tab page with it, since the last report
local went

-- a tab page was entered since the last report
local tab_entered = false
-- the windows last reported as current before `seen`, the last one: where
-- <C-w>p goes
local seen, previous
local function saw(win)
  if win ~= seen then previous, seen = seen, win end
end
api.nvim_create_autocmd('TabEnter', {
  group = group,
  callback = function() tab_entered = true end,
})

local pending = false
-- the window setup adopted under a float current as startup ended, until
-- it's told current
local under_float

-- `win`, a window a pane shows, is current: the daemon is told
local function tell_current(win)
  under_float = nil
  last = win
  was_current(win)
  last_buf = api.nvim_win_get_buf(win)
  saw(win)
  note('win', win)
end

local function report()
  pending = false
  local cur = api.nvim_get_current_win()
  local tab = api.nvim_get_current_tabpage()
  local entered = tab_entered
  tab_entered = false
  local chosen = went
  went = nil
  -- a buffer opened in an anchor: on to the pane it went to
  if is_anchor(cur) and evict(api.nvim_win_get_tabpage(cur)) then return end
  -- :tabnext, gt, a tabline click or a tab page closing went to the tab
  -- page's last current window, which may have closed, be another tab
  -- page's that only sat in it, or be in another pane: its last current in
  -- the current pane instead, if it has one there, else its own anywhere.
  -- One in the current pane, or in none yet, stays.
  if entered and cur ~= chosen then
    local stray = is_anchor(cur) or (shown(cur) and tab_of(cur) ~= tab)
    local here = last and pane_holding(last)
    local its = pane_holding(cur)
    local elsewhere = its ~= here and (its or (in_panes and in_panes[cur]))
    local to
    if here and (stray or elsewhere) then to = last_current_of(here, tab) end
    if not to and stray then to = own_window(tab) end
    if to and to ~= cur then
      api.nvim_set_current_win(to)
      return
    end
  end
  if is_anchor(cur) then
    -- never shown: move on the way <C-w>w or <C-w>W was going
    local wins = vim.tbl_filter(shown, api.nvim_tabpage_list_wins(0))
    if #wins == 0 then return end
    local prev = vim.fn.win_getid(vim.fn.winnr('#'))
    local to = (last and shown(last)) and last or wins[1]
    if prev == wins[#wins] then
      to = wins[1]
    elseif prev == wins[1] then
      to = wins[#wins]
    end
    api.nvim_set_current_win(to)
    return
  end
  -- a float shows in the pane it floats over, which stays focused, unless
  -- it's in a float group pane: the daemon decides
  if api.nvim_win_get_config(cur).relative ~= '' then
    -- as if it opened from the window setup adopted under it
    if under_float and api.nvim_win_is_valid(under_float) then tell_current(under_float) end
    under_float = nil
    saw(cur)
    note('float', cur)
    return
  end
  -- another tab page's window, made current inside Neovim, as a plugin's
  -- nvim_set_current_win does: its tab page comes along
  local mine = home[cur]
  if not entered and mine and mine ~= tab and api.nvim_tabpage_is_valid(mine) then
    M.go(cur)
    return
  end
  tell_current(cur)
end

-- after the command that moved, so :windo and friends report once
local function schedule_report()
  if pending then return end
  pending = true
  vim.schedule(report)
end

-- The screen floats of the float groups with float group panes, as the
-- daemon last said. Each, with the floats hanging from it, moves into
-- whichever tab page is current, so its pane never blanks, and still belongs
-- to the one it opened in (`float_home`): the tabline counts it there, it
-- closes with it, and goes back to it before the tab page it sits in closes.
-- Every other float stays in its tab page, hidden while that isn't current.
local carried = {}

-- The screen float `win` hangs from, through floats on floats, else
-- itself; and how many floats down from it `win` is.
local function float_root(win)
  local depth = 0
  local c = api.nvim_win_get_config(win)
  while depth < 50 and c.relative == 'win' and c.win and api.nvim_win_is_valid(c.win) do
    local up = api.nvim_win_get_config(c.win)
    if up.relative == '' then break end
    win, c, depth = c.win, up, depth + 1
  end
  return win, depth
end

-- The tab page float `f` belongs to, if it was carried out of it: its own
-- record, else that of the float it hangs from, so one opened on a carried
-- float away from home belongs where that does at once.
local function float_home_of(f)
  return float_home[f] or float_home[(float_root(f))]
end

-- The floats sitting in tab page `tab` (every tab page but it, with `others`)
-- that `pick(float, its root)` picks, the ones they hang from first.
local function floats_in(tab, others, pick)
  local found = {}
  for _, w in ipairs(api.nvim_list_wins()) do
    local c = api.nvim_win_get_config(w)
    if c.relative ~= '' and not c.external and (api.nvim_win_get_tabpage(w) == tab) ~= others then
      local root, depth = float_root(w)
      if pick(w, root) then found[#found + 1] = { w, depth } end
    end
  end
  table.sort(found, function(x, y) return x[2] < y[2] end)
  return vim.tbl_map(function(f) return f[1] end, found)
end

-- a window of tab page `tab` to name, to move floats into it
local function window_of(tab)
  local a = anchor_of(tab)
  if a then return a end
  for _, w in ipairs(api.nvim_tabpage_list_wins(tab)) do
    if api.nvim_win_get_config(w).relative == '' then return w end
  end
end

-- Moves `floats` into tab page `tab`, each where it floats, keeping its id.
-- One Neovim can't move stays where it is.
local function move_floats(floats, tab)
  local to = window_of(tab)
  if not to then return end
  for _, f in ipairs(floats) do
    local from = api.nvim_win_get_tabpage(f)
    if from ~= tab then
      local c = api.nvim_win_get_config(f)
      local moved = pcall(api.nvim_win_set_config, f, {
        relative = c.relative,
        win = c.relative == 'win' and c.win or to,
        anchor = c.anchor,
        row = c.row,
        col = c.col,
        bufpos = c.bufpos,
      })
      if moved then float_home[f] = float_home_of(f) or from end
    end
  end
end

-- the carried floats into the current tab page
local function bring_carried()
  if next(carried) == nil then return end
  local tab = api.nvim_get_current_tabpage()
  move_floats(floats_in(tab, true, function(_, root) return carried[root] end), tab)
end

--- `groups`, a list per float group with a float group pane, are their
--- screen floats. One that joined its group away from home, as a
--- telescope preview does, belongs where the group does.
function M.carry(groups)
  carried = {}
  for _, g in ipairs(groups) do
    local home
    for _, w in ipairs(g) do
      if api.nvim_win_is_valid(w) then
        carried[w] = true
        home = home or float_home_of(w)
      end
    end
    for _, w in ipairs(g) do
      if home and api.nvim_win_is_valid(w) and not float_home[w] and api.nvim_win_get_tabpage(w) ~= home then
        float_home[w] = home
      end
    end
  end
  bring_carried()
end

-- before anything is drawn
api.nvim_create_autocmd('TabEnter', { group = group, callback = bring_carried })

-- runs autocommand `a`, of `nvim_get_autocmds`, for buffer `buf`, as Neovim
-- would; one that runs once, or whose callback returns true, is deleted
local function run_autocmd(a, buf)
  if a.once then pcall(api.nvim_del_autocmd, a.id) end
  local ok, res = true, nil
  if type(a.callback) == 'function' then
    local ev = { id = a.id, event = a.event, group = a.group, match = '', buf = buf, file = '' }
    ok, res = pcall(a.callback, ev)
  elseif type(a.callback) == 'string' then
    ok, res = pcall(vim.fn[a.callback])
  elseif a.command and a.command ~= '' then
    ok, res = pcall(vim.cmd, a.command)
  end
  if not ok then
    api.nvim_echo({ { tostring(res), 'ErrorMsg' } }, true, {})
  elseif res == true and type(a.callback) == 'function' then
    pcall(api.nvim_del_autocmd, a.id)
  end
end

--- Runs the buffer-local VimResized autocommands of each of floats `wins`
--- again, with its window current: the screen grew back while another
--- window was current, and pickers such as Telescope's listen only on their
--- own buffers. Global ones, which Neovim ran, aren't.
function M.resized_again(wins)
  local done = {}
  for _, win in ipairs(wins) do
    local buf = api.nvim_win_is_valid(win) and api.nvim_win_get_buf(win)
    if buf and not done[buf] then
      done[buf] = true
      local acs = api.nvim_get_autocmds({ event = 'VimResized', buffer = buf })
      if #acs > 0 then
        api.nvim_win_call(win, function()
          for _, a in ipairs(acs) do run_autocmd(a, buf) end
        end)
      end
    end
  end
end

--- Makes `win` the current window, as when its pane is focused: its home
--- tab page first, if that isn't current, as `gt` would go there, so
--- TabLeave and TabEnter fire. A float stays where Neovim keeps it; one that
--- takes no focus, as a picker's box, stands for the float hanging from it
--- that does, its input.
function M.go(win)
  local c = api.nvim_win_is_valid(win) and api.nvim_win_get_config(win)
  if c and c.relative ~= '' and not c.external and c.focusable == false then
    local takes = floats_in(api.nvim_win_get_tabpage(win), false, function(f, root)
      return root == win and api.nvim_win_get_config(f).focusable ~= false
    end)
    win = takes[#takes] or win
  end
  local tab = home[win]
  if tab and tab ~= api.nvim_get_current_tabpage() and api.nvim_tabpage_is_valid(tab) and api.nvim_win_is_valid(win) then
    -- where it goes, though its tab page's last current window be elsewhere
    went = win
    api.nvim_set_current_tabpage(tab)
  end
  if api.nvim_win_is_valid(win) and api.nvim_get_current_win() ~= win then api.nvim_set_current_win(win) end
end

-- Tab page `closing` is closing: the floats of other tab pages that sit in
-- it go back to theirs first, as Neovim would close them with it. Neovim
-- allows no move in TabClosedPre (E1312), so it's done as the first of its
-- windows closes, before the rest of its floats do.
local function send_floats_home(closing, gone)
  local back = floats_in(closing, false, function(f)
    local h = float_home_of(f)
    return f ~= gone and h ~= nil and h ~= closing and api.nvim_tabpage_is_valid(h)
  end)
  for _, f in ipairs(back) do move_floats({ f }, float_home_of(f)) end
  -- a close that fails partway leaves them home: back they come
  if #back > 0 then vim.schedule(bring_carried) end
end

-- A window closing: first, if its tab page closes, the floats there that
-- belong elsewhere go home, but not this one, which closes as Neovim means
-- it to, as the current float does first as its tab page closes; then its
-- own record goes.
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev)
    local win = tonumber(ev.match)
    if closing_tab and api.nvim_tabpage_is_valid(closing_tab) then send_floats_home(closing_tab, win) end
    float_home[win] = nil
  end,
})
-- Closed: floats that belonged to it close too, wherever they sit
api.nvim_create_autocmd('TabClosed', {
  group = group,
  callback = function()
    for _, f in ipairs(api.nvim_list_wins()) do
      local h = float_home_of(f)
      if h and not api.nvim_tabpage_is_valid(h) then pcall(api.nvim_win_close, f, true) end
    end
    for f, h in pairs(float_home) do
      if not api.nvim_tabpage_is_valid(h) then float_home[f] = nil end
    end
  end,
})

--- Panes show the windows `wins` now.
function M.panes_show(wins)
  in_panes = {}
  for _, w in ipairs(wins) do in_panes[w] = true end
end

-- Where <C-w>w, <C-w>W and <C-w>p may go: a window a pane shows, or a float
-- that takes focus showing in the current tab page.
local function steps_to(win)
  if not api.nvim_win_is_valid(win) then return false end
  local c = api.nvim_win_get_config(win)
  if c.relative == '' or c.external then
    if in_panes then return in_panes[win] == true end
    return panes[win] ~= nil and not is_anchor(win)
  end
  return c.focusable ~= false and not c.hide and api.nvim_win_get_tabpage(win) == api.nvim_get_current_tabpage()
end

-- Where <C-w>w and <C-w>W go: on in Neovim's order of windows, but only
-- through those `steps_to` allows, so never onto an anchor; with a count, to
-- that one.
local function cycle(forward, count)
  local all = api.nvim_tabpage_list_wins(0)
  local to
  if count > 0 then
    local list = vim.tbl_filter(steps_to, all)
    to = list[math.min(count, #list)]
  else
    local cur = api.nvim_get_current_win()
    local at = 1
    for i, w in ipairs(all) do
      if w == cur then at = i end
    end
    for i = 1, #all do
      local j = (forward and at - 1 + i or at - 1 - i) % #all + 1
      if steps_to(all[j]) then
        to = all[j]
        break
      end
    end
  end
  return to
end

-- Goes to the window `find(count)` gives, if it's another, its tab page
-- coming along. From Visual mode too: that ends first, as entering another
-- window ends it; with nowhere to go the selection stays.
local function stepping(find)
  return function()
    local to = find(vim.v.count)
    if not to or to == api.nvim_get_current_win() then return end
    if vim.fn.mode():match('^[vV\22]') then vim.cmd('normal! \27') end
    M.go(to)
  end
end
local modes = { 'n', 'x' }
for _, k in ipairs({ 'w', '<C-w>' }) do
  vim.keymap.set(modes, '<C-w>' .. k, stepping(function(count) return cycle(true, count) end), { desc = 'Go to the next window a pane shows' })
end
vim.keymap.set(modes, '<C-w>W', stepping(function(count) return cycle(false, count) end), { desc = 'Go to the previous window a pane shows' })
for _, k in ipairs({ 'p', '<C-p>' }) do
  vim.keymap.set(modes, '<C-w>' .. k, stepping(function()
    if previous and steps_to(previous) then return previous end
  end), { desc = 'Go to the window current before' })
end

-- <C-w>T: Neovim's copies the window into a new tab page, with a new id
-- (0.12). Ours is `:tab split`, then the old window closes as :close closes
-- it, its pane with it; the new tab page gets its place as any does.
-- Refused for its home tab page's only window, as Neovim refuses a tab
-- page's only window. With a count N, before tab page N. From Visual mode
-- too: that ends first, as entering another window ends it; refused, the
-- selection stays.
vim.keymap.set(modes, '<C-w>T', function()
  local win = api.nvim_get_current_win()
  if not shown(win) then return vim.cmd('wincmd T') end
  local tab = tab_of(win)
  local alone = true
  for _, w in ipairs(api.nvim_list_wins()) do
    if w ~= win and shown(w) and tab_of(w) == tab then alone = false end
  end
  if alone then return api.nvim_echo({ { 'Already only one window' } }, true, {}) end
  local count = vim.v.count
  if vim.fn.mode():match('^[vV\22]') then vim.cmd('normal! \27') end
  local view = vim.fn.winsaveview()
  vim.cmd((count > 0 and tostring(count - 1) or '') .. 'tab split')
  vim.fn.winrestview(view)
  local ok, err = pcall(api.nvim_win_close, win, false)
  if not ok then api.nvim_echo({ { tostring(err), 'ErrorMsg' } }, true, {}) end
end, { desc = 'Move the window to a new tab page' })

api.nvim_create_autocmd('WinEnter', {
  group = group,
  callback = function()
    -- a float taking focus gets its own Rex pane: say so now, before the
    -- redraw that first shows it
    local win = api.nvim_get_current_win()
    entered = win
    note_focus(win)
    if api.nvim_win_get_config(win).relative ~= '' then note('entered', win) end
    schedule_report()
  end,
})

-- <C-w>h/j/k/l: Neovim can't tell where the panes sit, so it lands on the
-- hidden anchor, and we'd move on as if cycling. The daemon knows: say which
-- way, and it steps across the windows of the pane first, then has the pane
-- provider move focus (nowhere at an edge); Neovim's current window follows. The
-- maps catch the keys typed and mappings that remap them, in Normal and Visual
-- mode; not a `noremap` mapping to <C-w>h, which skips them, nor `:wincmd`.
-- Not from a float, which Neovim moves out of itself.
local directions = {
  h = { '<C-h>', '<BS>', '<Left>' },
  j = { '<C-j>', '<Down>' },
  k = { '<C-k>', '<Up>' },
  l = { '<C-l>', '<Right>' },
}
for key, synonyms in pairs(directions) do
  local function move()
    local count = vim.v.count1
    if shown(api.nvim_get_current_win()) then
      note('direction', key, count)
    else
      vim.cmd(count .. 'wincmd ' .. key)
    end
  end
  for _, k in ipairs({ key, unpack(synonyms) }) do
    vim.keymap.set({ 'n', 'x' }, '<C-w>' .. k, move, { desc = 'Go to the pane in that direction' })
  end
end

-- The tabline's rows on the screen, as last reported. The daemon draws them
-- over the panes along the top of the Rex window.
local tabline_rows
local function report_tabline()
  local stal = vim.o.showtabline
  local n = (stal == 2 or (stal == 1 and #api.nvim_list_tabpages() > 1)) and 1 or 0
  if n == tabline_rows then return end
  tabline_rows = n
  note('tabline', n)
end
-- whenever Neovim waits for input: plugins such as bufferline set
-- 'showtabline' in their own autocommands, which fire no OptionSet. Not
-- scheduled: SafeState fires again after every scheduled callback.
api.nvim_create_autocmd('SafeState', { group = group, callback = report_tabline })
api.nvim_create_autocmd({ 'TabNew', 'TabClosed' }, {
  group = group,
  callback = function() vim.schedule(report_tabline) end,
})

-- The tabline width: the tabline panes' columns, while they're narrower than
-- the screen, as the daemon last said; else nil. The columns past it are
-- never shown, so every 'tabline' but the copy, which lays itself out to the
-- width, is padded with blanks to the screen's width, which puts the right end
-- of a `%=` layout at the tabline width, and a `%!` one is evaluated with
-- vim.o.columns reading as it.
local tabline_width
-- what a `%!` 'tabline' is set to while it's fitted
local wrapper = '%!v:lua.' .. tool .. '.tabline()'
-- The last 'tabline' we padded: { orig = what a user or plugin set, padded =
-- what we set it to }, or nil. Only that exact string is ours: any other
-- value is a new orig, so we never parse or strip a suffix.
local last_fit
-- The `%!` expression we last wrapped, which `wrapper` evaluates. A plugin may
-- save the wrapper, as lualine does with a 'tabline' that isn't its own, and
-- restore it after we've fitted another value, so it stands for this expression
-- whenever it comes back.
local wrapped_expr
local real_o = vim.o
-- the columns vim.o.columns reads as while a `%!` tabline is evaluated
local proxy_columns
local o_proxy = setmetatable({}, {
  __index = function(_, k)
    if k == 'columns' and proxy_columns then return proxy_columns end
    return real_o[k]
  end,
  __newindex = function(_, k, v) real_o[k] = v end,
})

-- What follows a tabline laid out to `width` on a screen of `columns`: a `%<`,
-- so Neovim cuts a tabline too wide for it there, from the padding, and then
-- blanks.
local function padding(width, columns)
  if columns <= width then return '' end
  return '%<' .. string.rep(' ', columns - width)
end

-- The built-in tabline as neopane draws it (ADR 0002), the copy: Neovim
-- 0.12's draw_tabline, labelling each tab page from its own windows and
-- laid out to the tabline width. 'tabline' reads this while a user or plugin
-- leaves it empty, and only this exact value is ours.
local builtin_copy = '%!v:lua.' .. tool .. '.builtin_tabline()'

-- `s`'s characters, each with any that combine with it
local function chars(s)
  return vim.fn.split(s, [[\zs]])
end

-- Neovim 0.12's draw_tabline, cell for cell, on a row `w` wide. `tabs` are
-- records { count = its windows, modified, name, current }, in order;
-- `showcmd` the pending command, or nil when it isn't drawn in the tabline.
-- Returns the cells, left to right: { text, hl = the highlight group, title =
-- whether Title is combined over it, click = the number of the tab page its
-- label goes to, 'close', 'next' or nil for none }. The right half of a wide
-- character is ''.
local function lay_out_tabline(tabs, w, showcmd)
  local cells, clicks = {}, {}
  for col = 0, w - 1 do cells[col] = { text = ' ', hl = 'TabLineFill' } end
  -- grid_line_put_schar
  local function put(col, text, hl)
    if col < w then cells[col] = { text = text, hl = hl } end
  end
  -- grid_line_puts: `text` from `col`, at most `bytes` of it if given, as
  -- much as fits; a wide character that doesn't is a '>'
  local function puts(col, text, bytes, hl, title)
    local used = 0
    for i, ch in ipairs(chars(text)) do
      used = used + #ch
      if col >= w or (bytes and used > bytes) then break end
      local width = api.nvim_strwidth(ch)
      if width > 2 then ch, width = '\239\191\189', 1 end
      if col + width > w then ch, width = '>', 1 end
      -- overwriting the right half of a wide character cuts that to a '>'
      if i == 1 and col > 0 and cells[col].text == '' then cells[col - 1].text = '>' end
      cells[col] = { text = ch, hl = hl, title = title }
      if width == 2 then cells[col + 1] = { text = '', hl = hl, title = title } end
      col = col + width
    end
  end

  local tabwidth = math.max(#tabs > 0 and math.floor((w - 1 + math.floor(#tabs / 2)) / #tabs) or 0, 6)
  local col, drawn = 0, 0
  for _, tab in ipairs(tabs) do
    if col >= w - 4 then break end
    local scol = col
    local hl = tab.current and 'TabLineSel' or 'TabLine'
    put(col, ' ', hl)
    col = col + 1
    if tab.modified or tab.count > 1 then
      if tab.count > 1 then
        local n = tostring(tab.count)
        if col + #n >= w - 3 then break end
        puts(col, n, #n, hl, true)
        col = col + #n
      end
      if tab.modified then
        put(col, '+', hl)
        col = col + 1
      end
      put(col, ' ', hl)
      col = col + 1
    end
    local room = scol - col + tabwidth - 1
    if room > 0 then
      -- the tail of the name that fits, written whole, then cut to the row
      local name = chars(tab.name)
      local len, first = api.nvim_strwidth(tab.name), 1
      while len > room do
        len = len - api.nvim_strwidth(name[first])
        first = first + 1
      end
      len = math.min(len, w - col - 1)
      puts(col, table.concat(name, '', first), nil, hl)
      col = col + len
    end
    put(col, ' ', hl)
    col = col + 1
    drawn = drawn + 1
    for c = scol, col - 1 do clicks[c] = drawn end
  end

  for c = col, w - 1 do
    cells[c] = { text = ' ', hl = 'TabLineFill' }
    clicks[c] = 'next'
  end
  local close = drawn > 1 and 1 or 0
  if showcmd then
    local width = math.min(10, w - col - close * 3)
    if width > 0 then puts(w - width - close * 2, showcmd, width, 'TabLine') end
  end
  if close == 1 then
    put(w - 1, 'X', 'TabLine')
    clicks[w - 1] = 'close'
  end

  local row = {}
  for c = 0, w - 1 do
    local cell = cells[c]
    row[c + 1] = { text = cell.text, hl = cell.hl, title = cell.title, click = clicks[c] }
  end
  return row
end

-- The copy's groups for the built-in's: a 'tabline' draws every group
-- combined over TabLineFill, so these stand for the built-in's own, each
-- drawn as it is (see `sync_tabline_groups`). TabLineFill needs none.
local tabline_groups = { TabLineSel = tool_title .. 'TabLineSel', TabLine = tool_title .. 'TabLine' }

-- Cells such as `lay_out_tabline` gives as a 'tabline' format string
local function tabline_format(row)
  local out = {}
  local hl, click
  for i, cell in ipairs(row) do
    if cell.click ~= click then
      click = cell.click
      if click == nil then
        out[#out + 1] = '%T'
      elseif click == 'close' then
        out[#out + 1] = '%999X'
      elseif click == 'next' then
        out[#out + 1] = '%@v:lua.' .. tool .. '.tabline_click@'
      else
        out[#out + 1] = '%' .. click .. 'T'
      end
    end
    local key = cell.hl .. (cell.title and ' Title' or '')
    if key ~= hl then
      hl = key
      local g = tabline_groups[cell.hl]
      out[#out + 1] = (g and '%#' .. g .. '#' or '%*') .. (cell.title and '%$Title$' or '')
    end
    -- a wide character without both its halves is blank
    local text = cell.text
    if text == '' then
      local prev = row[i - 1]
      if not prev or api.nvim_strwidth(prev.text) ~= 2 then text = ' ' end
    elseif api.nvim_strwidth(text) == 2 and not (row[i + 1] and row[i + 1].text == '') then
      text = ' '
    end
    out[#out + 1] = (text:gsub('%%', '%%%%'))
  end
  if click ~= nil then out[#out + 1] = '%T' end
  return table.concat(out)
end

-- Each of the copy's groups as last set: by name, { want = what it was set
-- to, got = what Neovim then said it was }
local tabline_group_defs = {}
-- Sets each of the copy's groups to draw over TabLineFill as the built-in's
-- own does on its own: no combining with TabLineFill's attributes, and
-- colors it leaves unset from Normal, the default ones. Only when that
-- changed, or the group did, as `:hi clear` clears it: each set redraws.
local function sync_tabline_groups()
  local normal = api.nvim_get_hl(0, { name = 'Normal', link = false })
  for name, ours in pairs(tabline_groups) do
    local want = api.nvim_get_hl(0, { name = name, link = false })
    for _, k in ipairs({ 'fg', 'bg', 'sp', 'ctermfg', 'ctermbg' }) do
      if want[k] == nil then want[k] = normal[k] end
    end
    want.default = nil
    want.nocombine = true
    want.cterm = vim.tbl_extend('force', want.cterm or {}, { nocombine = true })
    local prev = tabline_group_defs[ours]
    local same = prev and vim.deep_equal(want, prev.want)
      and vim.deep_equal(api.nvim_get_hl(0, { name = ours }), prev.got)
    if not same then
      api.nvim_set_hl(0, ours, want)
      tabline_group_defs[ours] = { want = want, got = api.nvim_get_hl(0, { name = ours }) }
    end
  end
end

-- The copy: the built-in tabline, laid out to the tabline width, else the
-- screen's, and padded to the screen's width as every fitted tabline is.
function M.builtin_tabline()
  sync_tabline_groups()
  local columns = real_o.columns
  local w = math.min(tabline_width or columns, columns)
  local by_tab, cur, tabs = own_windows(), api.nvim_get_current_tabpage(), {}
  for _, tab in ipairs(api.nvim_list_tabpages()) do
    local mine = by_tab[tab]
    local modified = false
    for _, win in ipairs(mine.wins) do
      modified = modified or vim.bo[api.nvim_win_get_buf(win)].modified
    end
    -- as the built-in names it: its `%f`, each directory cut to a character
    local name = api.nvim_eval_statusline('%f', { winid = mine.label, maxwidth = 4096 }).str
    tabs[#tabs + 1] = {
      count = #mine.wins,
      modified = modified,
      name = vim.fn.pathshorten(name, 1),
      current = tab == cur,
    }
  end
  local showcmd
  if vim.o.showcmd and vim.o.showcmdloc == 'tabline' then
    showcmd = api.nvim_eval_statusline('%S', { use_tabline = true }).str
  end
  return tabline_format(lay_out_tabline(tabs, w, showcmd)) .. padding(w, columns)
end

-- A click on the copy after its last label, as on the built-in's: the
-- middle button closes the current tab page, a double click opens one at the
-- end, and any other click goes to the next.
function M.tabline_click(_, clicks, button)
  local ok, err = pcall(function()
    if button == 'm' then
      if #api.nvim_list_tabpages() > 1 then vim.cmd.tabclose() end
      return
    end
    -- each ends Visual mode as it enters another window, as the built-in's do
    if clicks == 2 then
      vim.cmd.tabnew()
      vim.cmd.tabmove('$')
    else
      vim.cmd.tabnext()
    end
  end)
  if not ok then api.nvim_echo({ { tostring(err), 'ErrorMsg' } }, true, {}) end
end

-- Draws the copy again, where neopane's own records changed and Neovim draws
-- the tabline no more than it would without them.
local function redraw_copy()
  if vim.go.tabline == builtin_copy then vim.cmd.redrawtabline() end
end

-- The one decision about 'tabline': from its `current` value, the tabline
-- `width` (nil if none), the screen's `columns` and the `record` of our last
-- padding. Returns the value to set, or nil to leave it, and the new record.
-- Empty is the copy, which fits itself. A `%!` expression is wrapped, which
-- pads when it's evaluated; a format string is padded in place, as lualine
-- sets one and restores any that doesn't contain its name, so a wrapper would
-- come back.
-- `expr` is the `%!` expression last wrapped: the wrapper, if it shows up
-- again, is that `%!` tabline.
local function fit(current, width, columns, record, expr)
  local orig = current
  if current == builtin_copy then
    orig = ''
  elseif record and current == record.padded then
    orig = record.orig
  elseif current == wrapper and expr then
    orig = '%!' .. expr
  end
  local padded = orig
  if orig == '' then
    padded = builtin_copy
  elseif width then
    padded = orig:sub(1, 2) == '%!' and wrapper or orig .. padding(width, columns)
  end
  local new = padded ~= orig and { orig = orig, padded = padded } or nil
  return padded ~= current and padded or nil, new
end

-- Neovim is quitting: 'tabline' is left alone
local stopping = false

-- Fits 'tabline' to what there is now.
local function fit_tabline()
  if stopping then return end
  local value, record = fit(vim.go.tabline, tabline_width, real_o.columns, last_fit, wrapped_expr)
  -- first: setting it fires OptionSet, which comes back here
  last_fit = record
  -- the wrapper always means the newest expression: one saved while it meant
  -- an older one shows this one when it's put back (accepted)
  if record and record.padded == wrapper then wrapped_expr = record.orig:sub(3) end
  if value then vim.go.tabline = value end
end

-- A fitted `%!` tabline: the expression set, laid out to the tabline width
-- and padded.
function M.tabline()
  -- only before any `%!` tabline was wrapped, if someone set the wrapper
  -- itself: nothing to evaluate
  local expr = wrapped_expr
  if not expr then return '' end
  if not tabline_width then return api.nvim_eval(expr) end
  proxy_columns = math.min(tabline_width, real_o.columns)
  vim.o = o_proxy
  local ok, s = pcall(api.nvim_eval, expr)
  vim.o = real_o
  local pad = padding(proxy_columns, real_o.columns)
  proxy_columns = nil
  if not ok then error(s, 0) end
  return s .. pad
end

-- The daemon's tabline width: `cols`, or nil (vim.NIL) when nothing is hidden.
function M.set_tabline_width(cols)
  if cols == vim.NIL then cols = nil end
  if cols == tabline_width then return end
  tabline_width = cols
  vim.g[tool .. '_tabline_width'] = cols
  fit_tabline()
  vim.cmd.redrawtabline()
end

-- a tabline set again is padded again, and when the screen's width changes,
-- before the next redraw. On SafeState too, as plugins set it in
-- autocommands, which fire no OptionSet.
api.nvim_create_autocmd('OptionSet', { group = group, pattern = 'tabline', callback = fit_tabline })
api.nvim_create_autocmd({ 'SafeState', 'VimResized' }, { group = group, callback = fit_tabline })
-- and the copy goes as neopane stops: 'tabline' is empty again
api.nvim_create_autocmd('VimLeavePre', {
  group = group,
  callback = function()
    stopping = true
    if vim.go.tabline == builtin_copy then vim.go.tabline = '' end
  end,
})

-- A typed :detach is refused: it would close the daemon's channel, and the
-- daemon would end Neovim. A plugin's vim.cmd('detach') still gets through,
-- and the daemon takes it as Neovim exiting.
api.nvim_create_autocmd('CmdlineLeave', {
  group = group,
  pattern = ':',
  callback = function()
    if vim.v.event.abort then return end
    -- each command of a bar-chain too, as in :echo 1 | detach
    local line = vim.fn.getcmdline()
    local found = false
    while line and line ~= '' and not found do
      local ok, cmd = pcall(api.nvim_parse_cmd, line, {})
      if not ok then return end
      found = cmd.cmd == 'detach'
      line = cmd.nextcmd
    end
    if not found then return end
    -- vim.v.event is a copy
    vim.cmd('let v:event.abort = v:true')
    vim.schedule(function()
      api.nvim_echo({ { tool .. ': :detach is refused: it would end Neovim' } }, true, { err = true })
    end)
  end,
})

-- 'cmdheight' as last reported: the rows at the bottom of the screen the
-- daemon keeps clear of every pane's window, for messages and the command
-- line. Each tab page has its own.
local cmdheight
local function report_cmdheight()
  local n = vim.o.cmdheight
  if n == cmdheight then return end
  cmdheight = n
  note('cmdheight', n)
end
-- whenever Neovim waits for input, since autocommands that set it fire no
-- OptionSet, and a tab page change brings its own. Not scheduled: SafeState
-- fires again after every scheduled callback.
api.nvim_create_autocmd('SafeState', { group = group, callback = report_cmdheight })

-- 'equalalways', 'splitbelow', 'splitright', the separator 'fillchars' draws
-- and 'laststatus', as last reported: a pane laying out several windows splits and closes
-- them as these say. Looked at whenever Neovim waits for input, as for
-- 'cmdheight'.
local reported_options
local function report_options()
  local vert = vim.opt_global.fillchars:get().vert or '│'
  local now = table.concat({ tostring(vim.go.equalalways), tostring(vim.go.splitbelow), tostring(vim.go.splitright), vert, vim.go.laststatus }, ' ')
  if now == reported_options then return end
  reported_options = now
  note('options', vim.go.equalalways, vim.go.splitbelow, vim.go.splitright, vert, vim.go.laststatus)
end
api.nvim_create_autocmd('SafeState', { group = group, callback = report_options })

-- Neovim sized an external window itself, as `:resize`, `<C-w>+` and
-- `:vertical resize` do: a pane laying out several windows gives it that size.
-- Each size is told once (see `reported_sizes`).
local function report_resized()
  -- a statusline that came or went changed the text's height, not the
  -- window's: the refit on its way puts it back
  if refit_pending then return end
  for win, p in pairs(panes) do
    local w, h
    if p.w and api.nvim_win_is_valid(win) and not waiting(win) and api.nvim_win_get_config(win).external then
      w = api.nvim_win_get_width(win)
      h = api.nvim_win_get_height(win)
      if w == p.w and h == text_height(win, p.h) then w = nil end
    end
    if not w then
      reported_sizes[win] = nil
    else
      h = h + (has_statusline(win) and 1 or 0)
      local r = reported_sizes[win]
      if not r or r[1] ~= w or r[2] ~= h then
        reported_sizes[win] = { w, h }
        note('resized', win, w, h)
      end
    end
  end
end
-- WinResized too: Neovim may size an external window only as it redraws it
api.nvim_create_autocmd({ 'SafeState', 'WinResized' }, { group = group, callback = report_resized })

-- A tab page's windows may have been resized or moved, with nothing to say
-- so but this. Looked at here, not scheduled: SafeState fires again
-- after every scheduled callback.
api.nvim_create_autocmd('SafeState', {
  group = group,
  callback = function() refresh_layout(api.nvim_get_current_tabpage()) end,
})

-- Neovim draws no statusline in an external window when laststatus=3, but each
-- pane is its own screen: show one in every pane with laststatus=2 instead.
-- Returns whether it changed laststatus. Run from SafeState, as OptionSet
-- doesn't fire for an option set in an autocommand, as LazyVim loads lualine
-- (nor for ours here, which is in one). The same goes for a laststatus=2 set in
-- an autocommand: it can't end the mirroring, as it looks like ours.
local function rewrite_laststatus_3()
  if vim.go.laststatus ~= 3 then return false end
  vim.go.laststatus = 2
  mirroring = true
  return true
end
rewrite_laststatus_3()

-- Neovim draws a float's own statusline at laststatus=2, not at 3. Lualine's
-- globalstatus gives the current float one, for laststatus=3 to show. At the
-- 2 we set, it would take a row over what's under the float: the first entry
-- of a picker's list, under its input. So while mirroring, a float that isn't
-- external shows none, as at 3.
local function is_inner_float(win)
  local c = api.nvim_win_get_config(win)
  return c.relative ~= '' and not c.external
end

local function hide_float_statusline(win)
  if not mirroring or not api.nvim_win_is_valid(win) or not is_inner_float(win) then return end
  local stl = local_stl(win)
  if stl == '' then return end
  hidden_stl[win] = stl
  set_local_stl(win, '')
end

-- a statusline came, went or changed: fit the windows to their panes again. A
-- laststatus other than 3 set by the user ends the mirroring.
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'statusline', 'laststatus' },
  callback = function(ev)
    if ev.match == 'laststatus' and mirroring and tonumber(vim.v.option_new) ~= 3 then
      stop_mirroring()
    end
    -- before the redraw that would show it; the window set is current
    if ev.match == 'statusline' then hide_float_statusline(api.nvim_get_current_win()) end
    request_refit()
  end,
})

api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev)
    local win = tonumber(ev.match)
    copied[win], hidden_stl[win] = nil, nil
  end,
})

-- the current window and its statusline, last time we looked
local seen_win, seen_stl
-- whenever Neovim waits for input: the statusline lualine writes for the
-- current window in an autocommand fires no OptionSet either
api.nvim_create_autocmd('SafeState', {
  group = group,
  callback = function()
    local changed = rewrite_laststatus_3()
    if mirroring and vim.go.laststatus < 2 then
      stop_mirroring()
      changed = true
    end
    -- set in an autocommand, which fires no OptionSet: the redraw comes after
    if mirroring then
      for _, win in ipairs(api.nvim_list_wins()) do hide_float_statusline(win) end
    end
    if mirroring then
      local cur = api.nvim_get_current_win()
      local stl = local_stl(cur)
      changed = changed or cur ~= seen_win or stl ~= seen_stl
      seen_win, seen_stl = cur, stl
    end
    if changed then request_refit() end
  end,
})

-- Unsaved changes: the buffers :qa would refuse to quit over, as the daemon
-- was last told; whether they may have changed since; and the answer the
-- daemon asked for at the next SafeState, if any (ADR 0003).
local unsaved_told
local unsaved_dirty = true
local unsaved_ask = 0

-- 'changed' is what :qa goes by: modified, and a buffer it writes
local function unsaved_now()
  local files = {}
  for _, info in ipairs(vim.fn.getbufinfo()) do
    if info.changed == 1 then files[#files + 1] = info.name end
  end
  return files
end

local function report_unsaved()
  if not unsaved_dirty and unsaved_ask == 0 then return end
  local ask = unsaved_ask
  unsaved_dirty, unsaved_ask = false, 0
  local files = unsaved_now()
  if ask == 0 and unsaved_told and vim.deep_equal(files, unsaved_told) then return end
  unsaved_told = files
  note('unsaved', files, ask)
end
local function mark_unsaved_dirty()
  unsaved_dirty = true
end
api.nvim_create_autocmd('SafeState', { group = group, callback = report_unsaved })
api.nvim_create_autocmd({ 'BufNew', 'BufFilePost', 'BufWritePost', 'BufUnload', 'BufDelete', 'BufWipeout' }, {
  group = group,
  callback = mark_unsaved_dirty,
})
-- what else 'changed' reads, and 'modified' in Neovim 0.13+
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'buftype', 'fileformat', 'endofline', 'fixendofline', 'bomb', 'modified' },
  callback = mark_unsaved_dirty,
})
-- Neovim 0.12; 0.13 removed BufModifiedSet and fires OptionSet for 'modified'.
pcall(api.nvim_create_autocmd, 'BufModifiedSet', {
  group = group,
  callback = mark_unsaved_dirty,
})

--- The daemon is going unattached: at the next SafeState, the unsaved
--- changes are told as answer `ask`, changed or not.
function M.unsaved_at_safe_state(ask)
  unsaved_ask = ask
end

-- Neovim's global working directory, as the daemon was last told: its
-- status shows it without asking Neovim.
local cwd_told
local function report_cwd()
  local dir = vim.fn.getcwd(-1, -1)
  if dir == cwd_told then return end
  cwd_told = dir
  pcall(note, 'cwd', dir)
end
report_cwd()
api.nvim_create_autocmd('DirChanged', { group = group, callback = report_cwd })

-- terminal buffer -> the pty of its running job. The daemon is told them
-- all as they change: a terminal attaching from one is Neovim's own.
local terminal_ptys = {}
local function report_terminals()
  local ptys = {}
  for _, pty in pairs(terminal_ptys) do ptys[#ptys + 1] = pty end
  table.sort(ptys)
  -- a terminal's job ends as Neovim exits, its channel to the daemon closed:
  -- an error then would wait at a more-prompt nobody sees
  pcall(note, 'terminals', ptys)
end
local function track_terminal(buf)
  local chan = vim.bo[buf].channel
  if chan <= 0 then return false end
  local ok, info = pcall(api.nvim_get_chan_info, chan)
  if not ok or not info.pty or info.pty == '' then return false end
  terminal_ptys[buf] = info.pty
  return true
end
local any_terminal = false
for _, buf in ipairs(api.nvim_list_bufs()) do
  if vim.bo[buf].buftype == 'terminal' and track_terminal(buf) then any_terminal = true end
end
if any_terminal then report_terminals() end
api.nvim_create_autocmd('TermOpen', {
  group = group,
  callback = function(args)
    if track_terminal(args.buf) then report_terminals() end
  end,
})
api.nvim_create_autocmd('TermClose', {
  group = group,
  callback = function(args)
    if terminal_ptys[args.buf] == nil then return end
    terminal_ptys[args.buf] = nil
    report_terminals()
  end,
})

-- Program status (ADR 0021): the terminal buffers whose programs reported
-- one with OSC 7501: buffer -> true. Neovim neither keeps nor forwards
-- these reports; the daemon keeps each one's status records, for the
-- terminals of the panes showing it.
local reporting_bufs = {}
-- their windows, as last told: { { buffer, window }, ... }
local windows_told = {}
api.nvim_create_autocmd('TermRequest', {
  group = group,
  callback = function(ev)
    local data = ev.data
    local seq = type(data) == 'table' and data.sequence or data
    if type(seq) ~= 'string' then return end
    local buf = ev.buf
    if seq:sub(1, 7) == '\27]7501;' then
      local body = seq:sub(8)
      -- the program asks whether reports are kept: answered here, as
      -- Neovim holds what the terminal writes back, its answer to the DA1
      -- sent after this included, until the handlers have run
      if body == '?' then
        pcall(vim.fn.chansend, vim.bo[buf].channel, '\27]7501;?\27\\')
        return
      end
      -- the whole sequence holds 4096 bytes at most
      local st = type(data) == 'table' and data.terminator or '\27\\'
      if #seq + #st > 4096 then return end
      reporting_bufs[buf] = true
      note('program_status', buf, body)
    elseif reporting_bufs[buf] and seq:match('^\27%]133;A') then
      -- a prompt began: the program's working, blocked and idle records go
      note('program_status_end', buf, 'prompt')
    end
  end,
})
api.nvim_create_autocmd('TermClose', {
  group = group,
  callback = function(ev)
    if reporting_bufs[ev.buf] then note('program_status_end', ev.buf, 'exit') end
  end,
})
api.nvim_create_autocmd({ 'BufDelete', 'BufWipeout' }, {
  group = group,
  callback = function(ev)
    if not reporting_bufs[ev.buf] then return end
    reporting_bufs[ev.buf] = nil
    note('program_status_end', ev.buf, 'gone')
  end,
})
-- The windows of the terminal buffers with a program status, told whole as
-- they change, whenever Neovim waits for input.
local function report_program_status_windows()
  local now = {}
  for buf in pairs(reporting_bufs) do
    for _, win in ipairs(vim.fn.win_findbuf(buf)) do now[#now + 1] = { buf, win } end
  end
  table.sort(now, function(a, b) return a[1] < b[1] or (a[1] == b[1] and a[2] < b[2]) end)
  if vim.deep_equal(now, windows_told) then return end
  windows_told = now
  note('program_status_windows', now)
end
api.nvim_create_autocmd('SafeState', { group = group, callback = report_program_status_windows })

-- Waited files' buffers, each told done once (`<tool>_done`): buffer ->
-- true.
local watched = {}
-- Neovim is exiting: its buffers going isn't the user being done with them
local leaving = false
api.nvim_create_autocmd('VimLeavePre', {
  group = group,
  callback = function() leaving = true end,
})

-- Buffer `buf` is done with; `by_pane` if its last window went because its
-- pane did. Not as Neovim exits: the daemon goes with it.
local function done(buf, by_pane)
  if not watched[buf] or leaving or vim.v.exiting ~= vim.NIL then return end
  watched[buf] = nil
  pcall(note, 'done', buf, by_pane)
end

-- Done once no window shows it, as the turn after it left one tells: the
-- command that hid it may show it again, as :edit! does.
api.nvim_create_autocmd('BufWinLeave', {
  group = group,
  callback = function(ev)
    local buf = ev.buf
    if not watched[buf] then return end
    local by_pane = closing_ours
    vim.schedule(function()
      if api.nvim_buf_is_valid(buf) and #vim.fn.win_findbuf(buf) > 0 then return end
      done(buf, by_pane)
    end)
  end,
})
api.nvim_create_autocmd({ 'BufUnload', 'BufDelete', 'BufWipeout' }, {
  group = group,
  callback = function(ev) done(ev.buf, closing_ours) end,
})

-- The window a control request's file splits off: one a pane shows on the
-- :terminal running on `tty`, the caller's, if any; else the current window,
-- or the window last current if a pane doesn't show that.
local function edit_from(tty)
  for buf, pty in pairs(terminal_ptys) do
    if tty ~= vim.NIL and pty == tty then
      local cur = api.nvim_get_current_win()
      if api.nvim_win_get_buf(cur) == buf and shown(cur) then return cur end
      for _, win in ipairs(vim.fn.win_findbuf(buf)) do
        if shown(win) then return win end
      end
    end
  end
  local cur = api.nvim_get_current_win()
  if not shown(cur) and last and shown(last) then return last end
  return cur
end

--- A file a control request opens: in a new window split off the one
--- `edit_from` picks for `tty`, with the cursor on `line` if given. Watched
--- with `watch`, until it's done. Returns { buffer, its full name, whether
--- it's still watched }; an error if it can't be opened.
function M.edit(file, line, watch, tty)
  if line == vim.NIL then line = nil end
  local from = edit_from(tty)
  if from ~= api.nvim_get_current_win() then api.nvim_set_current_win(from) end
  vim.cmd.split({ args = { file }, magic = { file = false } })
  local win = api.nvim_get_current_win()
  local buf = api.nvim_win_get_buf(win)
  if line then
    api.nvim_win_set_cursor(win, { math.min(line, api.nvim_buf_line_count(buf)), 0 })
  end
  if watch then watched[buf] = true end
  return { buf, api.nvim_buf_get_name(buf), watched[buf] == true }
end

-- :q in the last window quits Neovim: make it the tab's only ordinary window
-- first. If Neovim then refuses (unsaved changes), `restore` or the daemon
-- adopts it again.
api.nvim_create_autocmd('QuitPre', {
  group = group,
  callback = function()
    local cur = api.nvim_get_current_win()
    local tab = api.nvim_get_current_tabpage()
    local anchor = anchor_of(tab)
    if not anchor or not shown(cur) or others_shown(cur) then return end
    api.nvim_win_set_config(cur, { split = 'left', win = anchor })
    anchors[tab] = nil
    api.nvim_win_close(anchor, true)
  end,
})

-- A window of tab page `tab`, one with a place of its own, closed: once
-- none is left, close the tab page too, from another one, as external
-- windows would go with it.
local function close_tab(tab)
  local t = floating[tab]
  -- windows being reopened in it are still to come
  if not t or (t.reopening or 0) > 0 then return end
  for w, h in pairs(home) do
    if h == tab and shown(w) then return end
  end
  floating[tab] = nil
  -- the daemon forgets its layout, if it has one
  if t.told and t.told ~= '' then note('layout', tab, {}) end
  -- back to the window it opened over
  if not (last and api.nvim_win_is_valid(last)) then last = t.back end
  if not api.nvim_tabpage_is_valid(tab) or #api.nvim_list_tabpages() == 1 then return end
  if tab == api.nvim_get_current_tabpage() then vim.cmd('silent! tabnext #') end
  if tab == api.nvim_get_current_tabpage() then vim.cmd('silent! tabprevious') end
  if tab == api.nvim_get_current_tabpage() then return end
  pcall(vim.cmd, 'tabclose! ' .. api.nvim_tabpage_get_number(tab))
end

-- Opens external `win`, about to close, again with its buffer and view, in
-- tab page `from`. The daemon gives the new window its pane. Its tab page's
-- layout waits for it, and has it where `win` was.
local function reopen(win, from, enter)
  local c = api.nvim_win_get_config(win)
  local buf = api.nvim_win_get_buf(win)
  local view = api.nvim_win_call(win, vim.fn.winsaveview)
  local t = from and layout_record(from)
  if t then t.reopening = (t.reopening or 0) + 1 end
  note('reopen', win)
  vim.schedule(function()
    -- first, so an error below can't stop its layout for good
    if t then t.reopening = t.reopening - 1 end
    if not api.nvim_buf_is_valid(buf) then buf = api.nvim_create_buf(true, false) end
    local new = api.nvim_open_win(buf, enter, { external = true, width = c.width, height = c.height })
    api.nvim_win_call(new, function() vim.fn.winrestview(view) end)
    keep_edgy_out(new)
    home[new] = from
    for tab, w in pairs(focused) do
      if w == win then focused[tab] = new end
    end
    if last == win then last = new end
    current_at[new], current_at[win] = current_at[win], nil
    for _, f in pairs(floating) do
      if f.back == win then f.back = new end
    end
    note('reopened', win, new)
    -- unless the tab page closed meanwhile
    if t and layout_record(from) == t then
      if t.layout then swap_win(t.layout, win, new) end
      refresh_layout(from)
    end
    -- its tab page's label counts it again
    redraw_copy()
    -- left on an anchor while there was nowhere to go
    if is_anchor(api.nvim_get_current_win()) then schedule_report() end
  end)
end

-- Neovim never closes its last window, but the anchor lets :close do it. So
-- reopen it, and the daemon gives the new window the same pane. Windows
-- that only followed into a tab page, closed with it by :tabclose, are
-- reopened too, in their home tab page, which stays even if it's floating.
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev)
    local win = tonumber(ev.match)
    local from = home[win]
    home[win], panes[win] = nil, nil
    if vim.v.exiting ~= vim.NIL then return end
    -- Neovim redraws no tabline for an external window closing, as it would
    -- for a split: its tab page's label counts one fewer
    vim.schedule(redraw_copy)
    local external = shown(win) and api.nvim_win_get_config(win).external
    -- before its home tab page's own close: a floating one stays
    local followed = closing_tab and not closing_ours and from and from ~= closing_tab and api.nvim_tabpage_is_valid(from)
    if external and followed then return reopen(win, from, false) end
    if from then
      -- after the command, which may open more windows in it; its layout
      -- too, as it may not be the current tab page's
      local floats = floating[from]
      vim.schedule(function()
        if floats then close_tab(from) end
        refresh_layout(from)
      end)
      if floats then return end
    end
    if external and not others_shown(win) then reopen(win, from, true) end
  end,
})

-- Whether closing the last window of `buf` without ! fails on its unsaved
-- changes, as Neovim's bufIsChanged() and buf_hide() tell; :hide aside.
local function holds_unsaved_changes(buf)
  local bt, bh = vim.bo[buf].buftype, vim.bo[buf].bufhidden
  if not vim.bo[buf].modified or bt == 'nofile' or bt == 'nowrite' or bt == 'terminal' then return false end
  return bh ~= 'hide' and (bh ~= '' or not vim.o.hidden)
end

-- makes `win` current without autocommands, which would move on from an anchor
local function enter_quietly(win)
  vim.cmd('noautocmd call nvim_set_current_win(' .. win .. ')')
end

-- Readies tab page `tab`, about to close, so the close can't hang Neovim.
-- Returns what to undo once the close is done.
--
-- :tabclose closes the current window while it floats, and in Neovim 0.12
-- tries again forever when that fails on unsaved changes (`tabpage_close`;
-- Neovim's 0d3ed7904a caps it, after 0.12, and this can go with 0.12).
-- Every window here floats, external ones too. So:
-- - a window of another tab page that only sits in this one, and is reopened
--   at home, hides its unsaved changes for the close instead of failing it;
-- - if one of the tab page's own windows can't close, Neovim is to close the
--   rest from the anchor, as it closes splits: E445, keeping that one. To
--   get there it first closes one window that can close, made current with
--   the anchor current before it, so the carried floats go home before any
--   of them could close, and come back after.
local function prepare_tab_close(tab)
  local wins = vim.tbl_filter(function(w)
    local c = api.nvim_win_get_config(w)
    return c.external or c.relative ~= ''
  end, api.nvim_tabpage_list_wins(tab))
  local bufhidden_was, followed = {}, {}
  for _, w in ipairs(wins) do
    local buf = api.nvim_win_get_buf(w)
    local belongs = api.nvim_win_get_config(w).external and home[w] or float_home_of(w)
    if belongs and belongs ~= tab and api.nvim_tabpage_is_valid(belongs) then
      followed[w] = true
      if bufhidden_was[buf] == nil and holds_unsaved_changes(buf) then
        bufhidden_was[buf] = vim.bo[buf].bufhidden
        vim.bo[buf].bufhidden = 'hide'
      end
    end
  end
  local stuck, close_first = false, nil
  for _, w in ipairs(wins) do
    if holds_unsaved_changes(api.nvim_win_get_buf(w)) then
      stuck = true
    -- best one that only sat here, as it's reopened; never a carried float
    elseif not float_home_of(w) and (not close_first or (followed[w] and not followed[close_first])) then
      close_first = w
    end
  end
  local cur, anchor = api.nvim_get_current_win(), window_of(tab)
  stuck = stuck and anchor ~= nil
  if stuck then enter_quietly(anchor) end
  if stuck and close_first then enter_quietly(close_first) end
  return function()
    for buf, bh in pairs(bufhidden_was) do
      if api.nvim_buf_is_valid(buf) then vim.bo[buf].bufhidden = bh end
    end
    -- the close failed: back to the window it was in
    if not stuck or api.nvim_get_current_win() ~= anchor then return end
    if api.nvim_win_is_valid(cur) and api.nvim_win_get_tabpage(cur) == tab then
      enter_quietly(cur)
    else
      schedule_report()
    end
  end
end

-- Every window in a closing tab page closes, external ones from other tab
-- pages too. Not in older Neovim, which lacks the event.
pcall(api.nvim_create_autocmd, 'TabClosedPre', {
  group = group,
  callback = function()
    closing_tab = api.nvim_get_current_tabpage()
    local undo = prepare_tab_close(closing_tab)
    -- for a close that fails
    vim.schedule(function()
      closing_tab = nil
      undo()
    end)
  end,
})
-- Closed, after its windows: focus from here on is real, the window Neovim
-- enters next included. A closed tab page's record goes.
api.nvim_create_autocmd('TabClosed', {
  group = group,
  callback = function()
    closing_tab = nil
    for tab in pairs(focused) do
      if not api.nvim_tabpage_is_valid(tab) then focused[tab] = nil end
    end
    for tab in pairs(layouts) do
      if not api.nvim_tabpage_is_valid(tab) then layouts[tab] = nil end
    end
    for tab in pairs(unvisited) do
      if not api.nvim_tabpage_is_valid(tab) then unvisited[tab] = nil end
    end
  end,
})

for _, win in ipairs(api.nvim_list_wins()) do
  if api.nvim_win_get_config(win).relative == '' then home[win] = api.nvim_win_get_tabpage(win) end
end
-- The windows Neovim started with, as `-o` and `-O` open them: each is
-- noted split off the one before it, the way the layout has them, so they
-- are laid out as Neovim had them. Returns the last window of `node`.
local function note_startup_splits(node, dir, from, tab)
  if node[1] == 'leaf' then
    if from then note('split', node[2], dir == 'row', false, from, tab) end
    return node[2]
  end
  local last = from
  for i, child in ipairs(node[2]) do
    last = note_startup_splits(child, i == 1 and dir or node[1], last, tab)
  end
  return last
end
note_startup_splits(vim.fn.winlayout(), nil, nil, 0)

-- The other tab pages Neovim started with, as `-p` and a session open them,
-- get their place as each first becomes current, as one made later does:
-- its first window opens from the window current before, the rest split
-- off it as Neovim has them.
for _, tab in ipairs(api.nvim_list_tabpages()) do
  if tab ~= api.nvim_get_current_tabpage() then unvisited[tab] = true end
end
api.nvim_create_autocmd('TabEnter', {
  group = group,
  callback = function()
    local tab = api.nvim_get_current_tabpage()
    if not unvisited[tab] then return end
    unvisited[tab] = nil
    local node = vim.fn.winlayout(api.nvim_tabpage_get_number(tab))
    local first = node
    while first[1] ~= 'leaf' do first = first[2][1] end
    floating[tab] = { back = last }
    layouts[tab] = nil
    note('split', first[2], false, false, (last and shown(last)) and last or 0, tab)
    note_startup_splits(node, nil, nil, tab)
    schedule_layout(tab)
  end,
})

-- The window setup adopts: the current one, unless a float is current as
-- startup ends, as a plugin's picker may be; then the ordinary window it
-- floats on, through floats on floats, else the current tab page's first
-- ordinary window (`window_of`: it has no anchor yet). The float stays
-- current and floats over it.
local function first_window()
  local cur = api.nvim_get_current_win()
  if api.nvim_win_get_config(cur).relative == '' then return cur end
  local tab = api.nvim_get_current_tabpage()
  local c = api.nvim_win_get_config((float_root(cur)))
  if c.relative == 'win' and c.win and api.nvim_win_is_valid(c.win)
    and api.nvim_win_get_config(c.win).relative == ''
    and api.nvim_win_get_tabpage(c.win) == tab then
    return c.win
  end
  return window_of(tab)
end

local first = first_window()
M.adopt(first, cols, rows)
if first ~= api.nvim_get_current_win() then under_float = first end
schedule_report()
note_focus(api.nvim_get_current_win())
report_tabline()
report_cmdheight()
fit_tabline()
-- the buffer Neovim starts with when given no file: a kept daemon's first
-- attach may close its window
local start_buf = api.nvim_win_get_buf(first)
local throwaway = api.nvim_buf_get_name(start_buf) == ''
  and not vim.bo[start_buf].modified
  and api.nvim_buf_line_count(start_buf) == 1
  and api.nvim_buf_get_lines(start_buf, 0, 1, false)[1] == ''
return { first, anchor_of(api.nvim_get_current_tabpage()), throwaway }
