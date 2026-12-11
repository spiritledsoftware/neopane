//! Acts: the asks the daemon makes of its pane provider, and what becomes of
//! them (#92 decision 4, ADR 0006).
//!
//! An act whose capability the pane provider lacks, or was found not to
//! support, falls back at once; any other is asked. Layout acts go one at a
//! time, each asked only once the one before is answered or timed out. Focus
//! acts have their own queue: one running and at most one waiting, a newer
//! one replacing it, as only the last place focus goes matters. An
//! ask that is unsupported marks its capability so; one that fails or times
//! out falls back, the first failure of each capability warning in Neovim,
//! unless it focused a terminal that closed meanwhile: that one can only
//! fail, and a focus waiting for one that closes is dropped.
//! A terminal id answered too late is closed.
//!
//! `Asks` only keeps the books: what the daemon has to do about each, it
//! reads as `Step`s.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::provider::{
    Answer, Ask, AskId, Capability, CapabilitySet, Outcome, PaneProvider, TerminalId,
};
use crate::log::{log_info, log_warn};
use crate::name::NAME;
use crate::util::seconds;

/// Most characters of a failure's reason a warning shows (#93 decision 20).
const WHY_MAX: usize = 200;

/// What the daemon has to do about an act.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// It worked: what was asked, and the answer.
    Done(Ask, Answer),
    /// It can't be done: do what the daemon does without it.
    FallBack(Ask),
    /// A `find` that failed or timed out, and why: its terminal is out of
    /// reach, which is no act's failure, so it warns of nothing itself.
    NotFound(Ask, String),
    /// A newer focus act took its place before it was asked, or its terminal
    /// closed: it never will be.
    Replaced(Ask),
    /// Show this in Neovim as a warning.
    Warn(String),
}

/// An act asked of the pane provider and not answered yet.
#[derive(Debug)]
struct Sent {
    id: AskId,
    ask: Ask,
    due: Instant,
    /// The time it had.
    timeout: Duration,
    /// Whether the terminal it focuses closed meanwhile: it can only fail,
    /// which is no failure to warn of.
    closed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Asks {
    last_id: u64,
    /// Asked, unanswered: at most one layout act and one focus act.
    sent: Vec<Sent>,
    /// Layout acts waiting their turn, oldest first.
    queue: VecDeque<(AskId, Ask)>,
    /// The focus act waiting for the one running.
    focus_waiting: Option<(AskId, Ask)>,
    /// Capabilities the pane provider turned out not to support.
    unsupported: CapabilitySet,
    /// Capabilities whose failure has warned.
    warned: CapabilitySet,
    /// Whether it closed a terminal opened too late, not yet taken.
    closed_late: bool,
    /// The capabilities of acts the pane provider answered, whatever came
    /// of them, not yet taken.
    ran: Vec<Capability>,
    steps: VecDeque<Step>,
}

impl Asks {
    /// Asks `p` for `ask`, now or once the layout acts before it are done;
    /// or, without `p` or the capability, falls back.
    pub(crate) fn act(&mut self, p: Option<&mut dyn PaneProvider>, ask: Ask, now: Instant) {
        let cap = ask.capability();
        let Some(p) = p.filter(|p| self.can(&**p, cap)) else {
            self.steps.push_back(Step::FallBack(ask));
            return;
        };
        self.last_id += 1;
        let id = AskId(self.last_id);
        if cap.is_layout() {
            self.queue.push_back((id, ask));
            self.next_layout_act(p, now);
        } else if self.focus_running() {
            if let Some((_, old)) = self.focus_waiting.replace((id, ask)) {
                self.steps.push_back(Step::Replaced(old));
            }
        } else {
            self.send(p, id, ask, now);
        }
    }

    /// Terminal `t` closes: a focus act for it waiting its turn is dropped,
    /// never asked, and one asked that fails or times out falls back
    /// without a warning, as it can only fail (SPI-1259).
    pub(crate) fn terminal_closes(&mut self, t: &TerminalId) {
        if let Some((_, ask)) = self.focus_waiting.take_if(|(_, a)| focuses(a, t)) {
            self.steps.push_back(Step::Replaced(ask));
        }
        for s in self.sent.iter_mut().filter(|s| focuses(&s.ask, t)) {
            s.closed = true;
        }
    }

    /// Whether `p` is there and may be asked for `cap`.
    pub(crate) fn may_ask(&self, p: Option<&dyn PaneProvider>, cap: Capability) -> bool {
        p.is_some_and(|p| self.can(p, cap))
    }

    /// Whether `p` may be asked for `cap`.
    fn can(&self, p: &dyn PaneProvider, cap: Capability) -> bool {
        p.capabilities().has(cap) && !self.unsupported.has(cap)
    }

    /// Asks for the next layout act waiting, if none is running.
    fn next_layout_act(&mut self, p: &mut dyn PaneProvider, now: Instant) {
        if self.sent.iter().any(|s| s.ask.capability().is_layout()) {
            return;
        }
        while let Some((id, ask)) = self.queue.pop_front() {
            // found unsupported while it waited
            if !self.can(p, ask.capability()) {
                self.steps.push_back(Step::FallBack(ask));
                continue;
            }
            self.send(p, id, ask, now);
            return;
        }
    }

    /// Whether a focus act is asked and unanswered.
    fn focus_running(&self) -> bool {
        self.sent.iter().any(|s| !s.ask.capability().is_layout())
    }

    /// Asks for the focus act waiting, if none is running.
    fn next_focus_act(&mut self, p: &mut dyn PaneProvider, now: Instant) {
        if self.focus_running() {
            return;
        }
        let Some((id, ask)) = self.focus_waiting.take() else {
            return;
        };
        if self.can(p, ask.capability()) {
            self.send(p, id, ask, now);
        } else {
            self.steps.push_back(Step::FallBack(ask));
        }
    }

    fn send(&mut self, p: &mut dyn PaneProvider, id: AskId, ask: Ask, now: Instant) {
        let timeout = p.timeout(ask.capability());
        p.ask(id, ask.clone());
        self.sent.push(Sent {
            id,
            ask,
            due: now + timeout,
            timeout,
            closed: false,
        });
    }

    /// `p` answered ask `id`.
    pub(crate) fn answered(
        &mut self,
        p: &mut dyn PaneProvider,
        id: AskId,
        outcome: Outcome,
        now: Instant,
    ) {
        let Some(i) = self.sent.iter().position(|s| s.id == id) else {
            // its act timed out and fell back: nothing will use the terminal
            if let Outcome::Done(Answer::Terminal(t)) = outcome
                && self.can(p, Capability::Close)
            {
                log_info!("{NAME} daemon: {}: closing {t}, opened too late", p.name());
                self.closed_late = true;
                self.act(Some(p), Ask::Close { terminal: t }, now);
            }
            return;
        };
        let Sent { ask, closed, .. } = self.sent.remove(i);
        let cap = ask.capability();
        self.ran.push(cap);
        match outcome {
            Outcome::Done(answer) => self.steps.push_back(Step::Done(ask, answer)),
            Outcome::Unsupported => {
                log_info!("{NAME} daemon: {}: {cap} is unsupported", p.name());
                self.unsupported.insert(cap);
                self.steps.push_back(Step::FallBack(ask));
            }
            Outcome::Failed(why) if cap == Capability::Find => {
                log_info!("{NAME} daemon: {}: {cap} refused: {why}", p.name());
                self.steps.push_back(Step::NotFound(ask, why));
            }
            Outcome::Failed(why) if closed => {
                log_info!(
                    "{NAME} daemon: {}: {cap} failed, its terminal closed: {why}",
                    p.name()
                );
                self.steps.push_back(Step::FallBack(ask));
            }
            Outcome::Failed(why) => {
                self.failed(p.name(), cap, "failed", Some(&why));
                self.steps.push_back(Step::FallBack(ask));
            }
        }
        self.next_layout_act(p, now);
        self.next_focus_act(p, now);
    }

    /// Fails the acts whose time is up at `now`.
    pub(crate) fn time_out(&mut self, p: &mut dyn PaneProvider, now: Instant) {
        let mut i = 0;
        while i < self.sent.len() {
            if self.sent[i].due > now {
                i += 1;
                continue;
            }
            let Sent {
                ask,
                timeout,
                closed,
                ..
            } = self.sent.remove(i);
            let cap = ask.capability();
            let what = format!("timed out after {} s", seconds(timeout));
            if closed {
                log_info!(
                    "{NAME} daemon: {}: {cap} {what}, its terminal closed",
                    p.name()
                );
                self.steps.push_back(Step::FallBack(ask));
                continue;
            }
            if cap == Capability::Find {
                log_info!("{NAME} daemon: {}: {cap} {what}", p.name());
                self.steps.push_back(Step::NotFound(ask, what));
                continue;
            }
            self.failed(p.name(), cap, &what, None);
            self.steps.push_back(Step::FallBack(ask));
        }
        self.next_layout_act(p, now);
        self.next_focus_act(p, now);
    }

    /// The pane provider is dropped: every act asked or waiting falls back,
    /// and what it was found not to support, or warned of, is forgotten for
    /// the next.
    pub(crate) fn gone(&mut self) {
        self.unsupported = CapabilitySet::default();
        self.warned = CapabilitySet::default();
        for s in std::mem::take(&mut self.sent) {
            self.steps.push_back(Step::FallBack(s.ask));
        }
        let waiting = std::mem::take(&mut self.queue);
        for (_, ask) in waiting.into_iter().chain(self.focus_waiting.take()) {
            self.steps.push_back(Step::FallBack(ask));
        }
    }

    /// Drops the opens waiting their turn, never asked: nothing wants their
    /// terminals any more. How many it dropped.
    pub(crate) fn drop_waiting_opens(&mut self) -> usize {
        let before = self.queue.len();
        self.queue.retain(|(_, a)| !is_open(a));
        before - self.queue.len()
    }

    /// Drops every act waiting its turn, never asked: the daemon is ending.
    /// How many it dropped.
    pub(crate) fn drop_waiting(&mut self) -> usize {
        let dropped = self.queue.len() + usize::from(self.focus_waiting.is_some());
        self.queue.clear();
        self.focus_waiting = None;
        dropped
    }

    /// Logs a failed act, and `why`; its capability's first failure warns in
    /// Neovim too, as #93 decision 20 words it, with the first line of `why`
    /// cut to 200 characters.
    fn failed(&mut self, provider: &str, cap: Capability, what: &str, why: Option<&str>) {
        let line = format!("{provider}: {cap} {what}");
        let Some(why) = why else {
            log_warn!("{NAME} daemon: {line}");
            self.warn(cap, line);
            return;
        };
        log_warn!("{NAME} daemon: {line}: {why}");
        let first: String = why
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(WHY_MAX)
            .collect();
        self.warn(cap, format!("{line}: {first}"));
    }

    /// Warns of `line` in Neovim, if `cap` hasn't warned yet.
    fn warn(&mut self, cap: Capability, line: String) {
        if !self.warned.has(cap) {
            self.warned.insert(cap);
            self.steps.push_back(Step::Warn(format!("{NAME}: {line}")));
        }
    }

    /// Whether the pane provider turned out not to support `cap`.
    pub(crate) fn unsupported(&self, cap: Capability) -> bool {
        self.unsupported.has(cap)
    }

    /// Whether an act of `cap` waits its turn, not asked yet.
    pub(crate) fn waits(&self, cap: Capability) -> bool {
        let queued = self.queue.iter().map(|(_, a)| a);
        queued
            .chain(self.focus_waiting.as_ref().map(|(_, a)| a))
            .any(|a| a.capability() == cap)
    }

    /// Whether an act of `cap` is asked and unanswered.
    pub(crate) fn asked(&self, cap: Capability) -> bool {
        self.sent.iter().any(|s| s.ask.capability() == cap)
    }

    /// Whether it closed a terminal opened too late since last asked.
    pub(crate) fn take_closed_late(&mut self) -> bool {
        std::mem::take(&mut self.closed_late)
    }

    /// Whether a layout act other than `report_layout` is asked and
    /// unanswered: a report waits behind it.
    pub(crate) fn runs_layout_act(&self) -> bool {
        self.sent
            .iter()
            .map(|s| s.ask.capability())
            .any(|c| c.is_layout() && c != Capability::ReportLayout)
    }

    /// Whether a `place_beside` or `resize` is asked or waiting.
    pub(crate) fn placing(&self) -> bool {
        let asked = self.sent.iter().map(|s| &s.ask);
        let waiting = self.queue.iter().map(|(_, a)| a);
        asked.chain(waiting).any(is_placement)
    }

    /// Whether `step` settles the placements: it ends a `place_beside` or a
    /// `resize`, and none is left asked or waiting. Where L8's span ends
    /// (`Point::Placed`).
    pub(crate) fn settles_placement(&self, step: &Step) -> bool {
        let ends_one = match step {
            Step::Done(ask, _) | Step::FallBack(ask) => is_placement(ask),
            Step::NotFound(..) | Step::Replaced(_) | Step::Warn(_) => false,
        };
        ends_one && !self.placing()
    }

    /// The capabilities of the acts answered since last taken: acts that
    /// ran, unlike those that fell back unasked or timed out.
    pub(crate) fn take_ran(&mut self) -> Vec<Capability> {
        std::mem::take(&mut self.ran)
    }

    /// The next thing the daemon has to do about an act.
    pub(crate) fn next_step(&mut self) -> Option<Step> {
        self.steps.pop_front()
    }

    /// When the soonest unanswered act times out.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.sent.iter().map(|s| s.due).min()
    }

    /// Whether any act is asked and unanswered, or waiting its turn.
    pub(crate) fn busy(&self) -> bool {
        !self.sent.is_empty() || !self.queue.is_empty() || self.focus_waiting.is_some()
    }
}

/// Whether `ask` places a terminal: a `place_beside` or a `resize`.
pub(crate) fn is_placement(ask: &Ask) -> bool {
    matches!(
        ask.capability(),
        Capability::PlaceBeside | Capability::Resize
    )
}

/// Whether `ask` opens a terminal.
fn is_open(ask: &Ask) -> bool {
    matches!(
        ask.capability(),
        Capability::Open | Capability::OpenBeside | Capability::OpenFloat | Capability::OpenTabPage
    )
}

/// Whether `ask` focuses terminal `t`.
fn focuses(ask: &Ask, t: &TerminalId) -> bool {
    matches!(ask, Ask::Focus { terminal } if terminal == t)
}

/// The ask that closes terminal `t`.
pub(crate) fn close(t: TerminalId) -> Ask {
    Ask::Close { terminal: t }
}

#[cfg(test)]
mod tests {
    use super::super::provider::fake::FakeProvider;
    use super::super::provider::{Direction, ProviderEvent};
    use super::*;
    use crate::attach::PaneId;

    fn open(n: u32) -> Ask {
        Ask::OpenTabPage {
            pane: PaneId::parse(&format!("{n}-abcdefghij")).unwrap(),
            attach: vec!["attach".into()],
            title: String::new(),
            origin: TerminalId::from("t0"),
            cols: 80,
            rows: 24,
        }
    }

    /// Hands `asks` every answer `fake` has, at `now`.
    fn deliver(asks: &mut Asks, fake: &mut FakeProvider, now: Instant) {
        while let Some(e) = fake.next() {
            if let ProviderEvent::Answered { id, outcome } = e {
                asks.answered(fake, id, outcome, now);
            }
        }
    }

    fn steps(asks: &mut Asks) -> Vec<Step> {
        std::iter::from_fn(|| asks.next_step()).collect()
    }

    #[test]
    fn unsupported_falls_back_and_stops_further_asks_of_that_capability() {
        let (mut asks, mut fake, now) = (Asks::default(), FakeProvider::opening(), Instant::now());
        asks.act(Some(&mut fake), open(1), now);
        asks.act(Some(&mut fake), open(2), now);
        fake.answer(fake.last_id(), Outcome::Unsupported);
        deliver(&mut asks, &mut fake, now);
        // the one waiting falls back too, unasked, and so does a later one
        asks.act(Some(&mut fake), open(3), now);
        assert_eq!(vec![open(1)], fake.asked());
        assert_eq!(
            vec![
                Step::FallBack(open(1)),
                Step::FallBack(open(2)),
                Step::FallBack(open(3)),
            ],
            steps(&mut asks)
        );
        // other capabilities are still asked
        asks.act(Some(&mut fake), close(TerminalId::from("t9")), now);
        assert_eq!(2, fake.asks.len());
    }

    #[test]
    fn a_terminal_opened_after_its_act_timed_out_is_closed() {
        let (mut asks, mut fake, now) = (Asks::default(), FakeProvider::opening(), Instant::now());
        asks.act(Some(&mut fake), open(1), now);
        let id = fake.last_id();
        asks.time_out(&mut fake, now + Duration::from_secs(5));
        steps(&mut asks);

        fake.opened(id, "t1");
        deliver(&mut asks, &mut fake, now);
        assert!(asks.take_closed_late());
        assert_eq!(close(TerminalId::from("t1")), fake.asked()[1]);
        // nothing for the daemon to do: its window fell back already
        assert_eq!(Vec::<Step>::new(), steps(&mut asks));
    }

    #[test]
    fn late_open_does_not_mark_closed_late_when_close_is_unsupported() {
        let now = Instant::now();

        // `Close` absent from provider capabilities
        let mut asks = Asks::default();
        let mut fake = FakeProvider::with(&[Capability::OpenTabPage]);
        asks.act(Some(&mut fake), open(1), now);
        let id = fake.last_id();
        asks.time_out(&mut fake, now + Duration::from_secs(5));
        steps(&mut asks);

        fake.opened(id, "t1");
        deliver(&mut asks, &mut fake, now);
        assert!(!asks.take_closed_late());
        assert_eq!(vec![open(1)], fake.asked());
        assert_eq!(Vec::<Step>::new(), steps(&mut asks));

        // `Close` previously answered `Outcome::Unsupported`
        let mut asks = Asks::default();
        let mut fake = FakeProvider::opening();
        asks.act(Some(&mut fake), close(TerminalId::from("t0")), now);
        fake.answer(fake.last_id(), Outcome::Unsupported);
        deliver(&mut asks, &mut fake, now);
        steps(&mut asks);

        asks.act(Some(&mut fake), open(1), now);
        let id = fake.last_id();
        asks.time_out(&mut fake, now + Duration::from_secs(5));
        steps(&mut asks);

        fake.opened(id, "t1");
        deliver(&mut asks, &mut fake, now);
        assert!(!asks.take_closed_late());
        assert_eq!(vec![close(TerminalId::from("t0")), open(1)], fake.asked());
        assert_eq!(Vec::<Step>::new(), steps(&mut asks));
    }

    fn focus(t: &str) -> Ask {
        Ask::Focus {
            terminal: TerminalId::from(t),
        }
    }

    fn focusing() -> FakeProvider {
        let mut f = FakeProvider::opening();
        f.caps.insert(Capability::Focus);
        f.caps.insert(Capability::FocusDirection);
        f
    }

    #[test]
    fn focus_acts_coalesce_to_one_running_and_the_newest_waiting() {
        let (mut asks, mut fake, now) = (Asks::default(), focusing(), Instant::now());
        asks.act(Some(&mut fake), focus("a"), now);
        asks.act(Some(&mut fake), focus("b"), now);
        let right = Ask::FocusDirection {
            dir: Direction::Right,
            count: 2,
        };
        asks.act(Some(&mut fake), right.clone(), now);
        asks.act(Some(&mut fake), focus("c"), now);
        // a layout act goes its own way meanwhile
        asks.act(Some(&mut fake), open(1), now);
        assert_eq!(vec![focus("a"), open(1)], fake.asked());
        assert_eq!(
            vec![Step::Replaced(focus("b")), Step::Replaced(right)],
            steps(&mut asks)
        );

        // the newest goes once the one running is answered
        fake.answer(fake.asks[0].0, Outcome::Done(Answer::Nothing));
        deliver(&mut asks, &mut fake, now);
        assert_eq!(vec![focus("a"), open(1), focus("c")], fake.asked());
        assert_eq!(
            vec![Step::Done(focus("a"), Answer::Nothing)],
            steps(&mut asks)
        );
        // or once it times out, after two seconds
        asks.act(Some(&mut fake), focus("d"), now);
        asks.time_out(&mut fake, now + Duration::from_millis(1999));
        assert_eq!(3, fake.asks.len());
        asks.time_out(&mut fake, now + Duration::from_secs(2));
        assert_eq!(focus("d"), fake.asked()[3]);
    }
}
