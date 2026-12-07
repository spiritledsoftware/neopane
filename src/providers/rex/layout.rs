//! Reads Rex's session view, the per-window JSON list, into a `LiveLayout`:
//! one layout area per Rex window, holding every block Rex placed in it
//! with its rect. It knows nothing of our panes.

use serde_json::Value;

use super::bounds::LAYER_FRAME;
use crate::daemon::live_layout::{LayoutArea, LiveLayout, PlacedTerminal};
use crate::daemon::provider::TerminalId;
use crate::rex::{client, ids};

/// The cells of a Rex floating pane's frame at each edge: left, top, right,
/// bottom. `LAYER_FRAME`'s cells across and down, the lesser half before.
pub(crate) const FRAME_INSET: [u16; 4] = {
    let [across, down] = LAYER_FRAME;
    let (left, top) = (across.div_euclid(2), down.div_euclid(2));
    [
        left as u16,
        top as u16,
        (across - left) as u16,
        (down - top) as u16,
    ]
};

/// The focused block of a view's active window, if it has a good one.
pub(crate) fn focused_block(snapshot: &Value) -> Option<String> {
    let active_id = client::get_str(snapshot, "active_window_id")?;
    let Value::Array(windows) = client::get(snapshot, "windows")? else {
        return None;
    };
    let win = windows
        .iter()
        .find(|w| client::get_str(*w, "window_id") == Some(active_id))?;
    let block = ids::block(client::get_str(win, "focused_block_id")?.as_bytes()).ok()?;
    Some(String::from_utf8_lossy(&block).into_owned())
}

/// The layout `wins` says, its focused block being `current`. A block in
/// `float_blocks`, opened for a float group, is placed at its floating
/// layer's bounds, frame and all, with the frame as its inset.
pub(crate) fn read(
    wins: &[Value],
    current: Option<&str>,
    float_blocks: &[TerminalId],
) -> LiveLayout {
    let mut l = LiveLayout {
        areas: Vec::new(),
        current: current.map(TerminalId::from),
    };
    for (i, w) in wins.iter().enumerate() {
        let Some(Value::Array(layers)) = client::get(w, "layers") else {
            continue;
        };
        let mut terminals = Vec::new();
        for layer in layers {
            let floating = client::get_str(layer, "kind").unwrap_or("") != "tiled";
            let mut found = Vec::new();
            if let Some(node) = client::get(layer, "layout") {
                read_rects(node, &mut found);
            }
            let framed = floating
                .then(|| framed_block(layer, float_blocks))
                .flatten();
            if let Some((block, _)) = &framed {
                found.retain(|(b, _)| b != block);
            }
            terminals.extend(found.into_iter().map(|(b, rect)| PlacedTerminal {
                terminal: TerminalId::from(b.as_str()),
                rect,
                floating,
                inset: [0; 4],
            }));
            if let Some((block, bounds)) = framed {
                terminals.push(PlacedTerminal {
                    terminal: TerminalId::from(block.as_str()),
                    rect: bounds,
                    floating,
                    inset: FRAME_INSET,
                });
            }
        }
        if terminals.is_empty() {
            continue;
        }
        let id = match client::get_str(w, "window_id") {
            Some(id) => id.to_string(),
            // never one of Rex's ids
            None => format!("#{i}"),
        };
        l.areas.push(LayoutArea { id, terminals });
    }
    l
}

/// Where two blocks are in one of Rex's splits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sides {
    /// The split is side by side, `horizontal` in Rex's words.
    pub side_by_side: bool,
    /// The first block asked for is the split's `before`.
    pub first_before: bool,
}

/// How blocks `a` and `b` split their room in the layouts of `wins`, Rex's
/// windows in a view, if they are the two sides of one split: None when
/// either is a split itself, or they're in no split together.
pub(crate) fn sides(wins: &[Value], a: &str, b: &str) -> Option<Sides> {
    for w in wins {
        let Some(Value::Array(layers)) = client::get(w, "layers") else {
            continue;
        };
        for layer in layers {
            if let Some(found) = client::get(layer, "layout").and_then(|n| sides_in(n, a, b)) {
                return Some(found);
            }
        }
    }
    None
}

fn sides_in(node: &Value, a: &str, b: &str) -> Option<Sides> {
    let split = client::get(node, "split")?;
    let (before, after) = (client::get(split, "before")?, client::get(split, "after")?);
    let leaves = (
        client::get_str(before, "block_id"),
        client::get_str(after, "block_id"),
    );
    let side_by_side = client::get_str(split, "direction") != Some("vertical");
    if leaves == (Some(a), Some(b)) || leaves == (Some(b), Some(a)) {
        return Some(Sides {
            side_by_side,
            first_before: leaves.0 == Some(a),
        });
    }
    sides_in(before, a, b).or_else(|| sides_in(after, a, b))
}

/// The first block of floating layer `layer`, if it's one of `float_blocks`,
/// and the layer's bounds, if it has them whole.
fn framed_block(layer: &Value, float_blocks: &[TerminalId]) -> Option<(String, [f64; 4])> {
    let bounds = rect4(client::get(layer, "bounds"))?;
    let Some(Value::Array(blocks)) = client::get(layer, "blocks") else {
        return None;
    };
    let block = client::get_str(blocks.first()?, "block_id")?;
    float_blocks
        .iter()
        .any(|t| t.as_str() == block)
        .then(|| (block.to_string(), bounds))
}

/// Finds the blocks under layout node `node` that have rects.
fn read_rects(node: &Value, out: &mut Vec<(String, [f64; 4])>) {
    match node {
        Value::Object(o) => {
            if let Some(b) = client::str(o.get("block_id"))
                && let Some(r) = rect4(o.get("rect"))
            {
                out.push((b.to_string(), r));
            }
            for v in o.values() {
                read_rects(v, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                read_rects(x, out);
            }
        }
        _ => {}
    }
}

/// `[x, y, w, h]` as fractions.
fn rect4(v: Option<&Value>) -> Option<[f64; 4]> {
    let Some(Value::Array(a)) = v else {
        return None;
    };
    if a.len() != 4 {
        return None;
    }
    let mut out = [0.0; 4];
    for (x, o) in a.iter().zip(out.iter_mut()) {
        // a number std.json read as a float or an integer; it kept others as strings
        let Value::Number(n) = x else {
            return None;
        };
        *o = if n.is_f64() {
            n.as_f64()?
        } else {
            n.as_i64()? as f64
        };
    }
    Some(out)
}
