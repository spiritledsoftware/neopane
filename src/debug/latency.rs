//! `debug-latency LOG`, a hidden command: reads the traces in a daemon log
//! taken at `<NAME>_LOG=debug`, and prints N, the median and the 95th
//! percentile of each latency criterion, L1 to L9 (`docs/latency.md`).
//!
//! A trace line is `<name> trace <point> <id> <t> [<from>]`, times in
//! nanoseconds of the monotonic clock. Other lines are skipped, and so is the
//! name, so a log from before a rename reads the same.

use std::ffi::OsStr;

use super::Result;
use crate::log::Point;

/// A start further back than this pairs with nothing: it was for something else.
const WINDOW_NS: u64 = 1_000_000_000;

/// A key read this soon before a move to another tab page made the move.
const MOVE_KEY_NS: u64 = 100_000_000;

pub fn run(path: &OsStr) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let traces = parse(&String::from_utf8_lossy(&bytes));
    print!("{}", report(&measure(&traces)));
    Ok(())
}

/// One trace line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Trace {
    pub point: Point,
    pub id: u64,
    pub t: u64,
    /// For input: when its read came.
    pub from: Option<u64>,
}

/// The traces in `log`, in time order.
pub(crate) fn parse(log: &str) -> Vec<Trace> {
    let mut out: Vec<Trace> = log.lines().filter_map(parse_line).collect();
    // stable: the daemon's own are in order already
    out.sort_by_key(|t| t.t);
    out
}

fn parse_line(line: &str) -> Option<Trace> {
    let mut words = line.split_ascii_whitespace();
    let _name = words.next()?;
    if words.next()? != "trace" {
        return None;
    }
    let point = Point::from_tag(words.next()?)?;
    let id = words.next()?.parse().ok()?;
    let t = words.next()?.parse().ok()?;
    let from = match words.next() {
        Some(w) => Some(w.parse().ok()?),
        None => None,
    };
    Some(Trace { point, id, t, from })
}

/// A criterion's samples, in nanoseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Criterion {
    pub name: &'static str,
    pub what: &'static str,
    pub samples: Vec<u64>,
}

/// Each criterion's samples in `traces`, which are in time order.
pub(crate) fn measure(traces: &[Trace]) -> Vec<Criterion> {
    let c = |name, what, samples| Criterion {
        name,
        what,
        samples,
    };
    vec![
        c(
            "L1",
            "split asked -> first frame in the new pane",
            pair(traces, Point::Split, Point::Frame, By::Id),
        ),
        c(
            "L2 focus",
            "key read -> focus request written",
            key_to_focus(traces),
        ),
        c(
            "L2 next",
            "key held behind a window switch read -> its nvim_input written",
            latencies(traces, Point::HeldInput),
        ),
        c(
            "L3",
            "another tab page's pane made current -> last pane's frame written",
            tab_move_to_last_frame(traces),
        ),
        c(
            "L4",
            "key read -> nvim_input written",
            latencies(traces, Point::Input),
        ),
        c(
            "L5",
            "terminal resize received -> window resize sent",
            pair(traces, Point::Resize, Point::ResizeSent, By::Id),
        ),
        c("L6 first", "exec -> first frame", exec_to_frames(traces, 1)),
        c(
            "L6 second",
            "exec -> second pane's first frame",
            exec_to_frames(traces, 2),
        ),
        c(
            "L7",
            "accept -> find confirmed",
            pair(traces, Point::Accept, Point::Found, By::Id),
        ),
        c(
            "L8",
            "placement asked -> last placement answered",
            pair(traces, Point::Place, Point::Placed, By::Order),
        ),
        c(
            "L9",
            "hello received -> accepted",
            pair(traces, Point::Hello, Point::Accepted, By::Id),
        ),
    ]
}

/// A key's latency: its read to its `nvim_input`.
fn input_latency(t: &Trace) -> Option<u64> {
    t.from.map(|f| t.t.saturating_sub(f))
}

fn is_input(t: &Trace) -> bool {
    t.point == Point::Input || t.point == Point::HeldInput
}

/// Which `end` a `start` pairs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// The first with its id.
    Id,
    /// The first.
    Order,
}

/// From each `start` to the first `end` after it, of its id if `by` says,
/// unless another such `start` comes first.
fn pair(traces: &[Trace], start: Point, end: Point, by: By) -> Vec<u64> {
    let mut out = Vec::new();
    for (i, s) in traces.iter().enumerate() {
        if s.point != start {
            continue;
        }
        for e in &traces[i + 1..] {
            if by == By::Id && e.id != s.id {
                continue;
            }
            if e.point == end {
                out.push(e.t - s.t);
                break;
            }
            if e.point == start {
                break;
            }
        }
    }
    out
}

/// The latencies of the keys traced at `point`: each read to its `nvim_input`.
fn latencies(traces: &[Trace], point: Point) -> Vec<u64> {
    traces
        .iter()
        .filter(|t| t.point == point)
        .filter_map(input_latency)
        .collect()
}

/// From the read of the last key read before each focus request, within
/// the window, to the request: a key Neovim switched windows for, such as
/// `<C-w>w`'s, written before it, or one typed into another pane, held
/// behind the switch it made and written after it. Each key counts once.
fn key_to_focus(traces: &[Trace]) -> Vec<u64> {
    let mut used = vec![false; traces.len()];
    let mut out = Vec::new();
    for f in traces.iter().filter(|f| f.point == Point::Focus) {
        let key = (0..traces.len())
            .filter(|&k| is_input(&traces[k]))
            .filter_map(|k| Some((k, traces[k].from?)))
            .filter(|&(_, read)| read <= f.t)
            .max_by_key(|&(_, read)| read);
        let Some((k, read)) = key else {
            continue;
        };
        if used[k] || f.t - read > WINDOW_NS {
            continue;
        }
        used[k] = true;
        out.push(f.t - read);
    }
    out
}

/// From each move to another tab page's pane to the last frame written before
/// the next key or move, within the window. A move made by a key, such as
/// `gt`, is traced once Neovim says so, after it has drawn: it's timed from
/// the key's read.
fn tab_move_to_last_frame(traces: &[Trace]) -> Vec<u64> {
    let mut out = Vec::new();
    for (i, m) in traces.iter().enumerate() {
        if m.point != Point::TabMove {
            continue;
        }
        let key = (0..i).rev().find(|&k| is_input(&traces[k]));
        let (from, start) = match key.and_then(|k| Some((k, traces[k].from?))) {
            Some((k, read)) if m.t.saturating_sub(read) <= MOVE_KEY_NS => (k, read),
            _ => (i, m.t),
        };
        let last = traces[from + 1..]
            .iter()
            .enumerate()
            .take_while(|&(j, e)| {
                let other_move = e.point == Point::TabMove && from + 1 + j != i;
                !is_input(e) && !other_move && e.t.saturating_sub(start) <= WINDOW_NS
            })
            .filter(|(_, e)| e.point == Point::Frame)
            .last();
        out.extend(last.map(|(_, e)| e.t.saturating_sub(start)));
    }
    out
}

/// From each launch to the first frame of the `nth` pane to get one, before
/// the next launch.
fn exec_to_frames(traces: &[Trace], nth: usize) -> Vec<u64> {
    let mut out = Vec::new();
    for (i, x) in traces.iter().enumerate() {
        if x.point != Point::Exec {
            continue;
        }
        let mut panes: Vec<u64> = Vec::new();
        for e in traces[i + 1..]
            .iter()
            .take_while(|e| e.point != Point::Exec)
        {
            if e.point != Point::Frame || panes.contains(&e.id) {
                continue;
            }
            panes.push(e.id);
            if panes.len() == nth {
                out.push(e.t - x.t);
                break;
            }
        }
    }
    out
}

/// N, the median and the 95th percentile (nearest rank) of some samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stats {
    pub n: usize,
    pub median: u64,
    pub p95: u64,
}

/// None for no samples.
pub(crate) fn stats(samples: &[u64]) -> Option<Stats> {
    let n = samples.len();
    if n == 0 {
        return None;
    }
    let mut s = samples.to_vec();
    s.sort_unstable();
    let median = if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2
    };
    // the smallest sample at least 95% of them are no greater than
    let p95 = s[(n * 95).div_ceil(100) - 1];
    Some(Stats { n, median, p95 })
}

/// The table: a row per criterion, times in milliseconds.
pub(crate) fn report(criteria: &[Criterion]) -> String {
    let mut out = format!(
        "{:<10} {:>5} {:>10} {:>10}  {}\n",
        "criterion", "N", "median ms", "p95 ms", "timed"
    );
    for c in criteria {
        let (n, median, p95) = match stats(&c.samples) {
            Some(s) => (s.n.to_string(), ms(s.median), ms(s.p95)),
            None => ("0".to_string(), "-".to_string(), "-".to_string()),
        };
        out.push_str(&format!(
            "{:<10} {:>5} {:>10} {:>10}  {}\n",
            c.name, n, median, p95, c.what
        ));
    }
    out
}

fn ms(ns: u64) -> String {
    format!("{:.3}", ns as f64 / 1e6)
}
