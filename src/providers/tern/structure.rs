//! In-place `serde_json::Value` reader and mutator for Tern's `Structure`
//! JSON (`Inspect.layout` and `SwapLayout.json`, ADR 0022).
//!
//! Because `serde_json` is built with `preserve_order`, editing only the
//! fields we own keeps every unknown field intact across future Tern
//! releases.

use std::collections::HashSet;

use serde_json::{Value, json};

/// Tern's split ratio bounds (`layout.rs: MIN_RATIO = 0.1`).
pub(super) const MIN_RATIO: f64 = 0.1;
pub(super) const MAX_RATIO: f64 = 0.9;

/// Tern's maximum split nesting depth (`layout.rs: MAX_DEPTH = 32`).
pub(super) const MAX_DEPTH: usize = 32;

/// Edge-matching epsilon used by Tern's `Node::neighbor_by`.
const EPS: f64 = 1e-4;

/// A split direction (`DIRECTION` variable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    pub(super) fn parse(s: &str) -> Result<Dir, String> {
        match s {
            "left" => Ok(Dir::Left),
            "right" => Ok(Dir::Right),
            "up" => Ok(Dir::Up),
            "down" => Ok(Dir::Down),
            other => Err(format!("unknown direction {other:?}")),
        }
    }

    pub(super) fn axis(self) -> Axis {
        match self {
            Dir::Left | Dir::Right => Axis::Row,
            Dir::Up | Dir::Down => Axis::Column,
        }
    }

    /// True when the new/placed pane is child `a` (before `ORIGIN`).
    pub(super) fn before(self) -> bool {
        matches!(self, Dir::Left | Dir::Up)
    }
}

/// Tern's split axis (`Axis::Row` = side by side, `Axis::Column` = stacked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Axis {
    Row,
    Column,
}

impl Axis {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Axis::Row => "Row",
            Axis::Column => "Column",
        }
    }

    pub(super) fn parse(s: &str) -> Result<Axis, String> {
        match s {
            "Row" => Ok(Axis::Row),
            "Column" => Ok(Axis::Column),
            other => Err(format!("unknown Tern split axis {other:?}")),
        }
    }

    pub(super) fn index(self) -> usize {
        match self {
            Axis::Row => 0,
            Axis::Column => 1,
        }
    }
}

/// Parses `Inspect.layout` into a mutable JSON object; empty/absent layout
/// becomes `{}`.
pub(super) fn parse_structure(layout: Option<&str>) -> Result<Value, String> {
    match layout {
        None | Some("") => Ok(json!({})),
        Some(text) => {
            let v: Value = serde_json::from_str(text)
                .map_err(|e| format!("can't read Tern's layout JSON: {e}"))?;
            if !v.is_object() {
                return Err("Tern's layout JSON isn't an object".into());
            }
            Ok(v)
        }
    }
}

/// Clears `reveal` on a non-focus `Structure` so attached GUI windows keep
/// their current focus/tab/space on `Adopt::Update`.
pub(super) fn clear_reveal(structure: &mut Value) {
    if let Some(obj) = structure.as_object_mut() {
        obj.remove("reveal");
    }
}

/// Where pane `pane` lives inside a Tern tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PaneKind {
    /// A tiled leaf in `tab.root`.
    Leaf,
    /// A Tern PiP in `tab.pips`.
    Pip,
    /// A Workplane sheet in `tab.sheets`.
    Sheet,
}

/// Locates `pane` across `structure.tabs`, returning `(tab_index, kind)`.
pub(super) fn find_pane(structure: &Value, pane: u64) -> Option<(usize, PaneKind)> {
    let tabs = structure.get("tabs")?.as_array()?;
    for (idx, tab) in tabs.iter().enumerate() {
        if let Some(root) = tab.get("root")
            && node_contains(root, pane)
        {
            return Some((idx, PaneKind::Leaf));
        }
        if tab_pips(tab).any(|p| p["pane"].as_u64() == Some(pane)) {
            return Some((idx, PaneKind::Pip));
        }
        if tab_sheets(tab).any(|s| s["pane"].as_u64() == Some(pane)) {
            return Some((idx, PaneKind::Sheet));
        }
    }
    None
}

/// Whether `pane` is indivisible in Tern (a Workplane or fullscreen plugin
/// leaf, `script.rs:2366-2371`).
pub(super) fn is_indivisible(structure: &Value, pane: u64) -> bool {
    let Some(panes) = structure.get("panes").and_then(Value::as_array) else {
        return false;
    };
    panes.iter().any(|p| {
        p["id"].as_u64() == Some(pane)
            && (p.get("workplane").is_some_and(|w| !w.is_null())
                || p.get("plugin")
                    .and_then(|pl| pl.get("fullscreen"))
                    .and_then(Value::as_bool)
                    == Some(true))
    })
}

/// `SavedPane.cwd` for `pane`, if present and non-empty.
pub(super) fn pane_cwd(structure: &Value, pane: u64) -> Option<&str> {
    let panes = structure.get("panes")?.as_array()?;
    panes
        .iter()
        .find(|p| p["id"].as_u64() == Some(pane))
        .and_then(|p| p["cwd"].as_str())
        .filter(|s| !s.is_empty())
}

/// The active tab's focused pane id, if `structure.active` names an
/// existing tab.
pub(super) fn active_focus(structure: &Value) -> Option<u64> {
    let active = structure.get("active")?.as_u64()?;
    let tabs = structure.get("tabs")?.as_array()?;
    let tab = tabs.iter().find(|t| t["id"].as_u64() == Some(active))?;
    tab["focus"].as_u64()
}

/// Resolves `tab.focused_leaf()`: `tab.focus`, or its owner if `tab.focus`
/// is a PiP.
pub(super) fn tab_focused_leaf(tab: &Value) -> Option<u64> {
    let focus = tab["focus"].as_u64()?;
    if let Some(owner) = tab_pips(tab)
        .find(|p| p["pane"].as_u64() == Some(focus))
        .and_then(|p| p["owner"].as_u64())
    {
        return Some(owner);
    }
    Some(focus)
}

/// Walks a `Node` tree in reading order (`a` then `b`), appending each
/// `(pane_id, [x, y, w, h])` fractional rect to `out`.
pub(super) fn layout_node(
    node: &Value,
    rect: [f64; 4],
    out: &mut Vec<(u64, [f64; 4])>,
) -> Result<(), String> {
    if let Some(id) = node.get("Leaf").and_then(Value::as_u64) {
        out.push((id, rect));
        return Ok(());
    }
    let Some(split) = node.get("Split").and_then(Value::as_object) else {
        return Err(format!("unrecognized Tern layout node: {node}"));
    };
    let axis = Axis::parse(
        split
            .get("axis")
            .and_then(Value::as_str)
            .ok_or("Tern split node has no axis")?,
    )?;
    let ratio = split
        .get("ratio")
        .and_then(Value::as_f64)
        .filter(|r| r.is_finite() && *r > 0.0 && *r < 1.0)
        .ok_or("Tern split node has invalid ratio")?;
    let a = split.get("a").ok_or("Tern split node has no a child")?;
    let b = split.get("b").ok_or("Tern split node has no b child")?;
    let (ra, rb) = cut(rect, axis, ratio);
    layout_node(a, ra, out)?;
    layout_node(b, rb, out)?;
    Ok(())
}

fn cut(rect: [f64; 4], axis: Axis, ratio: f64) -> ([f64; 4], [f64; 4]) {
    let [x, y, w, h] = rect;
    match axis {
        Axis::Row => {
            let wa = w * ratio;
            ([x, y, wa, h], [x + wa, y, w - wa, h])
        }
        Axis::Column => {
            let ha = h * ratio;
            ([x, y, w, ha], [x, y + ha, w, h - ha])
        }
    }
}

pub(super) fn node_contains(node: &Value, pane: u64) -> bool {
    if let Some(id) = node.get("Leaf").and_then(Value::as_u64) {
        return id == pane;
    }
    if let Some(split) = node.get("Split") {
        return node_contains(&split["a"], pane) || node_contains(&split["b"], pane);
    }
    false
}

/// Depth of `pane` inside `node` (0 for root leaf), or `None` if absent.
pub(super) fn node_depth(node: &Value, pane: u64) -> Option<usize> {
    if let Some(id) = node.get("Leaf").and_then(Value::as_u64) {
        return (id == pane).then_some(0);
    }
    let split = node.get("Split")?;
    node_depth(&split["a"], pane)
        .or_else(|| node_depth(&split["b"], pane))
        .map(|d| d + 1)
}

/// Number of panes along `axis` inside `node` (matches `herdr_app`'s
/// `panes_along`: sum along the same axis, max across the opposite axis).
pub(super) fn panes_along(node: &Value, axis: Axis) -> u32 {
    if node.get("Leaf").is_some() {
        return 1;
    }
    let Some(split) = node.get("Split") else {
        return 1;
    };
    let a = panes_along(&split["a"], axis);
    let b = panes_along(&split["b"], axis);
    if split["axis"].as_str() == Some(axis.as_str()) {
        a + b
    } else {
        a.max(b)
    }
}

/// Geometric neighbor of `from` in direction `dir`, matching Tern's
/// `Node::neighbor_by` (priority: largest perpendicular overlap, smallest
/// Euclidean center distance, first in reading order).
pub(super) fn neighbor_by(root: &Value, from: u64, dir: Dir) -> Result<Option<u64>, String> {
    let mut rects = Vec::new();
    layout_node(root, [0.0, 0.0, 1.0, 1.0], &mut rects)?;
    let Some(&(_, fr)) = rects.iter().find(|&&(id, _)| id == from) else {
        return Ok(None);
    };
    let fc = [fr[0] + fr[2] * 0.5, fr[1] + fr[3] * 0.5];
    let mut best: Option<(u64, f64, f64)> = None;
    for &(id, r) in &rects {
        if id == from {
            continue;
        }
        let (touch, overlap) = match dir {
            Dir::Left => (
                ((r[0] + r[2]) - fr[0]).abs() < EPS,
                (r[1] + r[3]).min(fr[1] + fr[3]) - r[1].max(fr[1]),
            ),
            Dir::Right => (
                (r[0] - (fr[0] + fr[2])).abs() < EPS,
                (r[1] + r[3]).min(fr[1] + fr[3]) - r[1].max(fr[1]),
            ),
            Dir::Up => (
                ((r[1] + r[3]) - fr[1]).abs() < EPS,
                (r[0] + r[2]).min(fr[0] + fr[2]) - r[0].max(fr[0]),
            ),
            Dir::Down => (
                (r[1] - (fr[1] + fr[3])).abs() < EPS,
                (r[0] + r[2]).min(fr[0] + fr[2]) - r[0].max(fr[0]),
            ),
        };
        if !touch || overlap <= EPS {
            continue;
        }
        let rc = [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5];
        let dist = ((rc[0] - fc[0]).powi(2) + (rc[1] - fc[1]).powi(2)).sqrt();
        let better = match best {
            None => true,
            Some((_, bo, bd)) => {
                if (overlap - bo).abs() > 1e-9 {
                    overlap > bo
                } else if (dist - bd).abs() > 1e-9 {
                    dist < bd
                } else {
                    false // tie: keep first in reading order
                }
            }
        };
        if better {
            best = Some((id, overlap, dist));
        }
    }
    Ok(best.map(|(id, _, _)| id))
}

/// Previous leaf before `pane` in reading order (wrapping around, matching
/// Tern's `Node::cycle(pane, -1)`).
pub(super) fn cycle_prev(root: &Value, pane: u64) -> Option<u64> {
    let mut leaves = Vec::new();
    collect_leaves(root, &mut leaves);
    if leaves.len() <= 1 {
        return None;
    }
    let idx = leaves.iter().position(|&id| id == pane)?;
    let prev = if idx == 0 { leaves.len() - 1 } else { idx - 1 };
    Some(leaves[prev])
}

fn collect_leaves(node: &Value, out: &mut Vec<u64>) {
    if let Some(id) = node.get("Leaf").and_then(Value::as_u64) {
        out.push(id);
    } else if let Some(split) = node.get("Split") {
        collect_leaves(&split["a"], out);
        collect_leaves(&split["b"], out);
    }
}

/// Tern's `Node::heir(pane)` (`layout/pip.rs:367-390`): sibling side
/// neighbor, else `cycle_prev`.
pub(super) fn heir(root: &Value, pane: u64) -> Option<u64> {
    let dir = sibling_side(root, pane)?;
    neighbor_by(root, pane, dir)
        .ok()
        .flatten()
        .or_else(|| cycle_prev(root, pane).filter(|&p| p != pane))
}

fn sibling_side(node: &Value, pane: u64) -> Option<Dir> {
    let split = node.get("Split")?;
    let axis = Axis::parse(split["axis"].as_str()?).ok()?;
    let forward = if split["a"].get("Leaf").and_then(Value::as_u64) == Some(pane) {
        true
    } else if split["b"].get("Leaf").and_then(Value::as_u64) == Some(pane) {
        false
    } else {
        return sibling_side(&split["a"], pane).or_else(|| sibling_side(&split["b"], pane));
    };
    Some(match (axis, forward) {
        (Axis::Row, true) => Dir::Right,
        (Axis::Row, false) => Dir::Left,
        (Axis::Column, true) => Dir::Down,
        (Axis::Column, false) => Dir::Up,
    })
}

/// Information about the lowest split holding `terminal` and `origin`.
pub(super) struct SplitInfo {
    pub tab_idx: usize,
    pub split_id: u64,
    pub axis: Axis,
    /// True when `terminal` is in `a` and `origin` is in `b`.
    pub terminal_in_a: bool,
    /// The split's own fractional share of its tab along `axis`.
    pub share_of_tab: f64,
    /// Panes along `axis` in `terminal`'s subtree.
    pub terminal_panes: u32,
    /// Panes along `axis` in `origin`'s subtree.
    pub origin_panes: u32,
}

/// Finds the lowest split holding `terminal` and `origin` in the same tab.
pub(super) fn lowest_split(
    structure: &Value,
    terminal: u64,
    origin: u64,
) -> Result<SplitInfo, String> {
    let tabs = structure
        .get("tabs")
        .and_then(Value::as_array)
        .ok_or("Tern layout has no tabs")?;
    for (tab_idx, tab) in tabs.iter().enumerate() {
        let Some(root) = tab.get("root") else {
            continue;
        };
        if node_contains(root, terminal) && node_contains(root, origin) {
            return find_lowest_split(tab_idx, root, [0.0, 0.0, 1.0, 1.0], terminal, origin);
        }
    }
    Err(format!(
        "Tern panes {terminal} and {origin} aren't in one Tern tab"
    ))
}

fn find_lowest_split(
    tab_idx: usize,
    node: &Value,
    rect: [f64; 4],
    terminal: u64,
    origin: u64,
) -> Result<SplitInfo, String> {
    let Some(split) = node.get("Split") else {
        return Err(format!(
            "Tern panes {terminal} and {origin} aren't in a split"
        ));
    };
    let axis = Axis::parse(
        split["axis"]
            .as_str()
            .ok_or("Tern split node has no axis")?,
    )?;
    let ratio = split["ratio"]
        .as_f64()
        .filter(|r| r.is_finite() && *r > 0.0 && *r < 1.0)
        .ok_or("Tern split node has invalid ratio")?;
    let a = &split["a"];
    let b = &split["b"];
    let (ra, rb) = cut(rect, axis, ratio);
    let ta = node_contains(a, terminal);
    let oa = node_contains(a, origin);
    if ta && oa {
        return find_lowest_split(tab_idx, a, ra, terminal, origin);
    }
    if !ta && !oa {
        return find_lowest_split(tab_idx, b, rb, terminal, origin);
    }
    let split_id = split["id"].as_u64().ok_or("Tern split node has no id")?;
    let (term_node, orig_node) = if ta { (a, b) } else { (b, a) };
    Ok(SplitInfo {
        tab_idx,
        split_id,
        axis,
        terminal_in_a: ta,
        share_of_tab: rect[2 + axis.index()],
        terminal_panes: panes_along(term_node, axis),
        origin_panes: panes_along(orig_node, axis),
    })
}

/// Sets `ratio` (clamped `0.1..=0.9`) on split `split_id` inside tab
/// `tab_idx`.
pub(super) fn set_split_ratio(
    structure: &mut Value,
    tab_idx: usize,
    split_id: u64,
    ratio: f64,
) -> Result<(), String> {
    let ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
    let root = structure
        .get_mut("tabs")
        .and_then(Value::as_array_mut)
        .and_then(|tabs| tabs.get_mut(tab_idx))
        .and_then(|tab| tab.get_mut("root"))
        .ok_or("Tern tab disappeared")?;
    if !set_split_ratio_node(root, split_id, ratio) {
        return Err(format!("Tern split {split_id} not found"));
    }
    clear_reveal(structure);
    Ok(())
}

fn set_split_ratio_node(node: &mut Value, split_id: u64, ratio: f64) -> bool {
    let Some(split) = node.get_mut("Split").and_then(Value::as_object_mut) else {
        return false;
    };
    if split.get("id").and_then(Value::as_u64) == Some(split_id) {
        split.insert("ratio".into(), json!(ratio));
        return true;
    }
    split
        .get_mut("a")
        .is_some_and(|a| set_split_ratio_node(a, split_id, ratio))
        || split
            .get_mut("b")
            .is_some_and(|b| set_split_ratio_node(b, split_id, ratio))
}

/// Parameters for splicing a pane beside an origin leaf.
pub(super) struct SplitPlacement {
    pub origin: u64,
    pub pane: u64,
    pub split_id: u64,
    pub dir: Dir,
    pub ratio: f64,
}

/// Validates that `origin` is a splittable tiled leaf in `structure` (not
/// indivisible, in a tab's `root`, and splitting it stays within
/// [`MAX_DEPTH`]), returning its tab index.
pub(super) fn check_splittable(structure: &Value, origin: u64) -> Result<usize, String> {
    if is_indivisible(structure, origin) {
        return Err(format!("Tern pane {origin} is indivisible"));
    }
    let Some((tab_idx, PaneKind::Leaf)) = find_pane(structure, origin) else {
        return Err(format!(
            "Tern pane {origin} isn't a tiled pane in any Tern tab"
        ));
    };
    let depth = node_depth(&structure["tabs"][tab_idx]["root"], origin)
        .ok_or_else(|| format!("Tern pane {origin} isn't in its tab's split tree"))?;
    if depth + 1 > MAX_DEPTH {
        return Err(format!(
            "splitting Tern pane {origin} would exceed depth {MAX_DEPTH}"
        ));
    }
    Ok(tab_idx)
}

/// Collects every pane id referenced in any Tern tab's `root`, `pips`, or
/// `sheets`.
pub(super) fn collect_structure_panes(structure: &Value, out: &mut HashSet<u64>) {
    let Some(tabs) = structure.get("tabs").and_then(Value::as_array) else {
        return;
    };
    let mut leaves = Vec::new();
    for tab in tabs {
        if let Some(root) = tab.get("root") {
            leaves.clear();
            collect_leaves(root, &mut leaves);
            out.extend(leaves.iter().copied());
        }
        for p in tab_pips(tab) {
            if let Some(id) = p["pane"].as_u64() {
                out.insert(id);
            }
        }
        for s in tab_sheets(tab) {
            if let Some(id) = s["pane"].as_u64() {
                out.insert(id);
            }
        }
    }
}

/// Whether `pane` is currently parked in any Tern space's `park`.
pub(super) fn is_parked(structure: &Value, pane: u64) -> bool {
    let Some(spaces) = structure.get("spaces").and_then(Value::as_array) else {
        return false;
    };
    spaces.iter().any(|space| {
        let Some(park) = space.get("park").and_then(Value::as_object) else {
            return false;
        };
        ["quiet", "calling"].iter().any(|key| {
            park.get(*key)
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(pane)))
        })
    })
}

/// Inserts `place.pane` beside `place.origin`, clears `tab.zoomed`,
/// appends `SavedPane`, and clears `reveal`.
pub(super) fn split_beside(
    structure: &mut Value,
    place: &SplitPlacement,
    cwd: &str,
) -> Result<(), String> {
    let tab_idx = check_splittable(structure, place.origin)?;
    let a_ratio = split_a_ratio(place.dir, place.ratio);
    let tab = &mut structure["tabs"][tab_idx];
    let ok = splice_leaf(&mut tab["root"], place, a_ratio);
    if !ok {
        return Err(format!(
            "Tern pane {} not found in split tree",
            place.origin
        ));
    }
    tab["zoomed"] = json!(false);
    push_saved_pane(structure, place.pane, cwd);
    clear_reveal(structure);
    Ok(())
}

/// Opens a new tab right after `origin`'s tab in `origin`'s Tern space
/// holding `new_pane`, keeping `active`, `space`, and zoom unchanged, and
/// clears `reveal`.
pub(super) fn open_tab_after(
    structure: &mut Value,
    origin: u64,
    new_tab: u64,
    new_pane: u64,
    cwd: &str,
) -> Result<(), String> {
    let Some((tab_idx, _)) = find_pane(structure, origin) else {
        return Err(format!("Tern pane {origin} isn't in any Tern tab"));
    };
    let space = structure["tabs"][tab_idx]["space"]
        .as_u64()
        .ok_or("Tern tab has no space id")?;
    let tab = json!({
        "id": new_tab,
        "space": space,
        "name": Value::Null,
        "root": { "Leaf": new_pane },
        "focus": new_pane,
        "zoomed": false,
    });
    let tabs = structure
        .get_mut("tabs")
        .and_then(Value::as_array_mut)
        .ok_or("Tern layout has no tabs")?;
    tabs.insert(tab_idx + 1, tab);
    push_saved_pane(structure, new_pane, cwd);
    clear_reveal(structure);
    Ok(())
}

/// Moves tiled pane `place.pane` beside tiled pane `place.origin`, within
/// one Tern tab or across Tern tabs, preserving its pane id (and its focus
/// when moving within the same tab) and clearing `reveal`.
pub(super) fn move_beside(structure: &mut Value, place: &SplitPlacement) -> Result<(), String> {
    let (terminal, origin) = (place.pane, place.origin);
    if terminal == origin {
        return Err(format!("TERMINAL and ORIGIN are both {terminal}"));
    }
    if is_indivisible(structure, terminal) {
        return Err(format!("Tern pane {terminal} is indivisible"));
    }
    let Some((src_idx, PaneKind::Leaf)) = find_pane(structure, terminal) else {
        return Err(format!(
            "Tern pane {terminal} isn't a tiled pane in any Tern tab"
        ));
    };
    let dst_idx = check_splittable(structure, origin)?;

    let same_tab = src_idx == dst_idx;
    let keep_focus = same_tab && structure["tabs"][src_idx]["focus"].as_u64() == Some(terminal);
    let dst_tab_id = structure["tabs"][dst_idx]["id"]
        .as_u64()
        .ok_or("destination Tern tab has no id")?;
    detach_leaf(structure, src_idx, terminal, Some(dst_tab_id))?;

    // Re-locate `origin`'s tab (indices shift if `src_idx` was removed).
    let dst_idx = structure["tabs"]
        .as_array()
        .and_then(|tabs| {
            tabs.iter()
                .position(|t| t["id"].as_u64() == Some(dst_tab_id))
        })
        .ok_or("destination Tern tab disappeared")?;
    let a_ratio = split_a_ratio(place.dir, place.ratio);
    let tab = &mut structure["tabs"][dst_idx];
    if !splice_leaf(&mut tab["root"], place, a_ratio) {
        return Err(format!("Tern pane {origin} not found in split tree"));
    }
    if keep_focus {
        tab["focus"] = json!(terminal);
    }
    tab["zoomed"] = json!(false);
    clear_reveal(structure);
    Ok(())
}

/// Removes `pane` from `structure` following Tern's `Structure::close`
/// rules (`script.rs:2530-2600`): `covers` unpark, PiP removal/rebind/land,
/// sheet removal, sole-leaf tab removal + `active`/`recent` repair,
/// `tab.focus` + unzoom, `SavedPane` removal, and `reveal` cleared.
/// Returns `true` if `structure` changed.
pub(super) fn close_pane(structure: &mut Value, pane: u64) -> Result<bool, String> {
    if uncover(structure, pane) {
        retain_saved_panes(structure, pane);
        clear_reveal(structure);
        return Ok(true);
    }
    let Some((tab_idx, kind)) = find_pane(structure, pane) else {
        // Still clean any orphaned SavedPane entry if present.
        let removed = retain_saved_panes(structure, pane);
        if removed {
            clear_reveal(structure);
        }
        return Ok(removed);
    };
    match kind {
        PaneKind::Sheet => {
            let tab = &mut structure["tabs"][tab_idx];
            if let Some(sheets) = tab.get_mut("sheets").and_then(Value::as_array_mut) {
                sheets.retain(|s| s["pane"].as_u64() != Some(pane));
            }
            if tab["focus"].as_u64() == Some(pane)
                && let Some(root_leaf) = tab["root"].get("Leaf").and_then(Value::as_u64)
            {
                tab["focus"] = json!(root_leaf);
            }
        }
        PaneKind::Pip => {
            let tab = &mut structure["tabs"][tab_idx];
            let owner = tab_pips(tab)
                .find(|p| p["pane"].as_u64() == Some(pane))
                .and_then(|p| p["owner"].as_u64());
            if let Some(pips) = tab.get_mut("pips").and_then(Value::as_array_mut) {
                pips.retain(|p| p["pane"].as_u64() != Some(pane));
            }
            if tab["focus"].as_u64() == Some(pane)
                && let Some(owner) = owner
            {
                tab["focus"] = json!(owner);
            }
        }
        PaneKind::Leaf => {
            detach_leaf(structure, tab_idx, pane, None)?;
        }
    }
    retain_saved_panes(structure, pane);
    if let Some(covers) = structure.get_mut("covers").and_then(Value::as_array_mut) {
        covers.retain(|pair| {
            let arr = pair.as_array();
            let block = arr.and_then(|a| a.first()).and_then(Value::as_u64);
            let under = arr.and_then(|a| a.get(1)).and_then(Value::as_u64);
            block != Some(pane) && under != Some(pane)
        });
    }
    clear_reveal(structure);
    Ok(true)
}

/// Focuses `pane` inside `structure` (matching Tern's `Script::focus`):
/// sets `tab.focus`, unstashes + raises PiP above siblings if needed,
/// clears `tab.zoomed` if `zoom_target()` changed, updates `recent`, sets
/// `space`, `active`, and `reveal: Some(pane)`.
pub(super) fn focus_pane(structure: &mut Value, pane: u64) -> Result<(), String> {
    let Some((tab_idx, kind)) = find_pane(structure, pane) else {
        return Err(format!("Tern pane {pane} isn't in any Tern tab"));
    };
    let tab = &mut structure["tabs"][tab_idx];
    let tab_id = tab["id"].as_u64().ok_or("Tern tab has no id")?;
    let space = tab["space"].as_u64().ok_or("Tern tab has no space id")?;
    let old_zoom_target = tab_focused_leaf(tab);

    if kind == PaneKind::Pip
        && let Some(pips) = tab.get_mut("pips").and_then(Value::as_array_mut)
    {
        let next_raised = pips
            .iter()
            .filter_map(|p| p["raised"].as_u64())
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        if let Some(pip) = pips.iter_mut().find(|p| p["pane"].as_u64() == Some(pane))
            && let Some(obj) = pip.as_object_mut()
        {
            obj.remove("stashed");
            obj.insert("raised".into(), json!(next_raised));
        }
    }

    tab["focus"] = json!(pane);
    let new_zoom_target = tab_focused_leaf(tab);
    if tab["zoomed"].as_bool() == Some(true) && new_zoom_target != old_zoom_target {
        tab["zoomed"] = json!(false);
    }

    remember_recent(structure, space, tab_id);
    structure["space"] = json!(space);
    structure["active"] = json!(tab_id);
    structure["reveal"] = json!(pane);
    Ok(())
}

/// Detaches tiled leaf `pane` from `structure.tabs[tab_idx]`, handling PiP
/// rebinding / landing, sole-leaf tab removal, `active`/`recent` repair,
/// and `tab.focus` + unzoom.
fn detach_leaf(
    structure: &mut Value,
    tab_idx: usize,
    pane: u64,
    fallback_active: Option<u64>,
) -> Result<(), String> {
    let is_sole = structure["tabs"][tab_idx]["root"]
        .get("Leaf")
        .and_then(Value::as_u64)
        == Some(pane);
    if is_sole {
        if land_front_pip(&mut structure["tabs"][tab_idx], pane) {
            return Ok(());
        }
        drop_tab(structure, tab_idx, fallback_active);
        return Ok(());
    }
    let tab = &mut structure["tabs"][tab_idx];
    let next_owner = heir(&tab["root"], pane);
    let prev_focus = cycle_prev(&tab["root"], pane);
    if let Some(heir_id) = next_owner {
        rebind_pips(tab, pane, heir_id);
    }
    let removed = remove_leaf(&mut tab["root"], pane)?;
    if !removed {
        return Err(format!("Tern pane {pane} not found in split tree"));
    }
    if tab["focus"].as_u64() == Some(pane) {
        if let Some(prev) = prev_focus {
            tab["focus"] = json!(prev);
        }
        tab["zoomed"] = json!(false);
    }
    Ok(())
}

/// If `tab` has any unstashed (else any) PiP, lands the frontmost one
/// (highest `raised`) as `tab.root`, rebinds remaining PiPs to it, and
/// returns `true`.
fn land_front_pip(tab: &mut Value, gone: u64) -> bool {
    let Some(pips) = tab.get_mut("pips").and_then(Value::as_array_mut) else {
        return false;
    };
    if pips.is_empty() {
        return false;
    }
    let pick = pips
        .iter()
        .enumerate()
        .filter(|(_, p)| p.get("stashed").is_none_or(Value::is_null))
        .max_by_key(|(_, p)| p["raised"].as_u64().unwrap_or(0))
        .or_else(|| {
            pips.iter()
                .enumerate()
                .max_by_key(|(_, p)| p["raised"].as_u64().unwrap_or(0))
        })
        .map(|(i, _)| i);
    let Some(idx) = pick else {
        return false;
    };
    let landed = pips.remove(idx);
    let Some(new_root) = landed["pane"].as_u64() else {
        return false;
    };
    for p in pips.iter_mut() {
        if p["owner"].as_u64() == Some(gone) {
            p["owner"] = json!(new_root);
        }
    }
    tab["root"] = json!({ "Leaf": new_root });
    if tab["focus"].as_u64() == Some(gone) {
        tab["focus"] = json!(new_root);
        tab["zoomed"] = json!(false);
    }
    true
}

/// Removes tab `tab_idx`, cleans `recent`, and repairs `active` (and
/// `space` if falling back to a tab in another Tern space).
fn drop_tab(structure: &mut Value, tab_idx: usize, fallback_active: Option<u64>) {
    let active_id = structure["active"].as_u64();
    let Some(tabs) = structure.get_mut("tabs").and_then(Value::as_array_mut) else {
        return;
    };
    let removed = tabs.remove(tab_idx);
    let tab_id = removed["id"].as_u64();
    let space = removed["space"].as_u64();
    let next_active = if active_id == tab_id {
        let same_space_next = tabs[tab_idx..]
            .iter()
            .find(|t| t["space"].as_u64() == space)
            .and_then(|t| t["id"].as_u64());
        let same_space_prev = tabs[..tab_idx]
            .iter()
            .rev()
            .find(|t| t["space"].as_u64() == space)
            .and_then(|t| t["id"].as_u64());
        let chosen = same_space_next.or(same_space_prev).or(fallback_active);
        let chosen_space = chosen.and_then(|id| {
            tabs.iter()
                .find(|t| t["id"].as_u64() == Some(id))
                .and_then(|t| t["space"].as_u64())
        });
        Some((chosen, chosen_space))
    } else {
        None
    };
    if let Some(tab_id) = tab_id
        && let Some(recent) = structure.get_mut("recent").and_then(Value::as_array_mut)
    {
        recent.retain(|pair| {
            pair.as_array()
                .and_then(|a| a.get(1))
                .and_then(Value::as_u64)
                != Some(tab_id)
        });
    }
    if let Some((active, next_space)) = next_active {
        structure["active"] = match active {
            Some(id) => json!(id),
            None => Value::Null,
        };
        if let Some(s) = next_space {
            structure["space"] = json!(s);
        }
    }
}

/// Handles `Structure::uncover` (`script.rs:2572-2590`): if `pane` was
/// opened over a parked pane in `covers`, restores the parked pane into
/// `pane`'s slot and returns `true`.
fn uncover(structure: &mut Value, pane: u64) -> bool {
    let under = {
        let Some(covers) = structure.get_mut("covers").and_then(Value::as_array_mut) else {
            return false;
        };
        let Some(pos) = covers.iter().position(|pair| {
            pair.as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_u64)
                == Some(pane)
        }) else {
            return false;
        };
        let removed = covers.remove(pos);
        removed
            .as_array()
            .and_then(|a| a.get(1))
            .and_then(Value::as_u64)
    };
    let Some(under) = under else {
        return false;
    };
    let Some((tab_idx, PaneKind::Leaf)) = find_pane(structure, pane) else {
        return false;
    };
    let unparked = unpark_pane(structure, under);
    if !unparked {
        return false;
    }
    let tab = &mut structure["tabs"][tab_idx];
    replace_leaf(&mut tab["root"], pane, under);
    rebind_pips(tab, pane, under);
    if tab["focus"].as_u64() == Some(pane) {
        tab["focus"] = json!(under);
    }
    true
}

fn unpark_pane(structure: &mut Value, under: u64) -> bool {
    let Some(spaces) = structure.get_mut("spaces").and_then(Value::as_array_mut) else {
        return false;
    };
    for space in spaces {
        let Some(park) = space.get_mut("park").and_then(Value::as_object_mut) else {
            continue;
        };
        let in_quiet = park
            .get("quiet")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(under)));
        let in_calling = park
            .get("calling")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(under)));
        if !in_quiet && !in_calling {
            continue;
        }
        if let Some(q) = park.get_mut("quiet").and_then(Value::as_array_mut) {
            q.retain(|v| v.as_u64() != Some(under));
        }
        if let Some(c) = park.get_mut("calling").and_then(Value::as_array_mut) {
            c.retain(|v| v.as_u64() != Some(under));
        }
        if let Some(l) = park.get_mut("labels").and_then(Value::as_array_mut) {
            l.retain(|pair| {
                pair.as_array()
                    .and_then(|a| a.first())
                    .and_then(Value::as_u64)
                    != Some(under)
            });
        }
        return true;
    }
    false
}

fn rebind_pips(tab: &mut Value, from: u64, to: u64) {
    if let Some(pips) = tab.get_mut("pips").and_then(Value::as_array_mut) {
        for p in pips {
            if p["owner"].as_u64() == Some(from) {
                p["owner"] = json!(to);
            }
        }
    }
}

fn splice_leaf(node: &mut Value, place: &SplitPlacement, a_ratio: f64) -> bool {
    if node.get("Leaf").and_then(Value::as_u64) == Some(place.origin) {
        let (a, b) = if place.dir.before() {
            (
                json!({ "Leaf": place.pane }),
                json!({ "Leaf": place.origin }),
            )
        } else {
            (
                json!({ "Leaf": place.origin }),
                json!({ "Leaf": place.pane }),
            )
        };
        *node = json!({
            "Split": {
                "id": place.split_id,
                "axis": place.dir.axis().as_str(),
                "ratio": a_ratio,
                "a": a,
                "b": b,
            }
        });
        return true;
    }
    if let Some(split) = node.get_mut("Split") {
        return splice_leaf(&mut split["a"], place, a_ratio)
            || splice_leaf(&mut split["b"], place, a_ratio);
    }
    false
}

fn replace_leaf(node: &mut Value, from: u64, to: u64) -> bool {
    if node.get("Leaf").and_then(Value::as_u64) == Some(from) {
        *node = json!({ "Leaf": to });
        return true;
    }
    if let Some(split) = node.get_mut("Split") {
        return replace_leaf(&mut split["a"], from, to) || replace_leaf(&mut split["b"], from, to);
    }
    false
}

/// Removes `pane` from a split tree containing at least 2 leaves, replacing
/// its parent split with its sibling subtree.
fn remove_leaf(node: &mut Value, pane: u64) -> Result<bool, String> {
    let Some(split) = node.get_mut("Split") else {
        return Ok(false);
    };
    if split["a"].get("Leaf").and_then(Value::as_u64) == Some(pane) {
        let sibling = split["b"].take();
        *node = sibling;
        return Ok(true);
    }
    if split["b"].get("Leaf").and_then(Value::as_u64) == Some(pane) {
        let sibling = split["a"].take();
        *node = sibling;
        return Ok(true);
    }
    if remove_leaf(&mut split["a"], pane)? {
        return Ok(true);
    }
    remove_leaf(&mut split["b"], pane)
}

fn split_a_ratio(dir: Dir, new_share: f64) -> f64 {
    let r = new_share.clamp(MIN_RATIO, MAX_RATIO);
    if dir.before() { r } else { 1.0 - r }
}

fn push_saved_pane(structure: &mut Value, id: u64, cwd: &str) {
    let entry = json!({
        "id": id,
        "cwd": cwd,
        "command": Value::Null,
    });
    if let Some(panes) = structure.get_mut("panes").and_then(Value::as_array_mut) {
        panes.push(entry);
    } else {
        structure["panes"] = json!([entry]);
    }
}

fn retain_saved_panes(structure: &mut Value, pane: u64) -> bool {
    let Some(panes) = structure.get_mut("panes").and_then(Value::as_array_mut) else {
        return false;
    };
    let before = panes.len();
    panes.retain(|p| p["id"].as_u64() != Some(pane));
    panes.len() != before
}

fn remember_recent(structure: &mut Value, space: u64, tab_id: u64) {
    let mut pairs: Vec<(u64, u64)> = structure
        .get("recent")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let a = p.as_array()?;
            Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?))
        })
        .filter(|&(s, _)| s != space)
        .collect();
    pairs.push((space, tab_id));
    pairs.sort_unstable();
    structure["recent"] = json!(pairs);
}

pub(super) fn tab_pips(tab: &Value) -> impl Iterator<Item = &Value> {
    tab.get("pips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

pub(super) fn tab_sheets(tab: &Value) -> impl Iterator<Item = &Value> {
    tab.get("sheets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_structure() -> Value {
        json!({
            "spaces": [{ "id": 1, "name": "Main", "extra_space": true }],
            "space": 1,
            "tabs": [{
                "id": 10,
                "space": 1,
                "name": null,
                "root": {
                    "Split": {
                        "id": 20,
                        "axis": "Row",
                        "ratio": 0.5,
                        "a": { "Leaf": 100 },
                        "b": {
                            "Split": {
                                "id": 21,
                                "axis": "Column",
                                "ratio": 0.4,
                                "a": { "Leaf": 101 },
                                "b": { "Leaf": 102 }
                            }
                        }
                    }
                },
                "focus": 100,
                "zoomed": false,
                "extra_tab": "keep-me"
            }],
            "active": 10,
            "panes": [
                { "id": 100, "cwd": "/tmp", "command": null, "extra_pane": 7 },
                { "id": 101, "cwd": "/tmp", "command": null },
                { "id": 102, "cwd": "/tmp", "command": null }
            ],
            "recent": [[1, 10]],
            "reveal": 100,
            "future_top": { "nested": 1 }
        })
    }

    #[test]
    fn neighbor_by_picks_largest_overlap_then_distance_then_reading_order() {
        let s = sample_structure();
        let root = &s["tabs"][0]["root"];
        // Pane 100 touches both 101 (h=0.4) and 102 (h=0.6) on its right -> 102 wins on overlap.
        assert_eq!(neighbor_by(root, 100, Dir::Right).unwrap(), Some(102));
        // Equal vertical split (0.5 / 0.5): equal overlap and equal distance -> first in reading order (101).
        let mut tied = s.clone();
        tied["tabs"][0]["root"]["Split"]["b"]["Split"]["ratio"] = json!(0.5);
        assert_eq!(
            neighbor_by(&tied["tabs"][0]["root"], 100, Dir::Right).unwrap(),
            Some(101)
        );
        // Edge stops cleanly.
        assert_eq!(neighbor_by(root, 100, Dir::Left).unwrap(), None);
        assert_eq!(neighbor_by(root, 101, Dir::Up).unwrap(), None);
        assert_eq!(neighbor_by(root, 101, Dir::Down).unwrap(), Some(102));
    }

    #[test]
    fn split_and_close_preserve_unknown_fields_and_clear_reveal() {
        let mut s = sample_structure();
        split_beside(
            &mut s,
            &SplitPlacement {
                origin: 100,
                pane: 103,
                split_id: 22,
                dir: Dir::Left,
                ratio: 0.3,
            },
            "/tmp",
        )
        .unwrap();
        assert!(s.get("reveal").is_none());
        assert_eq!(s["future_top"]["nested"], 1);
        assert_eq!(s["spaces"][0]["extra_space"], true);
        assert_eq!(s["tabs"][0]["extra_tab"], "keep-me");
        assert_eq!(s["panes"][0]["extra_pane"], 7);
        assert_eq!(
            s["tabs"][0]["root"]["Split"]["a"],
            json!({
                "Split": {
                    "id": 22,
                    "axis": "Row",
                    "ratio": 0.3,
                    "a": { "Leaf": 103 },
                    "b": { "Leaf": 100 }
                }
            })
        );
        assert!(close_pane(&mut s, 103).unwrap());
        assert_eq!(s["tabs"][0]["root"]["Split"]["a"], json!({ "Leaf": 100 }));
        assert_eq!(s["panes"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn close_uncovers_parked_pane_and_lands_pip_on_sole_leaf() {
        let mut s = json!({
            "spaces": [{
                "id": 1,
                "name": "Main",
                "park": { "quiet": [50], "calling": [], "labels": [[50, "old"]] }
            }],
            "space": 1,
            "tabs": [{
                "id": 10,
                "space": 1,
                "name": null,
                "root": { "Leaf": 51 },
                "focus": 51,
                "zoomed": false,
                "pips": [{ "pane": 60, "owner": 51, "corner": "BottomRight", "size": {"w": 480, "h": 280}, "raised": 2 }]
            }],
            "active": 10,
            "panes": [
                { "id": 50, "cwd": "/tmp", "command": null },
                { "id": 51, "cwd": "/tmp", "command": null },
                { "id": 60, "cwd": "/tmp", "command": null }
            ],
            "covers": [[51, 50]]
        });
        // Closing 51 uncovers 50 and rebinds PiP 60 to 50.
        assert!(close_pane(&mut s, 51).unwrap());
        assert_eq!(s["tabs"][0]["root"], json!({ "Leaf": 50 }));
        assert_eq!(s["tabs"][0]["focus"], 50);
        assert_eq!(s["tabs"][0]["pips"][0]["owner"], 50);
        assert!(
            s["spaces"][0]["park"]["quiet"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // Closing sole leaf 50 now lands PiP 60 as the tab's root.
        assert!(close_pane(&mut s, 50).unwrap());
        assert_eq!(s["tabs"][0]["root"], json!({ "Leaf": 60 }));
        assert_eq!(s["tabs"][0]["focus"], 60);
        assert!(s["tabs"][0]["pips"].as_array().unwrap().is_empty());
    }

    #[test]
    fn rejects_splits_past_max_depth_and_indivisible_workplane() {
        let mut node = json!({ "Leaf": 1 });
        for i in 0..MAX_DEPTH {
            node = json!({
                "Split": { "id": 100 + i, "axis": "Row", "ratio": 0.5, "a": node, "b": { "Leaf": 200 + i } }
            });
        }
        let mut s = json!({
            "spaces": [{ "id": 1, "name": "Main" }],
            "space": 1,
            "tabs": [{ "id": 10, "space": 1, "name": null, "root": node, "focus": 1, "zoomed": false }],
            "active": 10,
            "panes": [{ "id": 1, "cwd": "/tmp", "command": null }]
        });
        assert!(
            split_beside(
                &mut s,
                &SplitPlacement {
                    origin: 1,
                    pane: 999,
                    split_id: 998,
                    dir: Dir::Right,
                    ratio: 0.5,
                },
                "/tmp",
            )
            .is_err()
        );

        let mut wp = json!({
            "spaces": [{ "id": 1, "name": "Main" }],
            "space": 1,
            "tabs": [{ "id": 10, "space": 1, "name": null, "root": { "Leaf": 1 }, "focus": 1, "zoomed": false }],
            "active": 10,
            "panes": [{ "id": 1, "cwd": "/tmp", "command": null, "workplane": { "pan": [0, 0] } }]
        });
        assert!(
            split_beside(
                &mut wp,
                &SplitPlacement {
                    origin: 1,
                    pane: 2,
                    split_id: 3,
                    dir: Dir::Right,
                    ratio: 0.5,
                },
                "/tmp",
            )
            .is_err()
        );
    }

    #[test]
    fn move_beside_within_tab_keeps_focus_and_cross_space_drop_syncs_space() {
        let mut s = sample_structure();
        move_beside(
            &mut s,
            &SplitPlacement {
                origin: 101,
                pane: 100,
                split_id: 99,
                dir: Dir::Down,
                ratio: 0.5,
            },
        )
        .unwrap();
        assert_eq!(s["tabs"][0]["focus"], 100);

        let mut cross = json!({
            "spaces": [{ "id": 1, "name": "A" }, { "id": 2, "name": "B" }],
            "space": 1,
            "tabs": [
                { "id": 10, "space": 1, "name": null, "root": { "Leaf": 100 }, "focus": 100, "zoomed": false },
                { "id": 20, "space": 2, "name": null, "root": { "Leaf": 200 }, "focus": 200, "zoomed": false }
            ],
            "active": 10,
            "panes": [
                { "id": 100, "cwd": "/tmp", "command": null },
                { "id": 200, "cwd": "/tmp", "command": null }
            ]
        });
        move_beside(
            &mut cross,
            &SplitPlacement {
                origin: 200,
                pane: 100,
                split_id: 99,
                dir: Dir::Right,
                ratio: 0.5,
            },
        )
        .unwrap();
        assert_eq!(cross["active"], 20);
        assert_eq!(cross["space"], 2);
    }
}
