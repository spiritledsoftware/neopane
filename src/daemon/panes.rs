//! The daemon's panes, found by id, Neovim window, Rex block or float group.
//!
//! A pane found here is only good until a pane is added or removed: it is a
//! borrow of `Panes`. What outlives one is the pane's `id` (never reused), so code that must call other `&mut` methods in
//! between holds the id and looks the pane up again (`by_id`/`by_id_mut`).
//! Each lookup has a `_mut` twin.

use super::event_loop::Loop;
use super::pane::{NeovimWindowHandle, Pane, SelfAttach};
use crate::attach::{Ending, PaneId, PaneIdRegistry};
use crate::screen::float_groups::Group;

pub(crate) struct Panes {
    pub list: Vec<Pane>,
    /// Never reused, so a stale token can't reach a newer pane.
    pub next_id: u32,
    /// The pane id of every requested pane, minted as it is added: good for
    /// one attach until its pane goes.
    pub ids: PaneIdRegistry,
}

impl Default for Panes {
    fn default() -> Panes {
        Panes {
            list: Vec::new(),
            next_id: 1,
            ids: PaneIdRegistry::new(),
        }
    }
}

impl Panes {
    /// Hangs up every pane still open, its attach ending as `ending` says,
    /// with Neovim's `exit` status if Neovim quit. (Dropping `Panes` does
    /// the same, as stopped.)
    pub(crate) fn deinit(&mut self, ending: Ending, exit: Option<u8>) {
        for mut p in self.list.drain(..) {
            if p.closing.is_none() {
                p.closing = Some(super::pane::Close::Shutdown);
            }
            p.deinit(ending, exit);
        }
    }

    /// Adds a pane that already has its id.
    pub(crate) fn add(&mut self, pane: Pane) -> &mut Pane {
        self.list.push(pane);
        self.list.last_mut().unwrap()
    }

    /// Adds a self-attached pane for `attach`, with the next id and a pane
    /// id, taken as it attaches.
    pub(crate) fn add_self_attached(&mut self, attach: SelfAttach) -> &mut Pane {
        let id = self.next_id;
        self.next_id += 1;
        let pane_id = self.ids.mint();
        self.ids.take(&pane_id).expect("just minted");
        let mut pane = Pane::self_attached(id, attach);
        pane.attach_id = Some(pane_id);
        self.add(pane)
    }

    /// The first self-attached pane still waiting for a window to show, in
    /// the order they attached, if any.
    pub(crate) fn self_attached_awaiting_window(&self) -> Option<&Pane> {
        self.self_attached_awaiting().next()
    }

    /// The self-attached panes still waiting for a window, in the order
    /// they attached.
    pub(crate) fn self_attached_awaiting(&self) -> impl Iterator<Item = &Pane> {
        self.list.iter().filter(|p| {
            p.is_self_attached()
                && p.layer.is_none()
                && p.neovim_window_handle.is_none()
                && p.terminal_surface.is_some()
                && p.closing.is_none()
        })
    }

    /// The first self-attached pane, not a float group pane: the one that
    /// takes Neovim's first window.
    pub(crate) fn first_self_attached(&self) -> Option<&Pane> {
        self.list
            .iter()
            .find(|p| p.is_self_attached() && p.layer.is_none())
    }

    /// `self_attached_awaiting_window`, to change.
    pub(crate) fn self_attached_awaiting_window_mut(&mut self) -> Option<&mut Pane> {
        let id = self.self_attached_awaiting_window()?.id;
        self.by_id_mut(id)
    }

    /// Adds a pane for `win`, with the next id and a new pane id.
    pub(crate) fn add_for_window(&mut self, win: NeovimWindowHandle) -> &mut Pane {
        let id = self.next_id;
        self.next_id += 1;
        let mut pane = Pane::from_neovim_window(id, win);
        pane.attach_id = Some(self.ids.mint());
        self.add(pane)
    }

    /// Adds a floating pane for group `g`, with the next id and a new pane id.
    pub(crate) fn add_for_group(&mut self, g: Group) -> &mut Pane {
        let id = self.next_id;
        self.next_id += 1;
        let mut pane = Pane::from_group(id, g);
        pane.attach_id = Some(self.ids.mint());
        self.add(pane)
    }

    /// Takes every pane's fds off `event_loop`, for before they are hung up.
    pub(crate) fn unregister_all(&self, event_loop: &Loop) {
        for p in &self.list {
            p.unregister_from(event_loop);
        }
    }

    /// Takes pane `i` off `event_loop`, hangs it up and forgets it. Set its
    /// `closing` first. Its pane id is good for no attach after.
    pub(crate) fn remove(&mut self, i: usize, event_loop: &Loop) {
        let pane = self.list.remove(i);
        if let Some(id) = &pane.attach_id {
            self.ids.expire(id);
        }
        pane.unregister_from(event_loop);
        pane.deinit(Ending::Closed, None);
    }

    /// The pane whose helper's hello names `id`.
    pub(crate) fn by_attach_id(&self, id: &PaneId) -> Option<&Pane> {
        self.list.iter().find(|p| p.attach_id.as_ref() == Some(id))
    }

    pub(crate) fn by_attach_id_mut(&mut self, id: &PaneId) -> Option<&mut Pane> {
        self.list
            .iter_mut()
            .find(|p| p.attach_id.as_ref() == Some(id))
    }

    pub(crate) fn index_of(&self, id: u32) -> Option<usize> {
        self.list.iter().position(|p| p.id == id)
    }

    pub(crate) fn by_id(&self, id: u32) -> Option<&Pane> {
        self.list.iter().find(|p| p.id == id)
    }

    pub(crate) fn by_id_mut(&mut self, id: u32) -> Option<&mut Pane> {
        self.list.iter_mut().find(|p| p.id == id)
    }

    pub(crate) fn by_win(&self, win: i64) -> Option<&Pane> {
        if win == 0 {
            return None;
        }
        self.list.iter().find(|p| p.holds(win))
    }

    pub(crate) fn by_win_mut(&mut self, win: i64) -> Option<&mut Pane> {
        if win == 0 {
            return None;
        }
        self.list.iter_mut().find(|p| p.holds(win))
    }

    /// The pane of the pane provider's terminal `t`.
    pub(crate) fn by_terminal(&self, t: &str) -> Option<&Pane> {
        self.list
            .iter()
            .find(|p| p.terminal.as_ref().is_some_and(|x| x.as_str() == t))
    }

    pub(crate) fn by_layer_key(&self, key: i64) -> Option<&Pane> {
        self.list
            .iter()
            .find(|p| p.layer.is_some_and(|l| l.group.key == key))
    }
}

impl Drop for Panes {
    fn drop(&mut self) {
        self.deinit(Ending::Stopped, None);
    }
}
