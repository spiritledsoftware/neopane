//! The pane providers, and choosing one:
//!
//! - `rex`: Rex's, built in, running inside the daemon.
//! - `command`: the command runner, which runs a table's capabilities as
//!   commands: the user's own tables, and the built-in ones.
//! - `builtin`, `tmux`, `herdr`, `zellij`, `herdr_app` and `tern`: the
//!   hidden `provider builtin NAME CAPABILITY` command, which the built-in
//!   tables run, and what it does for each.
//! - `choose`: choosing a pane provider for a self-attach.
//! - `check`: `provider check`, which chooses as a self-attach here would,
//!   and reports it.
//! - `deadline`: waiting on a socket or a command with a deadline, for
//!   the built-in commands.
//! - `measure`: the least-squares chrome fit and line-extent scan shared
//!   by the built-in layout reports.
//! - `tty`: a terminal's device, and what the process table says of a
//!   process, for any `find` to prove a terminal.
//!
//! The daemon holds the one chosen as a `Box<dyn PaneProvider>`, and knows
//! nothing more of it.

use crate::config::{Capability, Choice, Provider};

pub mod builtin;
pub mod check;
pub(crate) mod choose;
pub(crate) mod command;
pub(crate) mod deadline;
pub(crate) mod herdr;
pub(crate) mod herdr_app;
pub(crate) mod measure;
pub(crate) mod rex;
pub(crate) mod tern;
pub(crate) mod tmux;
pub(crate) mod tty;
pub(crate) mod zellij;

/// What a table is in a choice: a whole table, or one side of a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Whole,
    Terminal,
    Layout,
}

impl Role {
    /// As the choice and report name it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Role::Whole => "whole",
            Role::Terminal => "terminal",
            Role::Layout => "layout",
        }
    }

    /// The capabilities it gives.
    pub(crate) fn uses(self, c: Capability) -> bool {
        match self {
            Role::Whole => true,
            Role::Terminal => c.is_terminal(),
            Role::Layout => c.is_layout(),
        }
    }

    /// Whether its table lists capability `cap`: one it gives, a one-step
    /// one on a terminal side (absent from a pair), or one ignored.
    pub(crate) fn lists(self, cap: Capability, ignored: bool) -> bool {
        self.uses(cap) || (self == Role::Terminal && cap.is_one_step()) || ignored
    }

    pub(crate) fn gives_layout(self) -> bool {
        self != Role::Terminal
    }

    pub(crate) fn gives_terminals(self) -> bool {
        self != Role::Layout
    }
}

/// The tables `choice` uses, each with its role.
pub(crate) fn tables(choice: &Choice) -> Vec<(&Provider, Role)> {
    match choice {
        Choice::Whole(p) => vec![(p, Role::Whole)],
        Choice::Pair(pair) => pair
            .terminal
            .iter()
            .map(|t| (t, Role::Terminal))
            .chain(pair.layout.iter().map(|l| (l, Role::Layout)))
            .collect(),
        Choice::None | Choice::Builtin(_) => Vec::new(),
    }
}
