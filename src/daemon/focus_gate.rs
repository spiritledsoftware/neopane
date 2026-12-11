//! Keeps typed input behind the window switches before it. Neovim applies
//! `nvim_input` the moment it's read, but runs `nvim_set_current_win` on its
//! next turn of the loop, so keys sent right after a switch would reach the
//! window that was current before it. Only one switch is ever in flight: a
//! switch asked for while another is, and the input typed after it, wait
//! their turn. Input reaches Neovim in the order it was typed, each key
//! after the switches typed before it, with three exceptions:
//!
//! - Focus reports never wait: they only tell us what the terminal has.
//! - Neovim can't make a switch while it waits for a key to finish a
//!   command, such as after `f`; holding every key would wait for a key
//!   that never comes. `probe_again`, called on a timer, asks
//!   whether Neovim waits; if it does, the first key held goes through,
//!   wherever it was typed, to finish the command. The rest stay held, and
//!   the switch follows.
//! - Ctrl-C interrupts a busy Neovim, which answers no switch until it's
//!   done. Neovim looks busy while the ask above goes unanswered: a read
//!   that is Ctrl-C alone, typed then, goes at once, and one held then goes
//!   on the tick that finds the ask unanswered. The rest stay held.
//!
//! An answer to that ask is only good if no key went to Neovim since it was
//! asked, and Neovim may not have read a key that went just before: so no
//! ask is made on the tick after a key went through, and a key going through
//! voids the ask outstanding. A busy Neovim answers none, and no key but
//! Ctrl-C leaves.
//!
//! A switch that fails, such as for a window that closed first, drops the
//! input typed into its pane behind it.
//!
//! A failed write leaves the switch in flight: Neovim's connection is gone.

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use crate::log::{self, Point};
use crate::nvim::forwarder::{self, Forwarder};
use crate::nvim::msgpack::Decoder;
use crate::nvim::nvim::Nvim;
use crate::nvim::rpc;
use crate::nvim::windows;
use crate::term::input::{self, Event};

/// What the gate needs of the panes: the
/// `Forwarder` that parses the input typed into a pane, if it has one.
pub(crate) trait AimForwarder {
    /// The pane `pane`'s forwarder, with its targets aimed, or None if the
    /// pane is gone.
    fn aim_forwarder(&mut self, pane: u32) -> Option<&mut Forwarder>;
}

#[derive(Debug, Default)]
pub(crate) struct FocusGate {
    /// The switch in flight: asked for, not yet answered.
    pub pending: Option<Switch>,
    /// Our `nvim_get_mode` asked for it, which Neovim answers when it's waiting
    /// for a key, but not when it's busy.
    pub probe: Option<u32>,
    /// The last probe found Neovim waiting for a key, and no key has gone since.
    pub blocked: bool,
    /// A key went through since the last tick, so a probe now may not see it read.
    pub settling: bool,
    /// What waits for the switch in flight, in the order it came. Never
    /// nonempty without `pending`.
    pub queue: Vec<Item>,
    /// For each pane, the arrival time of the last read that went to its
    /// forwarder, held or direct and leaving an ESC waiting. That ESC is the
    /// Escape key if the next held read of the same pane came a timeout later.
    /// Cleared when the queue is through.
    last_held: HashMap<u32, Instant>,
}

/// A request, and the pane whose window it makes current.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Switch {
    pub req: u32,
    pub pane: u32,
}

#[derive(Debug)]
pub(crate) enum Item {
    SwitchTo {
        win: i64,
        pane: u32,
    },
    /// What one read of a pane's terminal gave, and how much has gone. Empty
    /// for a Ctrl-C that went ahead: it keeps when it came, which an ESC held
    /// before it times out against.
    Input {
        pane: u32,
        bytes: Vec<u8>,
        read: usize,
        /// When the read came.
        at: Instant,
    },
}

impl FocusGate {
    /// The request of the switch in flight, if any.
    pub(crate) fn in_flight(&self) -> Option<u32> {
        self.pending.map(|p| p.req)
    }

    /// Asks Neovim to make `win`, the window of `pane`, current once the
    /// switches and input before it are through.
    pub(crate) fn switch_to(&mut self, nvim: &mut Nvim, win: i64, pane: u32) -> io::Result<()> {
        if self.pending.is_some() {
            self.queue.push(Item::SwitchTo { win, pane });
            return Ok(());
        }
        self.start(nvim, win, pane)
    }

    /// Sends `bytes`, typed into `pane`, through the forwarder
    /// `panes.aim_forwarder(pane)` finds, once the switches asked for so far
    /// are made. Dropped if it finds none.
    #[cfg(test)]
    pub(crate) fn send(
        &mut self,
        nvim: &mut Nvim,
        panes: &mut impl AimForwarder,
        pane: u32,
        bytes: &[u8],
    ) -> forwarder::Result<()> {
        self.send_at(nvim, panes, pane, bytes, Instant::now())
    }

    /// As `send`, for a read that came at `at`.
    pub(crate) fn send_at(
        &mut self,
        nvim: &mut Nvim,
        panes: &mut impl AimForwarder,
        pane: u32,
        bytes: &[u8],
        at: Instant,
    ) -> forwarder::Result<()> {
        if self.pending.is_some() && input::only_focus_reports(bytes) {
            // no wait, unless the parser is partway through something
            let Some(fwd) = panes.aim_forwarder(pane) else {
                return Ok(());
            };
            if fwd.at_boundary() {
                fwd.feed(nvim, bytes)?;
                return Ok(());
            }
        } else if self.pending.is_none() {
            let Some(fwd) = panes.aim_forwarder(pane) else {
                return Ok(());
            };
            if fwd.feed(nvim, bytes)?.sent_input {
                log::trace_since(Point::Input, u64::from(pane), at);
            }
            // An ESC left waiting starts the clock for a read held behind a
            // switch begun before the escape timer fires.
            if fwd.escape_pending() {
                self.last_held.insert(pane, at);
            } else {
                self.last_held.remove(&pane);
            }
            return Ok(());
        }
        if self.looks_busy()
            && let Some(fwd) = panes.aim_forwarder(pane)
            && is_lone_interrupt(
                fwd,
                &self.queue,
                self.last_held.get(&pane).copied(),
                pane,
                bytes,
                at,
            )
        {
            forwarder::interrupt(nvim)?;
            log::trace_since(Point::HeldInput, u64::from(pane), at);
            self.went_ahead();
            self.queue.push(Item::Input {
                pane,
                bytes: Vec::new(),
                read: 0,
                at,
            });
            return Ok(());
        }
        // one item per read, with its time: an ESC ending a read is the Escape
        // key if the next read came a timeout after it
        self.queue.push(Item::Input {
            pane,
            bytes: bytes.to_vec(),
            read: 0,
            at,
        });
        if self.blocked {
            self.release(nvim, panes)?;
        }
        Ok(())
    }

    /// Neovim answered request `id`, with error `err` or else `result`: if it
    /// was ours, goes on with what waited for it. `panes` is as for `send`.
    /// (A message's response variant has no type of its own, so its fields
    /// come one by one.)
    pub(crate) fn answered(
        &mut self,
        nvim: &mut Nvim,
        panes: &mut impl AimForwarder,
        id: u32,
        err: Option<&[u8]>,
        result: Decoder<'_>,
    ) -> forwarder::Result<()> {
        if self.probe == Some(id) {
            self.probe = None;
            let mut result = result;
            if err.is_none() && is_blocking(&mut result).unwrap_or(false) {
                self.blocked = true;
                self.release(nvim, panes)?;
            }
            return Ok(());
        }
        let Some(switching) = self.pending else {
            return Ok(());
        };
        if switching.req != id {
            return Ok(());
        }
        let failed = err.is_some();
        self.probe = None;
        self.blocked = false;
        self.settling = false;
        // `pending` stays until the queue is through, so a failed write leaves
        // input held, never ahead of what's queued
        while !self.queue.is_empty() {
            match self.queue.remove(0) {
                Item::SwitchTo { win, pane } => return Ok(self.start(nvim, win, pane)?),
                Item::Input {
                    pane,
                    bytes,
                    read,
                    at,
                } => {
                    let Some(fwd) = panes.aim_forwarder(pane) else {
                        continue;
                    };
                    flush_if_timed_out(self.last_held.get(&pane).copied(), fwd, nvim, at)?;
                    self.last_held.insert(pane, at);
                    let rest = &bytes[read..];
                    if failed && pane == switching.pane {
                        fwd.discard(nvim, rest)?;
                    } else if fwd.feed(nvim, rest)?.sent_input {
                        log::trace_since(Point::HeldInput, u64::from(pane), at);
                    }
                }
            }
        }
        self.pending = None;
        self.last_held.clear();
        Ok(())
    }

    /// For the timer: asks whether Neovim is waiting for a key, if the switch
    /// in flight is unanswered and no ask is out. Not right after a key went
    /// through, see above. If the ask is out, Neovim looks busy: sends the
    /// held Ctrl-Cs. `panes` is as for `send`.
    pub(crate) fn probe_again(
        &mut self,
        nvim: &mut Nvim,
        panes: &mut impl AimForwarder,
    ) -> forwarder::Result<()> {
        if self.pending.is_none() || self.blocked {
            return Ok(());
        }
        if self.probe.is_some() {
            return self.release_interrupts(nvim, panes);
        }
        if self.settling {
            self.settling = false;
            return Ok(());
        }
        self.probe = Some(nvim.request("nvim_get_mode", 0));
        Ok(nvim.flush()?)
    }

    /// Whether Neovim looks busy: it hasn't answered our ask whether it's
    /// waiting for a key.
    fn looks_busy(&self) -> bool {
        self.pending.is_some() && self.probe.is_some()
    }

    /// Neovim looks busy: sends each held read that is Ctrl-C alone, ahead of
    /// the rest, which stay held.
    fn release_interrupts(
        &mut self,
        nvim: &mut Nvim,
        panes: &mut impl AimForwarder,
    ) -> forwarder::Result<()> {
        let mut i: usize = 0;
        let mut sent = false;
        while i < self.queue.len() {
            let Item::Input {
                pane,
                bytes,
                read: 0,
                at,
            } = &self.queue[i]
            else {
                i += 1;
                continue;
            };
            let lone = panes.aim_forwarder(*pane).is_some_and(|fwd| {
                is_lone_interrupt(
                    fwd,
                    &self.queue[..i],
                    self.last_held.get(pane).copied(),
                    *pane,
                    bytes,
                    *at,
                )
            });
            if lone {
                forwarder::interrupt(nvim)?;
                log::trace_since(Point::HeldInput, u64::from(*pane), *at);
                sent = true;
                if let Item::Input { bytes, .. } = &mut self.queue[i] {
                    bytes.clear();
                }
            }
            i += 1;
        }
        if sent {
            self.went_ahead();
        }
        Ok(())
    }

    /// A key went ahead of what's held: the ask outstanding is void, and the
    /// next tick asks none, see above.
    fn went_ahead(&mut self) {
        self.probe = None;
        self.blocked = false;
        self.settling = true;
    }

    /// Asks for `win` as the switch in flight. No ask yet whether Neovim waits:
    /// a key sent just before may not be read, which would show as waiting.
    fn start(&mut self, nvim: &mut Nvim, win: i64, pane: u32) -> io::Result<()> {
        self.pending = Some(Switch {
            req: windows::go_to(nvim, win),
            pane,
        });
        self.probe = None;
        self.blocked = false;
        self.settling = false;
        nvim.flush()
    }

    /// Neovim waits for a key: sends the first key held, which it needs to get
    /// on. If none is held the next one sent goes at once.
    fn release(&mut self, nvim: &mut Nvim, panes: &mut impl AimForwarder) -> forwarder::Result<()> {
        let mut i: usize = 0;
        while i < self.queue.len() {
            let Item::Input {
                pane,
                bytes,
                read,
                at,
            } = &mut self.queue[i]
            else {
                i += 1;
                continue;
            };
            let Some(fwd) = panes.aim_forwarder(*pane) else {
                self.queue.remove(i);
                continue;
            };
            if *read == 0 {
                flush_if_timed_out(self.last_held.get(pane).copied(), fwd, nvim, *at)?;
            }
            self.last_held.insert(*pane, *at);
            let fed = fwd.feed_key(nvim, &bytes[*read..])?;
            if fed.sent_input {
                log::trace_since(Point::HeldInput, u64::from(*pane), *at);
            }
            *read += fed.read;
            if *read >= bytes.len() {
                self.queue.remove(i);
            }
            if fed.stopped_after_key {
                self.went_ahead();
                return Ok(());
            }
        }
        Ok(())
    }
}

/// Before a held read of a pane that came at `at` goes to `fwd`: an ESC
/// waiting from `last`, the pane's last held read, is the Escape key if that
/// read came `ESCAPE_TIMEOUT_MS` or more earlier. The escape timer can't say
/// so while input is held. (With kitty flags on, nothing is flushed.)
fn flush_if_timed_out(
    last: Option<Instant>,
    fwd: &mut Forwarder,
    nvim: &mut Nvim,
    at: Instant,
) -> forwarder::Result<()> {
    if timed_out(last, at) {
        fwd.flush_pending(nvim)?;
    }
    Ok(())
}

/// Whether a read that came at `at` came a timeout after `last`, the pane's
/// last held read.
fn timed_out(last: Option<Instant>, at: Instant) -> bool {
    last.is_some_and(|last_at| {
        at.saturating_duration_since(last_at)
            >= Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS))
    })
}

/// Whether `bytes`, the read of `pane` that came at `at`, is Ctrl-C and
/// nothing else, after what `fwd`, the pane's forwarder, has read and then
/// the pane's reads in `held`: they end between keys, so the Ctrl-C joins
/// none of them, and they read the same without it. `last` is `pane`'s last
/// held read before `held`, from `FocusGate::last_held`. Reads from a copy of
/// the parser.
fn is_lone_interrupt(
    fwd: &Forwarder,
    held: &[Item],
    mut last: Option<Instant>,
    pane: u32,
    bytes: &[u8],
    at: Instant,
) -> bool {
    let mut parser = fwd.parser.clone();
    for item in held {
        let Item::Input {
            pane: p,
            bytes: b,
            read,
            at: a,
        } = item
        else {
            continue;
        };
        if *p == pane {
            if *read == 0 && timed_out(last, *a) {
                let _ = parser.flush_pending();
            }
            parser.feed(&b[*read..]);
            while parser.next().is_some() {}
            last = Some(*a);
        }
    }
    if timed_out(last, at) {
        let _ = parser.flush_pending();
    }
    if !parser.at_ground() {
        return false;
    }
    parser.feed(bytes);
    let interrupt = matches!(parser.next(), Some(Event::Key(k)) if forwarder::is_interrupt(k));
    interrupt && parser.next().is_none() && parser.at_ground()
}

/// Whether the `nvim_get_mode` result at `result` says Neovim is waiting for a key.
pub(crate) fn is_blocking(result: &mut Decoder<'_>) -> rpc::Result<bool> {
    let mut pairs = rpc::expect_map(result)?;
    while pairs > 0 {
        let key = rpc::expect_str(result)?;
        if key == b"blocking" {
            return rpc::expect_bool(result);
        }
        rpc::skip(result)?;
        pairs -= 1;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::nvim::framer::Framer;
    use crate::nvim::msgpack;
    use crate::nvim::nvim::for_test_on;

    struct Fwds([Forwarder; 3]);

    impl AimForwarder for Fwds {
        fn aim_forwarder(&mut self, pane: u32) -> Option<&mut Forwarder> {
            self.0.get_mut(pane as usize)
        }
    }

    struct Rig {
        gate: FocusGate,
        nvim: Nvim,
        peer: UnixStream,
        framer: Framer,
        fwds: Fwds,
    }

    impl Rig {
        fn new() -> Self {
            let (ours, peer) = UnixStream::pair().unwrap();
            peer.set_nonblocking(true).unwrap();
            let fwd = || Forwarder {
                ctrl_q_quits: false,
                send_focus: false,
                ..Forwarder::default()
            };
            Rig {
                gate: FocusGate::default(),
                nvim: for_test_on(ours),
                peer,
                framer: Framer::default(),
                fwds: Fwds([fwd(), fwd(), fwd()]),
            }
        }

        fn drain_inputs(&mut self) -> Vec<String> {
            let mut buf = [0u8; 4096];
            loop {
                match self.peer.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => self.framer.feed(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("peer read: {e}"),
                }
            }
            let mut keys = Vec::new();
            while let Some(raw) = self.framer.next().unwrap() {
                if let rpc::Message::Request {
                    method: b"nvim_input",
                    mut params,
                    ..
                } = rpc::parse(raw).unwrap()
                {
                    assert_eq!(1, rpc::expect_array(&mut params).unwrap());
                    let s = rpc::expect_str(&mut params).unwrap();
                    keys.push(String::from_utf8_lossy(s).into_owned());
                }
            }
            keys
        }

        fn answer_switch(&mut self, req: u32) {
            self.gate
                .answered(
                    &mut self.nvim,
                    &mut self.fwds,
                    req,
                    None,
                    Decoder::of(&[0xc0]),
                )
                .unwrap();
        }

        fn answer_probe_blocking(&mut self, probe_id: u32) {
            let mut buf = Vec::new();
            msgpack::write_map_header(&mut buf, 1);
            msgpack::write_str(&mut buf, "blocking");
            msgpack::write_bool(&mut buf, true);
            self.gate
                .answered(
                    &mut self.nvim,
                    &mut self.fwds,
                    probe_id,
                    None,
                    Decoder::of(&buf),
                )
                .unwrap();
        }
    }

    #[test]
    fn busy_ctrl_c_bypasses_queue_after_intervening_other_pane_read() {
        let mut r = Rig::new();
        let t0 = Instant::now();
        let timeout = Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS));

        r.gate.switch_to(&mut r.nvim, 100, 1).unwrap();
        let req = r.gate.in_flight().unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"\x1b", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 2, b"j", t0)
            .unwrap();

        r.gate.probe_again(&mut r.nvim, &mut r.fwds).unwrap();
        assert!(r.gate.looks_busy());
        assert!(r.drain_inputs().is_empty());

        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"\x03", t0 + timeout)
            .unwrap();
        assert_eq!(vec!["<C-c>"], r.drain_inputs());

        r.answer_switch(req);
        assert_eq!(vec!["j", "<Esc>"], r.drain_inputs());
    }

    #[test]
    fn answered_flushes_timed_out_esc_after_intervening_other_pane_read() {
        let mut r = Rig::new();
        let t0 = Instant::now();
        let timeout = Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS));

        r.gate.switch_to(&mut r.nvim, 100, 1).unwrap();
        let req = r.gate.in_flight().unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"\x1b", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 2, b"a", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"j", t0 + timeout)
            .unwrap();

        r.answer_switch(req);
        assert_eq!(vec!["a", "<Esc>", "j"], r.drain_inputs());
        assert!(r.gate.last_held.is_empty());
    }

    #[test]
    fn release_flushes_timed_out_esc_after_intervening_other_pane_read() {
        let mut r = Rig::new();
        let t0 = Instant::now();
        let timeout = Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS));

        r.gate.switch_to(&mut r.nvim, 100, 1).unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"\x1b", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 2, b"a", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"j", t0 + timeout)
            .unwrap();

        // First probe finds Neovim blocking: releases pane 1's bare ESC (leaves
        // it pending) and pane 2's `a` (stops after first key).
        r.gate.probe_again(&mut r.nvim, &mut r.fwds).unwrap();
        let probe1 = r.gate.probe.unwrap();
        r.answer_probe_blocking(probe1);
        assert_eq!(vec!["a"], r.drain_inputs());

        // Next probe finds Neovim still blocking: releases pane 1's `j` after
        // the timeout, flushing `<Esc>` first instead of combining into `<M-j>`.
        r.gate.settling = false;
        r.gate.probe_again(&mut r.nvim, &mut r.fwds).unwrap();
        let probe2 = r.gate.probe.unwrap();
        r.answer_probe_blocking(probe2);
        assert_eq!(vec!["<Esc>", "j"], r.drain_inputs());
    }

    #[test]
    fn same_pane_reads_within_escape_timeout_still_combine() {
        let mut r = Rig::new();
        let t0 = Instant::now();
        let short = Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS) - 1);

        r.gate.switch_to(&mut r.nvim, 100, 1).unwrap();
        let req = r.gate.in_flight().unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"\x1b", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 2, b"a", t0)
            .unwrap();
        r.gate
            .send_at(&mut r.nvim, &mut r.fwds, 1, b"j", t0 + short)
            .unwrap();

        r.answer_switch(req);
        assert_eq!(vec!["a", "<M-j>"], r.drain_inputs());
    }
}
