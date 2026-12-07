//! Program status (ADR 0021): the status records programs in terminal
//! buffers report with OSC 7501, kept per terminal buffer, and the records
//! each Neovim pane's terminal is to hold, from the terminal buffers it
//! shows the status of. `relay` writes them to a pane's terminal.

pub(crate) mod relay;
pub(crate) mod report;

use indexmap::IndexMap;

use crate::name::NAME;
use crate::nvim::windows::{BufWin, ProgramStatusEnd as End};
use report::{Change, Record};

/// Most status records a terminal buffer keeps: the spec's cap.
pub(crate) const BUFFER_CAP: usize = 256;
/// Most status records a Neovim pane's terminal is written, the most
/// recently updated: what any conforming terminal keeps (ADR 0021).
pub(crate) const PANE_CAP: usize = 64;

/// One status record of a terminal buffer.
#[derive(Debug, Clone)]
struct Stored {
    /// None for the root record.
    id: Option<String>,
    record: Record,
    /// When it was last updated, over every terminal buffer.
    seq: u64,
}

/// The status records of the terminal buffers, and the windows showing
/// them.
#[derive(Debug, Default)]
pub(crate) struct ProgramStatus {
    /// The records of each terminal buffer with a program status, least
    /// recently updated first.
    buffers: IndexMap<i64, Vec<Stored>>,
    /// Their windows, as last told.
    windows: Vec<BufWin>,
    /// The last update's number.
    seq: u64,
}

/// The status records a Neovim pane's terminal is to hold: each one's id,
/// None for the root record, and its report's body.
pub(crate) type Wanted = IndexMap<Option<String>, String>;

impl ProgramStatus {
    /// Terminal buffer `buf` reported `body`. One the spec ignores or
    /// discards changes nothing; the buffer has a program status all the
    /// same.
    pub(crate) fn report(&mut self, buf: i64, body: &[u8]) {
        let records = self.buffers.entry(buf).or_default();
        let Some(r) = report::parse(body) else {
            return;
        };
        match r.change {
            Change::Clear => match &r.id {
                None => records.clear(),
                Some(top) => records.retain(|s| !s.id.as_deref().is_some_and(|id| under(id, top))),
            },
            Change::Set(record) => {
                records.retain(|s| s.id != r.id);
                if records.len() == BUFFER_CAP {
                    records.remove(0);
                }
                self.seq += 1;
                records.push(Stored {
                    id: r.id,
                    record,
                    seq: self.seq,
                });
            }
        }
    }

    /// Terminal buffer `buf`'s program status ends as `end` says: a prompt
    /// or its program's exit drops its working, blocked and idle records;
    /// the buffer going drops them all, and forgets it.
    pub(crate) fn end(&mut self, buf: i64, end: End) {
        match end {
            End::Prompt | End::Exit => {
                if let Some(records) = self.buffers.get_mut(&buf) {
                    records.retain(|s| !s.record.state.ends_with_program());
                }
            }
            End::Gone => {
                self.buffers.shift_remove(&buf);
                self.windows.retain(|w| w.buf != buf);
            }
        }
    }

    /// The windows of the terminal buffers with a program status, as told.
    pub(crate) fn set_windows(&mut self, windows: Vec<BufWin>) {
        self.windows = windows;
    }

    /// The windows of the terminal buffers with status records.
    pub(crate) fn shown(&self) -> impl Iterator<Item = BufWin> + '_ {
        self.windows
            .iter()
            .copied()
            .filter(|w| self.buffers.get(&w.buf).is_some_and(|r| !r.is_empty()))
    }

    /// The status records a Neovim pane's terminal is to hold, showing the
    /// status of terminal buffers `bufs`: the root record, a copy of their
    /// most pressing root record; with one, its other records under their
    /// own ids, with several, every record of each under a segment of its
    /// own, `<name>-<buffer>`. At most `PANE_CAP`, the root record and the
    /// most recently updated: the root record first, the rest oldest first.
    /// None whose report, ended by `ESC \`, would break the spec's limits.
    pub(crate) fn wanted(&self, bufs: &[i64]) -> Wanted {
        let with: Vec<(i64, &Vec<Stored>)> = bufs
            .iter()
            .filter_map(|b| Some((*b, self.buffers.get(b).filter(|r| !r.is_empty())?)))
            .collect();
        let root = with
            .iter()
            .flat_map(|(_, rs)| rs.iter().filter(|s| s.id.is_none()))
            .map(|s| (s, s.record.body(None)))
            .filter(|(_, body)| report::fits(body))
            .max_by_key(|(s, _)| (s.record.state.rank(), s.seq));
        let mut rest: Vec<(String, String, u64)> = Vec::new();
        for (buf, records) in &with {
            for s in records.iter() {
                let id = if with.len() == 1 {
                    let Some(id) = &s.id else {
                        continue;
                    };
                    id.clone()
                } else {
                    let seg = format!("{NAME}-{buf}");
                    match &s.id {
                        None => seg,
                        Some(id) => format!("{seg}/{id}"),
                    }
                };
                let body = s.record.body(Some(&id));
                if report::is_id(&id) && report::fits(&body) {
                    rest.push((id, body, s.seq));
                }
            }
        }
        let mut out = Wanted::new();
        if let Some((_, body)) = root {
            out.insert(None, body);
        }
        rest.sort_by_key(|r| std::cmp::Reverse(r.2));
        rest.truncate(PANE_CAP - out.len());
        for (id, body, _) in rest.into_iter().rev() {
            out.insert(Some(id), body);
        }
        out
    }
}

/// Whether id `id` is `top` or beneath it.
pub(crate) fn under(id: &str, top: &str) -> bool {
    id.strip_prefix(top)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
