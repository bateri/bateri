//! The kinds of quit and the small decisions around them.
//!
//! What a quit does to the programs is kablo's table
//! ([`bt_shell_common::kablo::quit::fate`]): a pane's terminal lives in kablo and
//! outlives bateri unless the quit is Quit and End Programs. This module only
//! names the kind of quit ([`QuitKind`]) and holds the number and the question
//! that are not the table's.

use std::time::Duration;

/// The layout's delay after an edge (a window, a tab, a split, the focus, a
/// directory, a close). Edges come in bursts — a split moves the focus, a
/// restore opens many tabs, `cd` retitles — and one second folds a burst into
/// one layout while a crash in that second loses at most the window
/// arrangement of that second.
pub(crate) const LAYOUT_DELAY: Duration = Duration::from_secs(1);

/// Which quit this is — the one input of what the programs do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitKind {
    /// ⌘Q, the red buttons' last window, Dock ▸ Quit, logging out.
    Quit,
    /// bateri ▸ Quit and End Programs (⌥⌘Q): the programs end, after a
    /// question that is always asked.
    EndPrograms,
    /// Sparkle's relaunch: it never ends the programs — it wins over an
    /// ⌥⌘Q that happened to be pending.
    Relaunch,
}

impl QuitKind {
    /// What this quit is to the terminals the panes show
    /// ([`bt_shell_common::kablo::quit`]): they end with the programs, by the same table.
    pub(crate) fn event(self) -> bt_shell_common::kablo::quit::Event {
        use bt_shell_common::kablo::quit::Event;
        match self {
            QuitKind::Quit => Event::Quit,
            QuitKind::EndPrograms => Event::QuitAndEnd,
            QuitKind::Relaunch => Event::Update,
        }
    }

    /// The kind from Sparkle's relaunch flag and the ⌥⌘Q flag.
    pub(crate) fn of(relaunch: bool, end_programs: bool) -> QuitKind {
        match (relaunch, end_programs) {
            (true, _) => QuitKind::Relaunch,
            (false, true) => QuitKind::EndPrograms,
            (false, false) => QuitKind::Quit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_of_quit_lets_a_relaunch_win() {
        assert_eq!(QuitKind::of(false, false), QuitKind::Quit);
        assert_eq!(QuitKind::of(false, true), QuitKind::EndPrograms);
        assert_eq!(QuitKind::of(true, false), QuitKind::Relaunch);
        // An update never ends the programs, even with ⌥⌘Q pending.
        assert_eq!(QuitKind::of(true, true), QuitKind::Relaunch);
    }

    #[test]
    fn each_kind_of_quit_is_the_event_kablos_table_knows() {
        use bt_shell_common::kablo::quit::{Fate, fate};
        // Only Quit and End Programs ends a terminal; ⌘Q and an update keep every one.
        assert_eq!(fate(QuitKind::EndPrograms.event()), Fate::Ends);
        assert_eq!(fate(QuitKind::Quit.event()), Fate::Keeps);
        assert_eq!(fate(QuitKind::Relaunch.event()), Fate::Keeps);
    }
}
