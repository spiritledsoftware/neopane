//! What a Neovim pane's terminal holds of the program status neopane
//! writes it: the reports that bring it to the records it is to hold,
//! only what changed, and the reports that clear it again, for the undo
//! bytes.

use super::report::{clear_body, sequence};
use super::{Wanted, under};
use crate::attach::UNDO_LIMIT;

/// The status records written to one terminal.
#[derive(Debug, Default)]
pub(crate) struct Written {
    /// What it holds: each record's id, None for the root record, and its
    /// report's body.
    held: Wanted,
    /// It is cleared whole: a root record was written to it once, making
    /// its whole record set neopane's to clear, or the clears of `tops`
    /// grew past what a `u` holds.
    clear_all: bool,
    /// The top segment of every id written to it, first written first:
    /// what it may hold still, had a clear been dropped. Empty once
    /// `clear_all`.
    tops: Vec<String>,
    /// How many bytes the clears of `tops` take.
    tops_len: usize,
    /// Reports written may have been dropped: it is written in full next.
    unknown: bool,
}

impl Written {
    /// The reports that bring the terminal from what it holds to
    /// `wanted`, which it holds after: a record changed or new, each
    /// record gone cleared, where all of a top segment's records go by
    /// one clear of it. A root record gone clears everything first;
    /// reports perhaps dropped clear what the undo bytes would first.
    pub(crate) fn update(&mut self, wanted: &Wanted) -> Vec<u8> {
        let mut out = Vec::new();
        if self.unknown {
            out = self.clears(usize::MAX);
            self.held.clear();
        } else if self.held.contains_key(&None) && !wanted.contains_key(&None) {
            out = sequence(&clear_body(None));
            self.held.clear();
        }
        self.unknown = false;
        // the ids to clear, none beneath another
        let mut clears: Vec<&str> = Vec::new();
        for id in self.held.keys().flatten() {
            if wanted.contains_key(&Some(id.clone())) {
                continue;
            }
            let top = top_of(id);
            let kept_under_top = wanted.keys().flatten().any(|d| under(d, top));
            let clear = if kept_under_top { id.as_str() } else { top };
            if !clears.iter().any(|c| under(clear, c)) {
                clears.retain(|c| !under(c, clear));
                clears.push(clear);
            }
        }
        for c in &clears {
            out.extend(sequence(&clear_body(Some(c))));
        }
        for (id, body) in wanted {
            let cleared = id
                .as_deref()
                .is_some_and(|id| clears.iter().any(|c| under(id, c)));
            if cleared || self.held.get(id) != Some(body) {
                out.extend(sequence(body));
            }
        }
        self.clear_all |= wanted.contains_key(&None);
        for id in wanted.keys().flatten() {
            let top = top_of(id);
            if self.clear_all || self.tops.iter().any(|t| t == top) {
                continue;
            }
            self.tops.push(top.to_string());
            self.tops_len += sequence(&clear_body(Some(top))).len();
            self.clear_all = self.tops_len > UNDO_LIMIT;
        }
        if self.clear_all {
            self.tops.clear();
            self.tops_len = 0;
        }
        self.held = wanted.clone();
        out
    }

    /// What the terminal holds.
    #[cfg(test)]
    pub(crate) fn held(&self) -> &Wanted {
        &self.held
    }

    /// Reports written may have been dropped, as frames are: the next
    /// `update` clears what the undo bytes would and writes it all again.
    pub(crate) fn forget(&mut self) {
        self.unknown = true;
    }

    /// The reports that clear what was written, for the undo bytes, in
    /// `room` bytes at most: once a root record was written, or the clears
    /// of the top segments written grew past what a `u` holds, one clear of
    /// everything; else one clear of each top segment ever written, or, if
    /// those don't fit, one clear of everything. They change only as a
    /// report is written.
    pub(crate) fn clears(&self, room: usize) -> Vec<u8> {
        let everything = sequence(&clear_body(None));
        if self.clear_all {
            return everything;
        }
        let out: Vec<u8> = self
            .tops
            .iter()
            .flat_map(|t| sequence(&clear_body(Some(t))))
            .collect();
        if out.len() > room { everything } else { out }
    }
}

/// The top segment of id `id`.
fn top_of(id: &str) -> &str {
    id.split('/').next().unwrap_or(id)
}
