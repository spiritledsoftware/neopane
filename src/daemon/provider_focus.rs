//! Which terminal the pane provider has focused, as the daemon last saw or
//! asked (#92 decisions 10 and 19, #86 decision D8).
//!
//! The daemon asks `focus` through the focus queue (`asks.rs`). What the
//! pane provider then says has focus is the daemon's own focus landing while
//! a focus act is asked or waiting, and the user's move (or a
//! `focus_direction`'s) once none is: a pane provider tells nothing older
//! than the focus it answered, as Rex's revisions see to.
//!
//! The echo span is narrower: until the last focus act ends, and for 250 ms
//! after one that worked, a terminal's own focus-in report from a terminal
//! other than the one asked is taken for focus leaving it, not the user's
//! move, and keys typed into another terminal go to Neovim's current window.
//! A focus act that failed or was replaced brings no echo, so no span follows
//! it.
//!
//! A pane provider may hear focus move before it can tell where focus is:
//! the command runner's `events` line waits for a report, which waits
//! behind the layout acts, such as a new window's open (SPI-1190). It says
//! so (`heard`), and only then do these rules apply; a pane provider that
//! never does is followed as above:
//!
//! - **The hold.** A move heard to a terminal other than the ones known (the
//!   focus last said, and each asked since) parks the focus acts asked
//!   after it, the newest kept, until the pane provider tells where focus
//!   is (`reported`), or the hold's time is up: the user's move told then
//!   stands, and the focus parked is dropped; otherwise it is asked then.
//!   Before any focus is said, a line heard only says where focus starts,
//!   and holds nothing.
//! - **A move told as ours lands.** A report naming a terminal that isn't
//!   known tells the user's move: a pane provider that hears moves tells
//!   every focus change, so the focus it last said is where focus was. It
//!   is followed, and asked again once none lands (`take_reask`), unless a
//!   later move is heard or told first. Its own line may come late or
//!   never: a pane provider whose open swaps panes may move focus for a
//!   moment as it opens. A move heard as ours lands, to a terminal not
//!   known, is the user's too.
//! - **A pane closing.** A pane provider may move focus itself as a pane
//!   closes: nothing told within a close's reach is the user's move. A
//!   move heard less than 1 s after a pane closed starts no hold, and one
//!   told ends a hold a pane closed in, with a focus act parked, as no
//!   move; neither rule above
//!   holds for a focus act landing as a pane closed, or asked less than
//!   1 s after. A focus of the terminal that closed, parked or to ask
//!   again, is dropped: it can only fail.
//! - **Read again.** A report ignored as ours landed, while a move to a
//!   terminal not asked was heard, may have been the user's move back:
//!   focus is read again once none lands (`take_recheck`).

use std::time::{Duration, Instant};

use super::provider::TerminalId;

/// How long after a focus act worked terminals' focus-in reports are still
/// taken for echoes, and keys typed into another terminal rerouted.
pub(crate) const ECHO_MS: u64 = 250;

/// How long a move heard holds focus acts, at most, for the pane provider
/// to tell it, once nothing is in the way of the report that tells it.
pub(crate) const HOLD: Duration = Duration::from_millis(1000);

/// How long before a focus act is asked a pane that closed still counts
/// for it: a move told as it lands may be the pane provider's own.
pub(crate) const JUST_CLOSED: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProviderFocus {
    last: Last,
    hold: Option<Hold>,
    /// The user's move told as a focus act landed, to ask again once none
    /// does.
    reask: Option<TerminalId>,
    /// Whether the pane provider hears moves: it said it heard one.
    hears: bool,
    /// When a pane closed while no focus act landed, for the next one asked
    /// within 1 s.
    closed: Option<Instant>,
    /// Whether focus is to be read again once no focus act lands: a report
    /// was ignored while a move to a terminal not asked was heard.
    recheck: bool,
}

/// A move heard and not told yet.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hold {
    /// When its time is up, unless something in the way restarts it; None
    /// once the move was told.
    until: Option<Instant>,
    /// The newest focus act asked meanwhile.
    parked: Option<TerminalId>,
    /// Whether a pane closed meanwhile: the move told then may be the pane
    /// provider's own.
    closed: bool,
}

/// What the daemon last saw or asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Last {
    /// Nothing said or asked yet.
    #[default]
    Unknown,
    /// The pane provider said it has focused this terminal.
    Settled(TerminalId),
    /// The daemon asked it to focus `terminal`.
    Asked(Asked),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    terminal: TerminalId,
    /// Focus acts asked or waiting, in the order they were asked.
    in_flight: Vec<TerminalId>,
    /// Once none is, the echo span lasts until then, if the last worked.
    until: Option<Instant>,
    /// What a report may name without the user having moved: the focus
    /// said before the first, and each asked since; None if none was said.
    known: Option<Vec<TerminalId>>,
    /// Since the first of those in flight was asked.
    flight: Flight,
    /// Where focus was last settled, or the last focus act in this flight
    /// that succeeded, to fall back to if the flight ends in failure.
    fallback: Option<TerminalId>,
}

/// What happened since the first focus act still in flight was asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Flight {
    /// Each terminal asked.
    asked: Vec<TerminalId>,
    /// Each terminal the pane provider heard focus move to.
    heard: Vec<TerminalId>,
    /// Whether a report was ignored.
    ignored: bool,
    /// Whether a pane closed, as these landed or just before.
    closed: bool,
}

impl ProviderFocus {
    /// Whether the pane provider has focused `t`, or will once the focus
    /// asked lands: asking for it again would do nothing.
    pub(crate) fn has_focused(&self, t: &TerminalId) -> bool {
        match &self.last {
            Last::Unknown => false,
            Last::Settled(s) => s == t,
            Last::Asked(a) => a.terminal == *t,
        }
    }

    /// A focus act for `t` is asked, or waits its turn. It replaces any
    /// focus parked or to ask again: it's newer.
    pub(crate) fn asked(&mut self, t: TerminalId) {
        self.reask = None;
        let (mut in_flight, mut known, mut flight, fallback) = match std::mem::take(&mut self.last)
        {
            Last::Asked(a) if !a.in_flight.is_empty() => {
                (a.in_flight, a.known, a.flight, a.fallback)
            }
            Last::Asked(a) => (Vec::new(), a.known, Flight::default(), Some(a.terminal)),
            Last::Settled(s) => (
                Vec::new(),
                Some(vec![s.clone()]),
                Flight::default(),
                Some(s),
            ),
            Last::Unknown => (Vec::new(), None, Flight::default(), None),
        };
        if in_flight.is_empty() {
            self.recheck = false;
            flight.closed = self.closed.take().is_some();
        }
        if let Some(k) = known.as_mut().filter(|k| !k.contains(&t)) {
            k.push(t.clone());
        }
        flight.asked.push(t.clone());
        in_flight.push(t.clone());
        self.last = Last::Asked(Asked {
            terminal: t,
            in_flight,
            until: None,
            known,
            flight,
            fallback,
        });
    }

    /// A focus act for `t` ended: it worked if `done`, else it failed, fell
    /// back or was replaced by a newer one.
    pub(crate) fn ended(&mut self, t: &TerminalId, done: bool, now: Instant) {
        let Last::Asked(a) = &mut self.last else {
            return;
        };
        let Some(i) = a.in_flight.iter().position(|x| x == t) else {
            return;
        };
        a.in_flight.remove(i);
        if let Some(last) = a.in_flight.last() {
            if done {
                a.fallback = Some(t.clone());
            }
            a.terminal = last.clone();
            return;
        }
        let f = std::mem::take(&mut a.flight);
        self.recheck = f.ignored && f.heard.iter().any(|h| !f.asked.contains(h));
        if done {
            a.terminal = t.clone();
            a.until = Some(now + Duration::from_millis(ECHO_MS));
        } else {
            self.last = match a.fallback.take() {
                Some(prev) => Last::Settled(prev),
                None => Last::Unknown,
            };
        }
    }

    /// The pane provider says it has focused `t`. Whether that's the user
    /// moving focus, for the daemon to follow: not the first report, which
    /// only tells where focus starts, nor one of what it was already known to
    /// have, nor one while a focus act of the daemon's is still landing,
    /// unless it names a terminal not known, and the pane provider hears
    /// moves, and no pane closed as it landed or just before. Told when none
    /// lands it ends the hold, never as the user's move if a pane closed
    /// meanwhile and a focus is parked; the user's drops the focus parked
    /// or to ask again.
    pub(crate) fn reported(&mut self, t: &TerminalId) -> bool {
        let user = match &mut self.last {
            Last::Unknown => false,
            Last::Settled(s) => s != t,
            Last::Asked(a) if !a.in_flight.is_empty() => {
                let unknown = a.known.as_ref().is_some_and(|k| !k.contains(t));
                if !(unknown && self.hears && !a.flight.closed) {
                    a.flight.ignored = true;
                    return false;
                }
                // still landing: settled once nothing more is asked
                self.reask = None;
                return true;
            }
            Last::Asked(a) => a.terminal != *t,
        };
        // ending a hold a pane closed in, with a focus parked: perhaps the
        // pane provider's own move; with none parked, followed as on main
        let user = user
            && !self
                .hold
                .as_ref()
                .is_some_and(|h| h.closed && h.parked.is_some());
        self.last = Last::Settled(t.clone());
        self.recheck = false;
        self.ends_hold(user);
        user
    }

    /// The hold ends: told, with the user's move if `user`, which drops
    /// what was parked or to ask again.
    fn ends_hold(&mut self, user: bool) {
        if user {
            self.hold = None;
            self.reask = None;
        } else if let Some(h) = &mut self.hold {
            h.until = None;
        }
    }

    /// Whether the pane provider last said it has focused `t`.
    pub(crate) fn settled_on(&self, t: &TerminalId) -> bool {
        matches!(&self.last, Last::Settled(s) if s == t)
    }

    /// Whether a focus act is asked or waiting.
    pub(crate) fn landing(&self) -> bool {
        matches!(&self.last, Last::Asked(a) if !a.in_flight.is_empty())
    }

    /// Whether a focus act is asked or waiting, or one worked less than
    /// 250 ms ago: the echo span.
    pub(crate) fn unanswered(&self, now: Instant) -> bool {
        match &self.last {
            Last::Asked(a) => !a.in_flight.is_empty() || a.until.is_some_and(|u| now < u),
            _ => false,
        }
    }

    /// The terminals a report may name without the user having moved.
    fn known(&self) -> Option<&[TerminalId]> {
        match &self.last {
            Last::Unknown => None,
            Last::Settled(s) => Some(std::slice::from_ref(s)),
            Last::Asked(a) => a.known.as_deref(),
        }
    }

    /// The pane provider heard focus move to `t`, at `now`, and will tell
    /// where focus is once it has read it: whether that is the user's move,
    /// for the daemon to follow and ask again once none lands, being to a
    /// terminal not known as one lands, which may undo it, unless a pane
    /// closed as it landed or just before. Otherwise, unless `t` is known,
    /// no focus was said yet, or a pane closed less than 1 s ago, the hold
    /// starts, or starts again. A focus to
    /// ask again yields to it, unless `t` is that or one asked.
    pub(crate) fn heard(&mut self, t: &TerminalId, now: Instant) -> bool {
        self.hears = true;
        self.forget_closed(now);
        if let Last::Asked(a) = &mut self.last
            && !a.in_flight.is_empty()
        {
            a.flight.heard.push(t.clone());
        }
        let ours = match &self.last {
            Last::Asked(a) => a.flight.asked.contains(t),
            _ => false,
        };
        if self.reask.as_ref().is_some_and(|r| r != t) && !ours {
            self.reask = None;
        }
        if !self.known().is_some_and(|k| !k.contains(t)) {
            return false;
        }
        if let Last::Asked(a) = &self.last
            && !a.in_flight.is_empty()
        {
            return !a.flight.closed;
        }
        // a pane closed less than 1 s ago: the move may be the pane
        // provider's own
        if self.closed.is_some() {
            return false;
        }
        let parked = self.hold.take().and_then(|h| h.parked);
        self.hold = Some(Hold {
            until: Some(now + HOLD),
            parked,
            closed: false,
        });
        false
    }

    /// Whether the hold holds focus acts at `now`.
    pub(crate) fn is_holding(&self, now: Instant) -> bool {
        self.hold
            .as_ref()
            .and_then(|h| h.until)
            .is_some_and(|u| now < u)
    }

    /// When the hold's time is up, if one holds.
    pub(crate) fn hold_due(&self) -> Option<Instant> {
        self.hold.as_ref().and_then(|h| h.until)
    }

    /// Something in the way of the report that ends the hold went on at
    /// `now`: its time starts again.
    pub(crate) fn restart_hold(&mut self, now: Instant) {
        if let Some(u) = self.hold.as_mut().and_then(|h| h.until.as_mut()) {
            *u = (*u).max(now + HOLD);
        }
    }

    /// Parks a focus act for `t` if the hold holds at `now`, in place of
    /// any parked before: whether it did. Otherwise a hold over goes, with
    /// what it parked. Either way no focus is asked again: `t` is newer.
    pub(crate) fn park(&mut self, t: &TerminalId, now: Instant) -> bool {
        self.reask = None;
        self.forget_closed(now);
        if self.is_holding(now) {
            if let Some(h) = &mut self.hold {
                h.parked = Some(t.clone());
            }
            return true;
        }
        self.hold = None;
        false
    }

    /// The focus act parked, once the hold has ended at `now`, to be asked:
    /// none if the user's move was told.
    pub(crate) fn take_parked(&mut self, now: Instant) -> Option<TerminalId> {
        if self.is_holding(now) {
            return None;
        }
        self.hold.take().and_then(|h| h.parked)
    }

    /// The user's move to `t`, told as a focus act lands: asked again once
    /// none does. Told when none lands, there is nothing to undo it.
    pub(crate) fn ask_again(&mut self, t: TerminalId) {
        if self.landing() {
            self.reask = Some(t);
        }
    }

    /// Terminal `t` closes: a focus of it parked or to ask again is
    /// dropped, as it can only fail (SPI-1259).
    pub(crate) fn terminal_closes(&mut self, t: &TerminalId) {
        if let Some(h) = &mut self.hold {
            h.parked.take_if(|p| p == t);
        }
        self.reask.take_if(|r| r == t);
    }

    /// A pane closed at `now`: the pane provider may move focus itself.
    pub(crate) fn pane_closed(&mut self, now: Instant) {
        if let Last::Asked(a) = &mut self.last
            && !a.in_flight.is_empty()
        {
            a.flight.closed = true;
        }
        // and for what's told after it lands, less than 1 s on
        self.closed = Some(now);
        if let Some(h) = &mut self.hold {
            h.closed = true;
        }
    }

    /// A pane that closed 1 s or more before `now` no longer counts.
    fn forget_closed(&mut self, now: Instant) {
        if self.closed.is_some_and(|c| now >= c + JUST_CLOSED) {
            self.closed = None;
        }
    }

    /// The focus to ask again, once none lands.
    pub(crate) fn take_reask(&mut self) -> Option<TerminalId> {
        if self.landing() {
            return None;
        }
        self.reask.take()
    }

    /// Whether focus is to be read again, now that none lands: a report
    /// was ignored as one landed, while a move to a terminal not asked was
    /// heard. Asked once.
    pub(crate) fn take_recheck(&mut self) -> bool {
        if self.landing() {
            return false;
        }
        std::mem::take(&mut self.recheck)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> TerminalId {
        TerminalId::from(s)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn only_the_last_of_two_focus_acts_settles() {
        let (mut f, now) = (ProviderFocus::default(), Instant::now());
        f.reported(&t("o"));
        f.asked(t("a"));
        f.asked(t("b"));
        f.ended(&t("a"), true, now);
        // the first one's landing, while the second is out
        assert!(!f.reported(&t("a")));
        assert!(f.has_focused(&t("b")));
        f.ended(&t("b"), true, now);
        assert!(!f.reported(&t("b")));
        assert!(f.settled_on(&t("b")));
    }

    #[test]
    fn normal_replacement_tracks_the_newest_target() {
        let (mut r, now) = (ProviderFocus::default(), Instant::now());
        r.reported(&t("o"));
        r.asked(t("a"));
        r.asked(t("b"));
        r.asked(t("c"));
        r.ended(&t("b"), false, now);
        r.ended(&t("a"), true, now);
        assert!(r.has_focused(&t("c")));
        r.ended(&t("c"), true, now);
        assert!(r.has_focused(&t("c")));
        assert!(!r.reported(&t("c")));
        assert!(r.settled_on(&t("c")));
    }

    #[test]
    fn a_focus_asked_after_a_move_was_heard_is_parked_and_yields_to_the_users_move() {
        let (mut f, now) = (ProviderFocus::default(), Instant::now());
        f.reported(&t("a"));
        // the user moves to c; the pane provider hears it, to tell once read
        f.heard(&t("c"), now);
        assert!(f.is_holding(now));
        assert!(f.park(&t("b"), now));
        assert_eq!(None, f.take_parked(now));
        // told: the user's move, which the focus parked yields to
        assert!(f.reported(&t("c")));
        assert!(!f.is_holding(now));
        assert_eq!(None, f.take_parked(now));
        assert!(f.settled_on(&t("c")));
    }

    #[test]
    fn a_move_as_ours_lands_after_a_pane_closed_as_it_did_or_just_before_isnt_the_users() {
        let (mut f, now) = (ProviderFocus::default(), Instant::now());
        f.reported(&t("a"));
        f.heard(&t("a"), now);
        // closed as ours lands: the pane provider may have moved focus
        f.asked(t("b"));
        f.pane_closed(now);
        assert!(!f.heard(&t("c"), now));
        assert!(!f.reported(&t("c")));
        f.ended(&t("b"), true, now);
        f.reported(&t("b"));
        // closed just before ours was asked
        f.pane_closed(now);
        assert!(!f.park(&t("d"), now + JUST_CLOSED - ms(1)));
        f.asked(t("d"));
        assert!(!f.heard(&t("e"), now + JUST_CLOSED - ms(1)));
        assert!(!f.reported(&t("e")));
        f.ended(&t("d"), true, now);
        f.reported(&t("d"));
        // closed 1 s before: as without a close
        f.pane_closed(now);
        assert!(!f.park(&t("g"), now + JUST_CLOSED));
        f.asked(t("g"));
        assert!(f.heard(&t("h"), now + JUST_CLOSED));
        assert!(f.reported(&t("h")));
    }

    #[test]
    fn failed_focus_reverts_to_settled() {
        let now = Instant::now();
        // reporting the previously settled terminal is not a user move
        let mut f = ProviderFocus::default();
        f.reported(&t("t1"));
        f.asked(t("t2"));
        f.ended(&t("t2"), false, now);
        assert!(!f.has_focused(&t("t2")));
        assert!(!f.reported(&t("t1")));

        // reporting another terminal (or the failed target itself) is a user move
        for moved in ["t3", "t2"] {
            let mut f = ProviderFocus::default();
            f.reported(&t("t1"));
            f.asked(t("t2"));
            f.ended(&t("t2"), false, now);
            assert!(f.reported(&t(moved)));
        }
    }

    #[test]
    fn failed_focus_keeps_earlier_succeeded_act_in_flight() {
        let now = Instant::now();
        let mut f = ProviderFocus::default();
        f.reported(&t("t1"));
        f.asked(t("t3"));
        f.asked(t("t1"));
        f.ended(&t("t3"), true, now);
        f.ended(&t("t1"), false, now);
        assert!(!f.has_focused(&t("t1")));
        assert!(!f.reported(&t("t3")));

        let mut f = ProviderFocus::default();
        f.reported(&t("t1"));
        f.asked(t("t3"));
        f.asked(t("t1"));
        f.ended(&t("t3"), true, now);
        f.ended(&t("t1"), false, now);
        assert!(f.reported(&t("t1")));
    }

    #[test]
    fn failed_focus_from_unknown_returns_to_unknown() {
        let (mut f, now) = (ProviderFocus::default(), Instant::now());
        f.asked(t("t1"));
        f.ended(&t("t1"), false, now);
        assert!(!f.has_focused(&t("t1")));
        assert!(!f.reported(&t("t2")));
        assert!(f.settled_on(&t("t2")));
    }
}
