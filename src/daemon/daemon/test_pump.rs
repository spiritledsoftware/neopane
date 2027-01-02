//! The daemon test event-loop pump, shared by the test rigs.

use super::*;

/// The timer that bounds each of the pump's waits on the loop, so it checks
/// whether it's done: its id, and the token it fires with.
const PUMP_TIMER_ID: usize = 100;
const PUMP_TIMER_TOKEN: usize = usize::MAX;

/// Runs `state`'s daemon loop, as `run` does, until `done` says so of
/// `state`; `daemon` gives the state's daemon. Panics after 20 s.
pub(super) fn pump<S>(
    state: &mut S,
    mut daemon: impl FnMut(&mut S) -> &mut Daemon,
    done: impl Fn(&S) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(state) {
        assert!(Instant::now() < deadline, "TestTimedOut");
        pump_once(state, &mut daemon);
    }
}

/// Runs one turn of `state`'s daemon loop, as `run` does: waits up to 50 ms
/// for events, handles what came, and ends the batch.
pub(super) fn pump_once<S>(state: &mut S, mut daemon: impl FnMut(&mut S) -> &mut Daemon) {
    let d = daemon(state);
    d.event_loop
        .add_timer(PUMP_TIMER_ID, 50, PUMP_TIMER_TOKEN)
        .unwrap();
    let mut events = [Event::default(); 16];
    let n = d.event_loop.wait(&mut events).unwrap().len();
    for &e in &events[..n] {
        if e.token != PUMP_TIMER_TOKEN {
            d.handle(e).unwrap();
        }
    }
    assert!(d.stopped.is_none(), "{:?}", d.stopped);
    d.after_batch().unwrap();
}
