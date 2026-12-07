//! Which window a self-attach shows when it names no file (#83, ADR 0012):
//! an unshown window, the current one first, then by tab page and window
//! order.

/// The unshown window a self-attached pane takes, if any. `current` is
/// Neovim's current window; `wins` the windows a pane could show, in tab
/// page order and then window order; `held` says which of them a pane
/// shows or one is on its way for. The current window counts only if it is
/// among `wins`: a float or an anchor isn't.
pub(crate) fn pick_unshown_window(
    current: i64,
    wins: &[i64],
    held: impl Fn(i64) -> bool,
) -> Option<i64> {
    if wins.contains(&current) && !held(current) {
        return Some(current);
    }
    wins.iter().copied().find(|&w| !held(w))
}
