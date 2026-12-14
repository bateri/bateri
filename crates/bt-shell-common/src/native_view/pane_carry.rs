//! What the terminal makes of a drag from one pane of it to another, as rules and not as AppKit
//! calls (specification §4.11 and §8.13).
//!
//! **Which panes run on one machine is proved by their programs, and the terminal only reads the
//! proof** ([`same_machine`]): each program made a pipe named by the token its `welcome` gave it
//! and said which other tokens it found open (`here`). A drag between two such panes moves
//! rather than copies, shows the cursor of a move, and asks the source for the path of each
//! file ([`Lends`]); between two panes that are not, it copies and the bytes cross the terminal.
//! The terminal never decides it from what it knows of the panes (a shell inside a shell and a
//! container with a file system of its own both make that guess wrong).
//!
//! **A terminal pane takes a path only where the file is on its machine** ([`terminal_way`]):
//! the source program proved the folder the terminal keeps on the terminal's machine is visible
//! to it (the `stage` of its `here`), and that folder is the one the terminal pane's machine has.
//! Any other file is copied into the shell's folder.

use std::time::{Duration, Instant};

/// How long the terminal waits for the programs of the source pane to say where the files are
/// (`lend`, specification §8.13) before it gives the pane the files it has paths of, and the
/// others by their handles (bytes): a drop is never held for a program that does not answer.
pub const LEND_WAIT: Duration = Duration::from_millis(1500);

/// What the terminal knows of the program of a pane for deciding about its machine: the token its
/// current `welcome` gave it and what it said in its `here`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Machine {
    /// The token of the program's `here`.
    pub token: Option<String>,
    /// The tokens the program found a pipe of.
    pub seen: Vec<String>,
}

/// Whether the programs of two panes run on one machine (§4.11): the one that started later found
/// the pipe of the one before, and a program that said nothing is on no machine but its own.
#[must_use]
pub fn same_machine(a: &Machine, b: &Machine) -> bool {
    let (Some(a_token), Some(b_token)) = (a.token.as_deref(), b.token.as_deref()) else {
        return false;
    };
    a.seen.iter().any(|seen| seen == b_token) || b.seen.iter().any(|seen| seen == a_token)
}

/// What is done with the files of a drag let go on a pane that takes files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// The files are moved: the target's program takes them where they are and the source loses
    /// them.
    Move,
    /// The files are copied: the source keeps them.
    Copy,
}

/// The way a pane that takes files answers a drag of another pane that it is over. `same` says the
/// two programs run on one machine; `moves` and `copies` are what the drag's operation mask
/// allows (the system takes the move out of the mask while ⌥ is held). A move needs the proof; a
/// copy needs nothing. `None`: neither is allowed.
#[must_use]
pub fn way(same: bool, moves: bool, copies: bool) -> Option<Way> {
    if same && moves {
        Some(Way::Move)
    } else if copies {
        Some(Way::Copy)
    } else {
        None
    }
}

/// What a program said about one file in its `lend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lent {
    /// Where the file is on the program's machine.
    pub path: String,
    /// The program's mark of what is at that path.
    pub mark: String,
}

/// The paths of the files of a drag the terminal has asked the source's program for, and what has
/// come: collected until every one has answered or [`LEND_WAIT`] has gone, whichever is first.
#[derive(Debug)]
pub struct Lends {
    /// The handle asked of the program for each file, in the order of the files (`None` for a
    /// file nobody was asked about), and what came for it.
    slots: Vec<(Option<String>, Option<Lent>)>,
    deadline: Instant,
}

impl Lends {
    /// A collection of what is asked by `handles` (one for each file of the drag, in its order),
    /// waiting until `deadline`.
    #[must_use]
    pub fn new(handles: Vec<Option<String>>, deadline: Instant) -> Self {
        Self {
            slots: handles.into_iter().map(|handle| (handle, None)).collect(),
            deadline,
        }
    }

    /// The program lent the file `handle` stands for. `false` where no file was asked by that
    /// handle or it has been lent already.
    pub fn lent(&mut self, handle: &str, lent: Lent) -> bool {
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|(asked, got)| got.is_none() && asked.as_deref() == Some(handle))
        else {
            return false;
        };
        slot.1 = Some(lent);
        true
    }

    /// Whether every file that was asked about has answered.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.slots
            .iter()
            .all(|(asked, got)| asked.is_none() || got.is_some())
    }

    /// Whether nothing is left to wait for at `now`: every answer is in, or the time is up.
    #[must_use]
    pub fn over(&self, now: Instant) -> bool {
        self.complete() || now >= self.deadline
    }

    /// The handles still waiting, which the terminal stops waiting for when it gives up.
    #[must_use]
    pub fn waiting(&self) -> Vec<String> {
        self.slots
            .iter()
            .filter_map(|(asked, got)| asked.as_ref().filter(|_| got.is_none()).cloned())
            .collect()
    }

    /// What came for each file, in the order of the files.
    #[must_use]
    pub fn into_lent(self) -> Vec<Option<Lent>> {
        self.slots.into_iter().map(|(_, got)| got).collect()
    }
}

/// What a terminal pane is handed of a file another pane carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalWay {
    /// The path of the file, typed after one space: the file is on the terminal's machine.
    Path,
    /// The file is copied into the folder the shell is in; nothing is typed.
    Copy,
}

/// Whether the file of a program that said `proved` in its `here` is on the machine of a terminal
/// pane: the folder the terminal keeps for the program's pane (`source_stage`) and the one it
/// keeps for the terminal pane (`terminal_stage`) are one folder of one machine, and the program
/// proved it sees it. A pane whose machine has no such folder (a plain `ssh`) is on a machine the
/// terminal can prove nothing of.
#[must_use]
pub fn terminal_way<S: PartialEq>(
    proved: bool,
    source_stage: Option<&S>,
    terminal_stage: Option<&S>,
) -> TerminalWay {
    match (proved, source_stage, terminal_stage) {
        (true, Some(source), Some(terminal)) if source == terminal => TerminalWay::Path,
        _ => TerminalWay::Copy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(token: &str, seen: &[&str]) -> Machine {
        Machine {
            token: Some(token.to_owned()),
            seen: seen.iter().map(|&seen| seen.to_owned()).collect(),
        }
    }

    /// The program that started later found the pipe of the one before, in either order; two
    /// that found nothing of each other, one that found a token that is not the other's, and a
    /// program that said nothing are not on one machine.
    #[test]
    fn two_panes_are_on_one_machine_when_either_found_the_others_pipe() {
        let earlier = machine("aa", &[]);
        let later = machine("bb", &["aa"]);
        assert!(same_machine(&earlier, &later));
        assert!(same_machine(&later, &earlier));
        assert!(!same_machine(&earlier, &machine("cc", &[])));
        assert!(!same_machine(&earlier, &machine("cc", &["zz"])));
        assert!(!same_machine(&Machine::default(), &later));
        assert!(!same_machine(&later, &Machine::default()));
        // A token the program found that is its own proves nothing of another.
        assert!(!same_machine(&machine("dd", &["dd"]), &earlier));
    }

    /// A move needs the proof and the system's allowing it; a copy needs only the system's.
    #[test]
    fn a_move_needs_the_proof_and_a_copy_does_not() {
        assert_eq!(way(true, true, true), Some(Way::Move));
        assert_eq!(way(true, false, true), Some(Way::Copy), "alt held: copy");
        assert_eq!(way(false, true, true), Some(Way::Copy), "no proof: copy");
        assert_eq!(way(true, true, false), Some(Way::Move));
        assert_eq!(
            way(false, true, false),
            None,
            "a move without proof is none"
        );
        assert_eq!(way(true, false, false), None);
    }

    /// The paths come as the programs answer, in the order of the files; the time stops the wait;
    /// a handle that is not asked, or that has answered, is not taken.
    #[test]
    fn lends_are_collected_until_all_have_answered_or_the_time_is_up() {
        let now = Instant::now();
        let mut lends = Lends::new(
            vec![Some("h1".to_owned()), None, Some("h3".to_owned())],
            now + Duration::from_secs(1),
        );
        let lent = |path: &str| Lent {
            path: path.to_owned(),
            mark: "1:2:f".to_owned(),
        };
        assert!(!lends.over(now));
        assert_eq!(lends.waiting(), ["h1", "h3"]);
        assert!(lends.lent("h3", lent("/c")));
        assert!(!lends.lent("h3", lent("/other")), "once");
        assert!(!lends.lent("nope", lent("/x")), "not asked");
        assert!(!lends.complete());
        assert!(!lends.over(now + Duration::from_millis(999)));
        assert!(lends.over(now + Duration::from_secs(1)), "the time is up");
        assert_eq!(lends.waiting(), ["h1"]);
        assert!(lends.lent("h1", lent("/a")));
        assert!(lends.complete());
        assert!(lends.over(now));
        let lent = lends.into_lent();
        assert_eq!(lent[0].as_ref().map(|lent| lent.path.as_str()), Some("/a"));
        assert!(lent[1].is_none(), "the file nobody asked about");
        assert_eq!(lent[2].as_ref().map(|lent| lent.path.as_str()), Some("/c"));
    }

    /// A path is typed only where the proof of the program names the folder of the terminal's own
    /// machine; every other file is copied.
    #[test]
    fn a_path_is_typed_only_for_a_file_on_the_terminals_machine() {
        let mac = Some(&"mac");
        let server = Some(&"server");
        assert_eq!(terminal_way(true, mac, mac), TerminalWay::Path);
        assert_eq!(terminal_way(true, server, server), TerminalWay::Path);
        assert_eq!(terminal_way(true, mac, server), TerminalWay::Copy);
        assert_eq!(terminal_way(false, mac, mac), TerminalWay::Copy);
        assert_eq!(terminal_way(true, None, mac), TerminalWay::Copy);
        assert_eq!(
            terminal_way(true, mac, None),
            TerminalWay::Copy,
            "a plain ssh"
        );
    }
}
