//! `report_layout`: the live layout of the whole tmux server, from
//! `list-panes -a` and `list-clients`.
//!
//! - One layout area per window of the server, its id `@N`. A window
//!   linked into several sessions is listed once per session, and counted
//!   once. Foreign panes, not Neovim panes, are in it too.
//! - Each tiled pane's rect is its content, as fractions of its window:
//!   tmux's borders belong to no pane, so insets are zero. With
//!   `pane-border-status top`, a pane on the window's top row loses that
//!   row to its status line: it is reported from the top, one row taller,
//!   with an inset of 1 at the top.
//! - A floating pane (3.7 and newer) is its frame, which belongs to it:
//!   its content grown by a cell on each side, with an inset of 1 all
//!   round. Either may be partly off its window.
//! - A zoomed window's area holds the panes it shows: the zoomed one. The
//!   panes the zoom hides are in an area of their own, `@N~hidden`, where
//!   the unzoomed layout, `#{window_layout}`, has them, as their own
//!   `pane_*` are stale.
//! - `focus` is the active pane of the window the most recently active
//!   client shows; none without a client.

use serde_json::{Value, json};

use super::server::Server;
use super::window_layout::parse;
use super::{is_pane_id, is_window_id};
use crate::providers::builtin::Given;

/// One line per pane of the server, a window linked into several sessions
/// listing its panes once for each; for `display-message`, the pane's.
pub(super) const PANES: &str = "#{window_id} #{window_width} #{window_height} #{pane_id} #{pane_left} \
                     #{pane_top} #{pane_width} #{pane_height} #{pane_at_top} \
                     #{pane-border-status} #{?pane_floating_flag,1,0}";

/// One line per zoomed window: its id, then its layout as shown and
/// unzoomed, neither with a space.
const ZOOMED: &str = "#{window_id} #{window_visible_layout} #{window_layout}";

/// One line per client: its last activity, and the active pane of the
/// window it shows.
const CLIENTS: &str = "#{client_activity} #{pane_id}";

/// The live layout, as one line of JSON, or why there's none.
pub(super) fn report_layout(given: &Given) -> Result<String, String> {
    let server = Server::of(given)?;
    // one call, so a zoom can't come or go between the listings
    let (panes, clients, zoomed) = (
        format!("p {PANES}"),
        format!("c {CLIENTS}"),
        format!("z {ZOOMED}"),
    );
    let out = server.run(&[
        "list-panes",
        "-a",
        "-F",
        &panes,
        ";",
        "list-clients",
        "-F",
        &clients,
        ";",
        "list-windows",
        "-a",
        "-f",
        "#{window_zoomed_flag}",
        "-F",
        &zoomed,
    ])?;
    let (panes, clients, windows) = listings(&out)?;
    Ok(layout(&panes, &clients, &windows)?.to_string())
}

/// The focused pane, as `report_layout` reports it, if any.
pub(super) fn focused(server: &Server) -> Result<Option<String>, String> {
    Ok(focus(&server.run(&["list-clients", "-F", CLIENTS])?))
}

/// `list-panes`', `list-clients`' and `list-windows`' lines.
type Listings = (Vec<u8>, Vec<u8>, Vec<u8>);

/// What one call of `list-panes`, `list-clients` and `list-windows`
/// printed, each line tagged `p `, `c ` or `z `: each listing's lines,
/// untagged, or why it can't tell them apart.
fn listings(out: &[u8]) -> Result<Listings, String> {
    let (mut panes, mut clients, mut windows) = (Vec::new(), Vec::new(), Vec::new());
    for line in out.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let into = match line.get(..2) {
            Some(b"p ") => &mut panes,
            Some(b"c ") => &mut clients,
            Some(b"z ") => &mut windows,
            _ => {
                let line = String::from_utf8_lossy(line);
                return Err(format!("tmux printed {line:?}, of no listing"));
            }
        };
        into.extend_from_slice(&line[2..]);
        into.push(b'\n');
    }
    Ok((panes, clients, windows))
}

/// The report `report_layout` prints, from what `list-panes -a -F PANES`,
/// `list-clients -F CLIENTS` and the zoomed windows' `list-windows -a -F
/// ZOOMED` printed, in one tmux call.
fn layout(panes: &[u8], clients: &[u8], windows: &[u8]) -> Result<Value, String> {
    let panes = std::str::from_utf8(panes).map_err(|_| "list-panes printed bytes not UTF-8")?;
    let zoomed = zoomed(windows)?;
    let mut areas: Vec<(String, Vec<Value>)> = Vec::new();
    let mut hidden: Vec<(String, Vec<Value>)> = Vec::new();
    let mut seen = Vec::new();
    for line in panes.lines().filter(|l| !l.trim().is_empty()) {
        let p = Pane::parse(line).ok_or_else(|| format!("list-panes printed {line:?}"))?;
        if seen.contains(&p.id) {
            continue;
        }
        seen.push(p.id.clone());
        let cell = zoomed
            .iter()
            .filter(|z| z.window == p.window)
            .find_map(|z| z.hidden.iter().find(|(id, _)| *id == p.id));
        let (into, terminal) = match cell {
            Some((_, cell)) => (&mut hidden, p.hidden_terminal(*cell)),
            None => (&mut areas, p.terminal()),
        };
        match into.iter_mut().find(|(id, _)| *id == p.window) {
            Some((_, terminals)) => terminals.push(terminal),
            None => into.push((p.window, vec![terminal])),
        }
    }
    let area = |id: String, terminals: Vec<Value>| json!({ "id": id, "terminals": terminals });
    let mut all = Vec::new();
    for (id, terminals) in areas {
        let behind = hidden.iter().position(|(w, _)| *w == id);
        let behind = behind.map(|at| hidden.remove(at));
        all.push(area(id, terminals));
        if let Some((id, terminals)) = behind {
            all.push(area(format!("{id}~hidden"), terminals));
        }
    }
    for (id, terminals) in hidden {
        all.push(area(format!("{id}~hidden"), terminals));
    }
    let areas = all;
    let mut report = json!({ "areas": areas });
    if let Some(focus) = focus(clients) {
        report["focus"] = focus.into();
    }
    Ok(report)
}

/// The pane the most recently active client shows: the first of the
/// latest.
fn focus(clients: &[u8]) -> Option<String> {
    let clients = std::str::from_utf8(clients).ok()?;
    let mut latest: Option<(u64, &str)> = None;
    for line in clients.lines() {
        let Some((Ok(activity), pane)) = line
            .split_once(' ')
            .map(|(a, p)| (a.parse::<u64>(), p.trim()))
        else {
            continue;
        };
        if is_pane_id(pane.as_bytes()) && latest.is_none_or(|(a, _)| activity > a) {
            latest = Some((activity, pane));
        }
    }
    latest.map(|(_, pane)| pane.to_string())
}

/// The top left of the content of the pane `line`, a line of `PANES`,
/// describes, in cells of its window: its reported rect's, inside its
/// inset. And its window's size. None if it can't read it.
pub(super) fn content_corner(line: &[u8]) -> Option<([i64; 2], [u32; 2])> {
    let line = std::str::from_utf8(line).ok()?;
    let p = Pane::parse(line.lines().next()?)?;
    let [x, y, _, _] = p.cells;
    let [ww, wh] = p.window_size;
    Some(([x as i64, y as i64], [ww as u32, wh as u32]))
}

/// A zoomed window: the panes its zoom hides, with their cells in its
/// unzoomed layout.
struct Zoomed {
    window: String,
    hidden: Vec<(String, [u32; 4])>,
}

/// The zoomed windows `list-windows -a -f '#{window_zoomed_flag}' -F
/// ZOOMED` printed. A hidden pane is a tiled one of `#{window_layout}`,
/// the unzoomed layout, that `#{window_visible_layout}` hasn't: its own
/// `pane_*` are stale, or the whole window for one made while zoomed.
fn zoomed(windows: &[u8]) -> Result<Vec<Zoomed>, String> {
    let windows =
        std::str::from_utf8(windows).map_err(|_| "list-windows printed bytes not UTF-8")?;
    let mut all = Vec::new();
    for line in windows.lines().filter(|l| !l.trim().is_empty()) {
        let bad = || format!("list-windows printed {line:?}");
        let [window, visible, layout] = line.split(' ').collect::<Vec<_>>()[..] else {
            return Err(bad());
        };
        if !is_window_id(window.as_bytes()) {
            return Err(bad());
        }
        let visible = parse(visible)?;
        let shown: Vec<&str> = visible.panes().iter().filter_map(|c| c.pane()).collect();
        let layout = parse(layout)?;
        let hidden = layout
            .panes()
            .into_iter()
            .filter(|c| !c.floating)
            .filter_map(|c| Some((c.pane()?, c.rect)))
            .filter(|(id, _)| !shown.contains(id))
            .map(|(id, rect)| (id.to_string(), rect))
            .collect();
        all.push(Zoomed {
            window: window.to_string(),
            hidden,
        });
    }
    Ok(all)
}

/// One line of `list-panes -a -F PANES`.
struct Pane {
    window: String,
    id: String,
    window_size: [f64; 2],
    /// Left, top, width, height, in cells: its content's. A float's may
    /// be off its window.
    cells: [f64; 4],
    at_top: bool,
    status_top: bool,
    status_bottom: bool,
    floating: bool,
}

impl Pane {
    fn parse(line: &str) -> Option<Pane> {
        let w: Vec<&str> = line.split(' ').collect();
        let [
            window,
            ww,
            wh,
            id,
            left,
            top,
            width,
            height,
            at_top,
            status,
            floating,
        ] = w.as_slice()
        else {
            return None;
        };
        let n = |s: &str| s.parse::<u32>().ok().map(f64::from);
        let at = |s: &str| s.parse::<i32>().ok().map(f64::from);
        let window_size = [n(ww)?, n(wh)?];
        if window_size.contains(&0.0)
            || !is_window_id(window.as_bytes())
            || !is_pane_id(id.as_bytes())
        {
            return None;
        }
        Some(Pane {
            window: window.to_string(),
            id: id.to_string(),
            window_size,
            cells: [at(left)?, at(top)?, n(width)?, n(height)?],
            at_top: *at_top == "1",
            status_top: *status == "top",
            status_bottom: *status == "bottom",
            floating: *floating == "1",
        })
    }

    /// Its rect, in cells of its window, and its inset, as `report_layout`
    /// gives them. A float is its frame, a cell outside its content on
    /// each side, whatever the border status. A tiled pane on the top row
    /// under `pane-border-status top` takes the status line's row.
    fn reported(&self) -> ([f64; 4], [u16; 4]) {
        let [x, y, w, h] = self.cells;
        if self.floating {
            ([x - 1.0, y - 1.0, w + 2.0, h + 2.0], [1; 4])
        } else if self.status_top && self.at_top && y >= 1.0 {
            ([x, y - 1.0, w, h + 1.0], [0, 1, 0, 0])
        } else {
            (self.cells, [0; 4])
        }
    }

    /// As `report_layout` gives it.
    fn terminal(&self) -> Value {
        let ([x, y, w, h], inset) = self.reported();
        let [ww, wh] = self.window_size;
        let mut t = json!({ "terminal": self.id, "rect": [x / ww, y / wh, w / ww, h / wh] });
        if self.floating {
            t["floating"] = true.into();
        }
        if inset != [0; 4] {
            t["inset"] = json!(inset);
        }
        t
    }

    /// As `report_layout` gives it hidden by a zoomed pane, its cell
    /// `[x, y, w, h]` in the unzoomed layout: as it would be shown, the
    /// border status line taking the top row of a cell on the window's
    /// top row, or the bottom row of one on its bottom row.
    fn hidden_terminal(&self, cell: [u32; 4]) -> Value {
        let [x, y, w, mut h] = cell.map(f64::from);
        let [ww, wh] = self.window_size;
        if self.status_bottom && y + h >= wh {
            h -= 1.0;
        }
        let mut t = json!({ "terminal": self.id, "rect": [x / ww, y / wh, w / ww, h / wh] });
        if self.status_top && y == 0.0 {
            t["inset"] = json!([0, 1, 0, 0]);
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, rect: [f64; 4]) -> Value {
        json!({ "terminal": id, "rect": rect })
    }

    /// Recorded from tmux 3.2a, its layouts in the older string, @0 80x23.
    #[test]
    fn tmux_3_2_zoomed_reads_the_hidden_panes_from_the_older_layout() {
        let report = layout(
            include_bytes!("fixtures/3.2a-zoomed-panes.txt"),
            b"",
            include_bytes!("fixtures/3.2a-zoomed-windows.txt"),
        )
        .unwrap();
        let want = json!({
            "areas": [
                {"id": "@0", "terminals": [t("%0", [0.0, 0.0, 1.0, 1.0])]},
                {"id": "@0~hidden", "terminals": [
                    t("%4", [0.0, 12.0 / 23.0, 40.0 / 80.0, 11.0 / 23.0]),
                    t("%2", [41.0 / 80.0, 0.0, 39.0 / 80.0, 11.0 / 23.0]),
                    t("%3", [41.0 / 80.0, 12.0 / 23.0, 39.0 / 80.0, 11.0 / 23.0]),
                ]},
                {"id": "@1", "terminals": [t("%1", [0.0, 0.0, 1.0, 1.0])]},
            ],
        });
        assert_eq!(report, want);
    }
}
