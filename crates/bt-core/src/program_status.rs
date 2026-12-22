//! What a pane's program says of itself (`OSC 7501`), as the application shows it: a tab's ring,
//! the side column's Activity, the question a blocked agent asks.
//!
//! **The rules of the records are not here.** What a report may say, how it is read, which records
//! a clear, a prompt or the cap takes, and `OSC 9 ; 4` standing in for the root record are
//! `kablo_proto::program_status`, one set of rules that the relay's screen reads the same bytes
//! with (so a terminal that nobody shows keeps the same records the pane would). What is here is
//! what only a surface needs: *what it shows*.
//!
//! **A record is what the last report said; the surface carries more.** A report that names no
//! `app` or `title` leaves the record without them, and the tab's icon and the side column must not
//! go anonymous for it (a progress update does not make the program anonymous): each record has a
//! row beside it that carries the last `app` and `title` that were said, and the moment it entered
//! its state as an [`Instant`] (the records read no clock). The row goes with its record.
//!
//! **`app` is kept to be looked up, never shown** ([`ProgramStatus::app`]): a restricted name of at
//! most 32 bytes, which the tab's icon matches against a table of known programs. The answer is the
//! root record's name, else the most recently updated record's that has one, and it goes with its
//! record: a `clear`, or the next prompt for a record still alive. A `done` or `error` record
//! survives the prompt, so its name does too — the program's result is still on show.
//!
//! **`msg` is shown only while the record is blocked** ([`ProgramReport::message`]): it is the
//! question the user cannot see. `kind` is validated and kept by the records and is not shown by
//! any surface yet; a text nobody reads is attack surface for nothing, and whoever shows one
//! neutralizes bidirectional and invisible formatting characters on the way out.
//!
//! **`progress` is the working record's alone** ([`ProgramActivity::progress`]): a tab fills its
//! ground by it. A number, so there is nothing to neutralize. How work that said it ended is
//! decided here too ([`Worked`]), in the order of the bytes: a surface that put it together from
//! the ends it counts would take another command's end for this work's.
//!
//! **An agent's last reply** is one more text beside the records, not in one: it does not come in
//! an `OSC 7501` report but from the agent's hook through the app channel (`bateri message`), so
//! [`ProgramStatus::set_reply`] is how it enters. It is cleaned like a notification's text
//! ([`crate::notify`]: control, bidirectional and invisible characters go) and held while a record
//! is: it goes with the last one, at the shell's prompt (`prompt`) or at `state=clear`, which is
//! when the program ended. A `done` or `error` record survives the prompt, and so does the reply
//! with it. Text that arrives with no record to hold it is dropped, so a reply never outlives the
//! program that said it. It is shown beside the tab ([`ProgramReport::reply`]).
//!
//! **Not in `Term`.** The records live in the shell ledger beside the other terminal-owned state,
//! so no `Session` method that changes the grid is involved. They are rebuilt from the bytes when a
//! terminal is shown again, and **seeded** ([`ProgramStatus::seed`]) from what the terminal's relay
//! kept when the program reported before the application did: a restart of the application does
//! not blank the ring of an agent that is working.
//!
//! **What reads them.** [`ProgramStatus::activity`] — the tab's indicator: a program that reports
//! owns the "running" ring (it spins while the program works and stands still while it waits for
//! the user — after a `done` of the command still open too, which an agent says at the end of
//! every turn), a blocked program is a question the user cannot see, and a record entering `done`
//! or `error` counts as an end the way a command's `D` does.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use kablo_proto::program_status::{self as shared, Records};
use kablo_proto::v1::StatusRecord;

pub use kablo_proto::program_status::State;
pub(crate) use kablo_proto::program_status::{
    PROGRESS_OSC, Report, STATUS_OSC, STATUS_PAYLOAD_LIMIT, parse, progress,
};

/// The agent's last reply, bytes after cleaning. `bateri message` cuts to the same length before
/// it sends, so this is the bound of a sender that does not.
const MAX_REPLY: usize = 1000;

/// The upper bound of the `ESC ] 9 ;` payload, in bytes. `4;3;100` is seven; the
/// arm also carries iTerm2's notification text ([`crate::notify::osc9`]), so the bound
/// is the notification's — past it the sequence is dropped and skipped to its
/// terminator, silently.
pub(crate) const PROGRESS_PAYLOAD_LIMIT: usize = crate::notify::NOTIFY_PAYLOAD_LIMIT;

/// What the terminal answers to `OSC 7501 ; ?`: the same body, so a program that
/// asked knows the terminal reads reports. Fixed bytes — nothing of the stream is
/// in it, so it is the same class of answer as a device-attributes reply.
pub(crate) const SUPPORT_REPLY: &str = "\x1b]7501;?\x1b\\";

/// What a tab reads: the reporting program's side of its indicator
/// ([`crate::Activity::program`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramActivity {
    /// How long the longest-working record has worked; `None` when nothing works
    /// (the program is idle or waiting for the user).
    pub working: Option<Duration>,
    /// A record waits for the user.
    pub blocked: bool,
    /// How far the work is, `1..=100` (`ProgramStatus::progress`); `None` when nothing works, or
    /// when what works does not say.
    pub progress: Option<u8>,
}

/// How work that said its percentage ended ([`ProgramStatus::worked`]): what a tab whose ground
/// filled with it plays out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Worked {
    /// The program said `done`, or left its report working and its command ended with 0.
    Done,
    /// The program said `error`, or left its report working and its command failed.
    Failed,
    /// It was stopped (⌃C), or the program took its report back or went on without a number:
    /// nothing came of it that there is to say.
    Stopped,
}

/// The exit code a shell gives a command the person stopped with ⌃C: 128 and SIGINT.
const INTERRUPTED: i32 = 130;

/// What a pane's reporting program says of itself ([`ProgramStatus::report`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramReport {
    /// The state the user sees.
    pub state: State,
    /// How long it has been in it: a duration, not an instant, so a reader
    /// with another clock compares nothing.
    pub held: Duration,
    /// What the program calls the work.
    pub title: Option<String>,
    /// What a blocked program asks.
    pub message: Option<String>,
    /// The last thing an agent in the pane said ([`ProgramStatus::set_reply`]).
    pub reply: Option<String>,
}

/// What the surface carries beside a record.
#[derive(Clone, Debug)]
struct Row {
    /// The record's update and entry numbers when the row was last made to agree with it: the row
    /// is stale when the record's `updated` is another.
    updated: u64,
    entered: u64,
    /// When the record entered its state: a report that repeats the state (a progress update) keeps
    /// it, so a ring's clock and the counter run on.
    since: Instant,
    /// The program's name as the last report that gave one said it.
    app: Option<String>,
    /// What the program calls the work, as `app`.
    title: Option<String>,
}

/// The terminal's records, by id, and what the surface carries beside them.
#[derive(Debug, Default)]
pub(crate) struct ProgramStatus {
    records: Records,
    rows: BTreeMap<String, Row>,
    /// What the agent last said, cleaned; held while a record is.
    reply: Option<String>,
    /// The records' clock ([`Records::clock`]) at the shell's last prompt, or at a seed: a record
    /// updated after it was reported in the command still open, so its program is still there
    /// ([`Self::activity`]) — a `done` included, which an agent says at the end of every turn
    /// and then waits for its user.
    prompted_at: u64,
    /// The records' clock when the work that says its percentage began to say it: a result
    /// entered after it is that work's.
    filled_at: u64,
    /// How the last work that said its percentage ended; `None` before the first.
    worked: Option<Worked>,
    /// The code of the command that ended last, until the prompt that follows it takes it: what
    /// becomes of a report the program left working is what its command says.
    exit: Option<i32>,
}

impl ProgramStatus {
    /// Applies a progress report ([`progress`]) unless the terminal has met
    /// `OSC 7501` since; `true` if anything the tab reads may have changed.
    pub(crate) fn apply_progress(&mut self, report: Report, now: Instant) -> bool {
        let filled = self.progress().is_some();
        let changed = self.records.apply_progress(report);
        self.settle(now);
        self.follow_work(filled, None);
        changed
    }

    /// Applies an `OSC 7501` report; `true` if anything the tab reads may have
    /// changed.
    pub(crate) fn apply(&mut self, report: Report, now: Instant) -> bool {
        let filled = self.progress().is_some();
        let changed = self.records.apply(report);
        self.settle(now);
        self.follow_work(filled, None);
        changed
    }

    /// Notes where work that says its percentage begins and how it ends, after the records
    /// changed: `filled` is whether a percentage was said before the change, `left` what the
    /// program's command says of a report it left working (a prompt took it).
    fn follow_work(&mut self, filled: bool, left: Option<Worked>) {
        match (filled, self.progress().is_some()) {
            (false, true) => self.filled_at = self.records.clock(),
            (true, false) => {
                let came = |state: State| {
                    self.records
                        .iter()
                        .any(|record| record.state == state && record.entered > self.filled_at)
                };
                self.worked = Some(left.unwrap_or_else(|| {
                    if came(State::Error) {
                        Worked::Failed
                    } else if came(State::Done) {
                        Worked::Done
                    } else {
                        Worked::Stopped
                    }
                }));
            }
            _ => {}
        }
    }

    /// How the last work that said its percentage ended; `None` before the first. It stays until
    /// the next one ends, so a reader that looks late reads the same.
    pub(crate) fn worked(&self) -> Option<Worked> {
        self.worked
    }

    /// The shell said a command ended, with `exit`: kept for the prompt that follows.
    pub(crate) fn command_ended(&mut self, exit: Option<i32>) {
        self.exit = exit;
    }

    /// Makes the rows agree with the records after the records changed: a row of a record that is
    /// gone goes, a record a report replaced carries what its report did not say, and the clock of
    /// a record that entered a state starts at `now`.
    fn settle(&mut self, now: Instant) {
        let Self { records, rows, .. } = self;
        rows.retain(|id, _| records.get(id).is_some());
        for record in records.iter() {
            match rows.get_mut(&record.id) {
                Some(row) if row.updated == record.updated => {}
                Some(row) => {
                    if row.entered != record.entered {
                        row.since = now;
                    }
                    row.entered = record.entered;
                    row.updated = record.updated;
                    if record.app.is_some() {
                        row.app.clone_from(&record.app);
                    }
                    if record.title.is_some() {
                        row.title.clone_from(&record.title);
                    }
                }
                None => {
                    rows.insert(
                        record.id.clone(),
                        Row {
                            updated: record.updated,
                            entered: record.entered,
                            since: now,
                            app: record.app.clone(),
                            title: record.title.clone(),
                        },
                    );
                }
            }
        }
        if records.is_empty() {
            self.reply = None;
        }
    }

    /// A new shell prompt began: what was running there has ended. Working,
    /// blocked and idle records go; `done` and `error` stay — they are results
    /// the user has not seen — and from here on they are a command's before
    /// ([`Self::activity`]). `true` if anything went.
    pub(crate) fn prompt(&mut self) -> bool {
        let filled = self.progress().is_some();
        let left = match self.exit.take() {
            Some(0) => Worked::Done,
            Some(INTERRUPTED) | None => Worked::Stopped,
            Some(_) => Worked::Failed,
        };
        let went = self.records.prompt();
        self.prompted_at = self.records.clock();
        self.settle(Instant::now());
        self.follow_work(filled, Some(left));
        went
    }

    /// How many times a record entered `done`: a count that only grows, which the tab compares
    /// between two looks like a command's ends.
    pub(crate) fn done(&self) -> u64 {
        self.records.done()
    }

    /// How many times a record entered `error`, counted as [`Self::done`].
    pub(crate) fn failed(&self) -> u64 {
        self.records.failed()
    }

    /// The agent said something (`bateri message`): kept, cleaned, for [`Self::report`]. `true` if
    /// what the tab reads changed. Nothing is kept while no record is there to hold it, and an
    /// empty text (nothing left once cleaned) leaves the last reply as it was.
    pub(crate) fn set_reply(&mut self, text: &str) -> bool {
        if self.records.is_empty() {
            return false;
        }
        let Some(text) = crate::notify::clean(text.as_bytes(), MAX_REPLY) else {
            return false;
        };
        if self.reply.as_deref() == Some(text.as_str()) {
            return false;
        }
        self.reply = Some(text);
        true
    }

    /// What the terminal's relay kept of the program's records, put in the place of what this
    /// terminal has not read: the application began to show a terminal whose program reported
    /// before it did (it was started again, or the terminal was in the background), and the bytes
    /// of the past are not read for reports (a picture carries the screen and the shell's marks,
    /// not the records). `now_epoch` is the time in seconds since the Unix epoch the relay's
    /// times are read against.
    ///
    /// Only a terminal that has read **no** report seeds — not one, not a `clear`, not an
    /// `OSC 9 ; 4` — so a report the reader has read since is never overwritten by what the relay
    /// kept before it. The seed is no end: the counters of results do not move. A record the rules
    /// refuse (a state or a name outside what the protocol says, a text over its bound) is left
    /// out whole. `true` if anything was put.
    pub(crate) fn seed(&mut self, kept: &[StatusRecord], now_epoch: u64, now: Instant) -> bool {
        if self.records.native() || self.records.clock() != 0 {
            return false;
        }
        let mut decoded = Vec::new();
        let mut number = 0_u64;
        let mut held = Vec::new();
        for record in kept {
            let Some(Report::Set(set)) = seed_report(record, &mut decoded) else {
                continue;
            };
            number = number.saturating_add(1);
            held.push((set.id.clone(), record.since));
            self.records
                .insert(shared::Record::from_set(set, number, number));
        }
        if held.is_empty() {
            return false;
        }
        self.records.restore(number, true, 0, 0);
        // The relay does not say which command a result is of: a `done` it kept may be a
        // program's that ended long ago, under a command that runs now and reports nothing. A
        // seeded result is taken as one before the last prompt; a live record still owns the
        // ring, and the program's next report says the rest.
        self.prompted_at = self.records.clock();
        self.settle(now);
        self.follow_work(false, None);
        for (id, since) in held {
            let Some(row) = self.rows.get_mut(&id) else {
                continue;
            };
            if let Some(since) = since {
                let held = Duration::from_secs(now_epoch.saturating_sub(since));
                row.since = now.checked_sub(held).unwrap_or(now);
            }
        }
        true
    }

    /// The reporting program's name, to be looked up in a table and never
    /// shown: the root record's, else the most recently updated record's
    /// that carries one; `None` when no record does. It leaves with its record.
    pub(crate) fn app(&self) -> Option<&str> {
        let root = self.rows.get("").and_then(|row| row.app.as_deref());
        root.or_else(|| {
            self.rows
                .values()
                .filter(|row| row.app.is_some())
                .max_by_key(|row| row.updated)
                .and_then(|row| row.app.as_deref())
        })
    }

    /// What the pane's program says of itself, for the side column's Activity
    /// and the tab's details: the record that decides what the user sees — a
    /// question first, then work, a failure, a finish, rest — with how long it
    /// has been so, the work's title (that record's, else the newest one's),
    /// what a blocked program asks and what the agent last said. `None` while
    /// no record is there.
    pub(crate) fn report(&self, now: Instant) -> Option<ProgramReport> {
        let rank = |state: State| match state {
            State::Blocked => 4,
            State::Working => 3,
            State::Error => 2,
            State::Done => 1,
            State::Idle => 0,
        };
        let since =
            |record: &shared::Record| self.rows.get(&record.id).map_or(now, |row| row.since);
        // The highest state; among equals the one that entered it first, so a
        // long piece of work and a long wait read as long.
        let decisive = self.records.iter().max_by(|a, b| {
            rank(a.state)
                .cmp(&rank(b.state))
                .then(since(b).cmp(&since(a)))
        })?;
        let title = self
            .rows
            .get(&decisive.id)
            .and_then(|row| row.title.clone())
            .or_else(|| {
                self.rows
                    .values()
                    .filter(|row| row.title.is_some())
                    .max_by_key(|row| row.updated)
                    .and_then(|row| row.title.clone())
            });
        Some(ProgramReport {
            state: decisive.state,
            held: now.saturating_duration_since(since(decisive)),
            title,
            message: decisive
                .msg
                .clone()
                .filter(|_| decisive.state == State::Blocked),
            reply: self.reply.clone(),
        })
    }

    /// What the tab reads; `None` while no program has reported in the command still open — no
    /// record, or only results of a command before the shell's last prompt — and the shell's own
    /// marks are then the whole story. A program that has reported in it is there, whatever it
    /// said: working, waiting, blocked, or done or failed with its turn and waiting for its user
    /// (an agent says `done` at the end of every turn and goes on running). Its ring turns only
    /// while it says it works.
    pub(crate) fn activity(&self, now: Instant) -> Option<ProgramActivity> {
        // A live record, or a result reported in the command still open.
        let mut there = false;
        let mut working: Option<Duration> = None;
        let mut blocked = false;
        for record in self.records.iter() {
            there |= record.state.live() || record.updated > self.prompted_at;
            match record.state {
                State::Working => {
                    let since = self.rows.get(&record.id).map_or(now, |row| row.since);
                    let elapsed = now.saturating_duration_since(since);
                    working = Some(working.map_or(elapsed, |longest| longest.max(elapsed)));
                }
                State::Blocked => blocked = true,
                State::Idle | State::Done | State::Error => {}
            }
        }
        there.then_some(ProgramActivity {
            working,
            blocked,
            progress: self.progress(),
        })
    }

    /// How far the work is: the root record's own number, which is the program's word for all of
    /// its work, else that of the piece furthest behind: the work is over when that one is. 0 is
    /// no number: a program that does not know how far it is says it too (`OSC 9 ; 4 ; 3 ; 0`), and
    /// the ring says all there is to say of work that has not moved.
    fn progress(&self) -> Option<u8> {
        let far = |record: &shared::Record| {
            record
                .progress
                .filter(|&progress| progress > 0 && record.state == State::Working)
        };
        let whole = self.records.get("").and_then(far);
        whole.or_else(|| self.records.iter().filter_map(far).min())
    }
}

/// The report that sets the record a relay kept, read by the rules a program's own report is read
/// by: the record is written as the payload of the report it would have come in and parsed, so
/// that no limit is the seed's own. `None` for one a word of which the payload's separators could
/// be taken from (a pair is `key=value` split at `:`), or that the rules refuse.
fn seed_report(record: &StatusRecord, decoded: &mut Vec<u8>) -> Option<Report> {
    let plain = |text: &str| !text.chars().any(|c| c.is_control() || c == ':' || c == '=');
    if ![Some(&record.id), Some(&record.state)]
        .into_iter()
        .chain([record.kind.as_ref(), record.app.as_ref()])
        .flatten()
        .all(|text| plain(text))
    {
        return None;
    }
    let mut payload = format!("state={}", record.state);
    if !record.id.is_empty() {
        payload.push_str(":id=");
        payload.push_str(&record.id);
    }
    if let Some(kind) = &record.kind {
        payload.push_str(":kind=");
        payload.push_str(kind);
    }
    if let Some(progress) = record.progress {
        payload.push_str(&format!(":progress={progress}"));
    }
    if let Some(app) = &record.app {
        payload.push_str(":app=");
        payload.push_str(app);
    }
    for (key, value) in [("title", &record.title), ("msg", &record.msg)] {
        if let Some(value) = value {
            payload.push(':');
            payload.push_str(key);
            payload.push('=');
            payload.push_str(&shared::base64_encode(value.as_bytes()));
        }
    }
    parse(payload.as_bytes(), decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kablo_proto::program_status::{MAX_APP, MAX_DEPTH, MAX_MSG, MAX_RECORDS, MAX_SEGMENT, Set};

    fn read(body: &str) -> Option<Report> {
        parse(body.as_bytes(), &mut Vec::new())
    }

    fn set(id: &str, state: State) -> Report {
        Report::Set(Set::new(id, state))
    }

    fn named(id: &str, state: State, app: &str) -> Report {
        let mut set = Set::new(id, state);
        set.app = Some(app.to_owned());
        Report::Set(set)
    }

    #[test]
    fn a_record_keeps_its_title_and_a_blocked_one_its_question() {
        // "Refactor" / "Allow edit?" / "Next".
        let now = Instant::now();
        let later = now + Duration::from_secs(90);
        let mut status = ProgramStatus::default();
        let report = |body: &str| read(body).expect("a report");
        status.apply(report("state=working:title=UmVmYWN0b3I="), now);
        let working = status.report(later).expect("a record");
        assert_eq!(working.state, State::Working);
        assert_eq!(working.title.as_deref(), Some("Refactor"));
        assert_eq!(working.message, None);
        assert_eq!(working.held, Duration::from_secs(90));
        // A question: its text is kept, the title stays from before.
        status.apply(report("state=blocked:msg=QWxsb3cgZWRpdD8="), later);
        let asking = status.report(later).expect("a record");
        assert_eq!(asking.state, State::Blocked);
        assert_eq!(asking.title.as_deref(), Some("Refactor"));
        assert_eq!(asking.message.as_deref(), Some("Allow edit?"));
        assert_eq!(asking.held, Duration::ZERO, "a new state starts its clock");
        // Out of the question, the question goes; a msg off the blocked state is not kept.
        status.apply(report("state=working:msg=QWxsb3cgZWRpdD8="), later);
        assert_eq!(status.report(later).expect("a record").message, None);
        // A new title replaces the old one.
        status.apply(report("state=idle:title=TmV4dA=="), later);
        assert_eq!(
            status.report(later).expect("a record").title.as_deref(),
            Some("Next")
        );
        // A question in another record outranks this one's rest.
        status.apply(report("state=blocked:id=sub"), later);
        assert_eq!(
            status.report(later).expect("a record").state,
            State::Blocked
        );
        status.apply(report("state=clear"), later);
        assert_eq!(status.report(later), None);
    }

    #[test]
    fn how_work_that_says_its_percentage_ended_is_the_programs_word_or_its_commands() {
        let now = Instant::now();
        let after = |bodies: &[&str], exit: Option<Option<i32>>| {
            let mut status = ProgramStatus::default();
            for body in bodies {
                status.apply(read(body).expect("a report"), now);
            }
            if let Some(exit) = exit {
                status.command_ended(exit);
                status.prompt();
            }
            status.worked()
        };
        let going = "state=working:progress=42";
        assert_eq!(after(&[going], None), None, "it goes on");
        // The program's own word.
        assert_eq!(after(&[going, "state=done"], None), Some(Worked::Done));
        assert_eq!(after(&[going, "state=error"], None), Some(Worked::Failed));
        assert_eq!(after(&[going, "state=clear"], None), Some(Worked::Stopped));
        assert_eq!(
            after(&[going, "state=blocked"], None),
            Some(Worked::Stopped)
        );
        // A `done` said, the command's code is not asked.
        assert_eq!(
            after(&[going, "state=done"], Some(Some(1))),
            Some(Worked::Done)
        );
        // Left working: the command that ran it says it, and ⌃C is a stop.
        assert_eq!(after(&[going], Some(Some(0))), Some(Worked::Done));
        assert_eq!(after(&[going], Some(Some(1))), Some(Worked::Failed));
        assert_eq!(after(&[going], Some(Some(130))), Some(Worked::Stopped));
        assert_eq!(after(&[going], Some(None)), Some(Worked::Stopped));
        // A result from before this work is not its end, and one piece that ended is not the end
        // of the rest.
        let retried = ["state=error", going, "state=clear:id=other", "state=idle"];
        assert_eq!(after(&retried, None), Some(Worked::Stopped));
        let earlier = [
            "state=done:id=a",
            "state=working:id=b:progress=9",
            "state=clear:id=b",
        ];
        assert_eq!(after(&earlier, None), Some(Worked::Stopped));
        let pieces = [
            "state=working:id=a:progress=9",
            "state=working:id=b:progress=5",
            "state=done:id=a",
        ];
        assert_eq!(after(&pieces, None), None);
        // Work that never said a percentage filled nothing.
        assert_eq!(after(&["state=working", "state=done"], None), None);
    }

    #[test]
    fn an_agents_reply_is_held_beside_the_records_and_goes_with_the_last() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        // With no record to hold it, a reply is not kept.
        assert!(!status.set_reply("Done."));
        status.apply(set("", State::Working), now);
        assert_eq!(status.report(now).expect("a record").reply, None);
        assert!(status.set_reply("Added a limiter and 12 tests."));
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("Added a limiter and 12 tests.")
        );
        // The same text again changes nothing the tab reads; a new one replaces the old.
        assert!(!status.set_reply("Added a limiter and 12 tests."));
        assert!(status.set_reply("The Redis fallback is still missing."));
        // The state changes under it: the reply stays (a new turn has not answered yet).
        status.apply(set("", State::Idle), now);
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("The Redis fallback is still missing.")
        );
        // A prompt takes the live records, and the reply with the last of them.
        assert!(status.prompt());
        assert_eq!(status.report(now), None);
        assert!(!status.set_reply("late"), "no record, no reply");
        status.apply(set("", State::Idle), now);
        assert_eq!(status.report(now).expect("a record").reply, None);
    }

    #[test]
    fn a_reply_stays_while_a_result_waits_and_goes_when_it_is_cleared() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Done), now);
        assert!(status.set_reply("All green."));
        // A `done` record survives the prompt, so its reply does.
        assert!(!status.prompt());
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("All green.")
        );
        // Another record going leaves the reply while one is left.
        status.apply(set("build", State::Working), now);
        assert!(status.prompt());
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("All green.")
        );
        status.apply(set("build", State::Working), now);
        assert!(status.apply(Report::Clear { id: "build".into() }, now));
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("All green.")
        );
        // `state=clear` of the rest takes it.
        assert!(status.apply(Report::Clear { id: String::new() }, now));
        status.apply(set("", State::Idle), now);
        assert_eq!(status.report(now).expect("a record").reply, None);
    }

    #[test]
    fn a_reply_is_cleaned_trimmed_and_bounded() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Idle), now);
        // Control characters, bidirectional overrides and invisible ones go.
        assert!(status.set_reply("  a\u{1b}[31mb \u{202e}c\u{200b}d\te\n  "));
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("a[31mb cde")
        );
        // Nothing left once cleaned: the last reply stays.
        assert!(!status.set_reply(" \u{1b}\u{202e}\n "));
        assert!(!status.set_reply(""));
        assert_eq!(
            status.report(now).expect("a record").reply.as_deref(),
            Some("a[31mb cde")
        );
        // Longer than the bound is cut at a character, never in one.
        assert!(status.set_reply(&"\u{20ac}".repeat(600)));
        let reply = status
            .report(now)
            .expect("a record")
            .reply
            .expect("a reply");
        assert_eq!(reply, "\u{20ac}".repeat(333));
        assert!(reply.len() <= MAX_REPLY);
    }

    #[test]
    fn the_query_is_a_question_mark() {
        assert_eq!(read("?"), Some(Report::Query));
        assert_eq!(read("?junk"), Some(Report::Query));
    }

    #[test]
    fn a_report_needs_a_state_and_the_root_has_no_id() {
        assert_eq!(read("state=working"), Some(set("", State::Working)));
        assert_eq!(read("app=cargo"), None, "no state");
        assert_eq!(read("state=sleeping"), None, "an unknown state drops it");
        assert_eq!(read(""), None);
    }

    #[test]
    fn unknown_keys_and_pairs_without_a_value_are_skipped() {
        assert_eq!(
            read("state=idle:future=1:junk:app=claude-code"),
            Some(named("", State::Idle, "claude-code"))
        );
        assert_eq!(read("state=idle:future=1:junk"), Some(set("", State::Idle)));
    }

    #[test]
    fn the_last_of_a_repeated_key_wins() {
        assert_eq!(read("state=idle:state=done"), Some(set("", State::Done)));
    }

    #[test]
    fn an_id_is_a_bounded_path() {
        assert_eq!(
            read("state=working:id=build/test"),
            Some(set("build/test", State::Working))
        );
        assert_eq!(read("state=working:id=a//b"), None, "an empty segment");
        assert_eq!(read("state=working:id=/a"), None);
        assert_eq!(read("state=working:id=a/"), None);
        assert_eq!(read("state=working:id=a b"), None, "outside the charset");
        let deep = ["a"; MAX_DEPTH + 1].join("/");
        assert_eq!(read(&format!("state=working:id={deep}")), None, "9 levels");
        let fine = ["a"; MAX_DEPTH].join("/");
        assert!(
            read(&format!("state=working:id={fine}")).is_some(),
            "8 levels"
        );
        let long = "x".repeat(MAX_SEGMENT + 1);
        assert_eq!(read(&format!("state=working:id={long}")), None);
        let wide = vec!["x".repeat(MAX_SEGMENT); 5].join("/");
        assert_eq!(
            read(&format!("state=working:id={wide}")),
            None,
            "over 128 bytes"
        );
    }

    #[test]
    fn the_app_is_read_whole_and_an_empty_one_is_none() {
        assert_eq!(
            read("state=working:app=Claude.Code_2+x"),
            Some(named("", State::Working, "Claude.Code_2+x"))
        );
        assert_eq!(read("state=working:app="), Some(set("", State::Working)));
        let longest = "a".repeat(MAX_APP);
        assert_eq!(
            read(&format!("state=working:app={longest}")),
            Some(named("", State::Working, &longest))
        );
        assert_eq!(read("state=working:app=a b"), None, "outside the charset");
        assert_eq!(read("state=working:app=a/b"), None, "no path");
    }

    #[test]
    fn the_app_is_kept_with_its_record_and_goes_with_it() {
        let mut status = ProgramStatus::default();
        let now = Instant::now();
        assert_eq!(status.app(), None, "nothing reported");
        status.apply(set("", State::Working), now);
        assert_eq!(status.app(), None, "a report that names none");
        status.apply(named("", State::Working, "claude-code"), now);
        assert_eq!(status.app(), Some("claude-code"));
        // A progress update that names none keeps the name.
        status.apply(read("state=working:progress=40").unwrap(), now);
        assert_eq!(status.app(), Some("claude-code"));
        // Another name replaces it.
        status.apply(named("", State::Idle, "codex"), now);
        assert_eq!(status.app(), Some("codex"));
        status.apply(Report::Clear { id: String::new() }, now);
        assert_eq!(status.app(), None, "cleared with its record");
    }

    #[test]
    fn the_root_names_the_program_else_the_latest_record_that_has_a_name() {
        let mut status = ProgramStatus::default();
        let now = Instant::now();
        status.apply(named("a", State::Working, "first"), now);
        status.apply(named("b", State::Working, "second"), now);
        status.apply(set("c", State::Working), now);
        assert_eq!(status.app(), Some("second"), "the latest with a name");
        status.apply(named("", State::Idle, "root"), now);
        assert_eq!(status.app(), Some("root"), "the root outranks the latest");
        status.apply(Report::Clear { id: "b".into() }, now);
        status.apply(Report::Clear { id: String::new() }, now);
        assert_eq!(status.app(), None);
    }

    #[test]
    fn a_prompt_ends_the_name_of_a_live_record_but_not_of_a_result() {
        let mut status = ProgramStatus::default();
        let now = Instant::now();
        status.apply(named("", State::Working, "claude"), now);
        assert!(status.prompt());
        assert_eq!(status.app(), None, "the program ended with its record");
        status.apply(named("", State::Done, "claude"), now);
        assert!(!status.prompt());
        assert_eq!(status.app(), Some("claude"), "its result is still on show");
    }

    #[test]
    fn the_progress_sequence_names_no_program() {
        let mut status = ProgramStatus::default();
        status.apply_progress(progress(b"4;1;50").unwrap(), Instant::now());
        assert_eq!(status.app(), None);
    }

    #[test]
    fn the_keys_the_terminal_does_not_keep_are_still_checked() {
        assert!(read("state=blocked:kind=permission:progress=40").is_some());
        assert_eq!(read("state=blocked:kind=nap"), None);
        assert_eq!(read("state=working:progress=101"), None);
        assert_eq!(read("state=working:progress=-1"), None);
        assert_eq!(read("state=working:progress=x"), None);
        assert_eq!(read("state=working:progress="), None);
        let app = "a".repeat(MAX_APP + 1);
        assert_eq!(read(&format!("state=idle:app={app}")), None);
    }

    #[test]
    fn free_text_is_base64_without_control_characters() {
        // "hi there" / "a\nb" / invalid UTF-8 (0xff).
        assert!(read("state=blocked:msg=aGkgdGhlcmU=").is_some());
        assert_eq!(read("state=blocked:msg=YQpi"), None, "a newline");
        assert_eq!(read("state=blocked:msg=/w=="), None, "not UTF-8");
        assert_eq!(read("state=blocked:msg=!!!!"), None, "not base64");
        assert!(read("state=idle:title=QQ==").is_some(), "one byte is fine");
        let big = "QUFB".repeat(MAX_MSG / 3 + 2);
        assert_eq!(
            read(&format!("state=idle:msg={big}")),
            None,
            "over 2048 decoded"
        );
    }

    #[test]
    fn the_progress_sequence_maps_onto_the_root_record() {
        let bar = |state, percent| {
            let mut set = Set::new("", state);
            set.progress = percent;
            Some(Report::Set(set))
        };
        assert_eq!(progress(b"4;1;50"), bar(State::Working, Some(50)));
        assert_eq!(progress(b"4;3"), bar(State::Working, None), "indeterminate");
        assert_eq!(
            progress(b"4;4;30"),
            bar(State::Working, Some(30)),
            "paused is not over"
        );
        assert_eq!(
            progress(b"4;2;80"),
            bar(State::Error, Some(80)),
            "the red bar"
        );
        assert_eq!(
            progress(b"4;1;150"),
            bar(State::Working, None),
            "a value out of range does not drop the bar"
        );
        assert_eq!(progress(b"4;1"), bar(State::Working, None));
        assert_eq!(progress(b"4;0"), Some(Report::Clear { id: String::new() }));
        assert_eq!(progress(b"4"), None, "no state");
        assert_eq!(progress(b"4;9"), None, "an unknown state");
        assert_eq!(progress(b"build finished"), None, "a notification's text");
        assert_eq!(progress(b"40;1"), None, "not the `4` field");
    }

    #[test]
    fn the_progress_sequence_stands_in_only_until_a_program_reports() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let work = progress(b"4;1;10").unwrap();
        assert!(status.apply_progress(work.clone(), now));
        assert!(status.activity(now).is_some_and(|a| a.working.is_some()));
        assert!(status.apply_progress(progress(b"4;0").unwrap(), now));
        assert_eq!(status.activity(now), None, "the bar was hidden");
        status.apply(Report::Query, now);
        assert!(
            status.apply_progress(work.clone(), now),
            "a question is no report"
        );
        status.apply(set("", State::Idle), now);
        assert!(
            !status.apply_progress(work, now),
            "the program speaks for itself"
        );
        assert_eq!(
            status.activity(now).map(|a| a.working),
            Some(None),
            "idle stays idle"
        );
    }

    #[test]
    fn clear_takes_the_record_and_its_children() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        for (id, state) in [
            ("", State::Working),
            ("build", State::Working),
            ("build/test", State::Blocked),
            ("builder", State::Working),
        ] {
            status.apply(set(id, state), now);
        }
        assert!(status.apply(Report::Clear { id: "build".into() }, now));
        assert!(status.records.get("").is_some());
        assert!(
            status.records.get("builder").is_some(),
            "a prefix is not a parent"
        );
        assert!(status.records.get("build").is_none());
        assert!(status.records.get("build/test").is_none());
        assert!(status.apply(Report::Clear { id: String::new() }, now));
        assert!(status.records.is_empty());
        assert!(
            !status.apply(Report::Clear { id: String::new() }, now),
            "nothing to clear"
        );
    }

    #[test]
    fn a_report_replaces_its_record_and_a_repeated_state_keeps_the_clock() {
        let start = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Working), start);
        let later = start + Duration::from_secs(5);
        status.apply(set("", State::Working), later);
        assert_eq!(
            status.activity(later).and_then(|activity| activity.working),
            Some(Duration::from_secs(5)),
            "a progress update does not restart the ring's clock"
        );
        status.apply(set("", State::Blocked), later);
        status.apply(set("", State::Working), later);
        assert_eq!(
            status.activity(later).and_then(|activity| activity.working),
            Some(Duration::ZERO),
            "a new stretch of work starts one"
        );
    }

    #[test]
    fn a_program_that_waits_reports_no_work_and_a_blocked_one_says_so() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        assert_eq!(status.activity(now), None, "nothing reports");
        status.apply(set("", State::Idle), now);
        assert_eq!(
            status.activity(now),
            Some(ProgramActivity {
                working: None,
                blocked: false,
                progress: None,
            }),
            "idle: the program is there and not working"
        );
        status.apply(set("agent", State::Blocked), now);
        assert_eq!(
            status.activity(now),
            Some(ProgramActivity {
                working: None,
                blocked: true,
                progress: None,
            })
        );
    }

    fn at(id: &str, state: State, percent: u8) -> Report {
        let mut set = Set::new(id, state);
        set.progress = Some(percent);
        Report::Set(set)
    }

    /// How far a program is: its own word for all of the work, else the piece furthest behind, and
    /// only of what works now.
    #[test]
    fn a_program_is_as_far_as_its_root_says_or_as_the_piece_furthest_behind() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let far = |status: &ProgramStatus| status.activity(now).and_then(|now| now.progress);
        status.apply(set("", State::Working), now);
        assert_eq!(far(&status), None, "work that says no number");
        status.apply(at("copy/a", State::Working, 80), now);
        status.apply(at("copy/b", State::Working, 30), now);
        assert_eq!(far(&status), Some(30));
        status.apply(at("", State::Working, 55), now);
        assert_eq!(far(&status), Some(55), "the root's is of all of it");
        status.apply(at("", State::Blocked, 55), now);
        assert_eq!(far(&status), Some(30), "a question is not work");
        status.apply(at("copy/b", State::Done, 100), now);
        assert_eq!(far(&status), Some(80));
        status.apply(at("copy/a", State::Error, 80), now);
        assert_eq!(far(&status), None);
    }

    /// 0 is no number. `OSC 9 ; 4 ; 3 ; 0` is what a program that does not know how far it is
    /// writes, and the tab would stand lit as one whose work never moves.
    #[test]
    fn work_that_has_not_moved_has_no_number() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply_progress(progress(b"4;3;0").expect("a report"), now);
        let there = status.activity(now).expect("it works");
        assert!(there.working.is_some());
        assert_eq!(there.progress, None);
        status.apply_progress(progress(b"4;1;1").expect("a report"), now);
        assert_eq!(status.activity(now).and_then(|now| now.progress), Some(1));
    }

    #[test]
    fn done_and_error_are_counted_once_each_time_they_are_entered() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Done), now);
        status.apply(set("", State::Done), now);
        assert_eq!(
            (status.done(), status.failed()),
            (1, 0),
            "a repeat is not an end"
        );
        status.apply(set("", State::Working), now);
        status.apply(set("", State::Error), now);
        status.apply(set("", State::Done), now);
        assert_eq!((status.done(), status.failed()), (2, 1));
    }

    /// A program that said `done` or `error` in the command still open is still there: an
    /// agent says `done` at the end of every turn and waits for its user, and the shell's
    /// command, open all along, would turn the ring beside it. It owns the ring, which stands
    /// still — unless a record of it works. From the shell's next prompt on its results are a
    /// command's before, and the shell's marks are the story again.
    #[test]
    fn a_result_of_the_command_still_open_keeps_its_program_there_until_the_prompt() {
        let now = Instant::now();
        let idle = Some(ProgramActivity {
            working: None,
            blocked: false,
            progress: None,
        });
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Working), now);
        status.apply(set("", State::Done), now);
        assert_eq!(status.activity(now), idle, "done: there, and not working");
        status.apply(set("", State::Error), now);
        assert_eq!(status.activity(now), idle, "error: the same");
        status.apply(set("child", State::Working), now);
        assert!(
            status.activity(now).is_some_and(|it| it.working.is_some()),
            "a record that works turns the ring beside the result"
        );
        status.apply(Report::Clear { id: "child".into() }, now);
        assert_eq!(status.activity(now), idle);
        // The shell's prompt: the command ended, and its program with it.
        status.prompt();
        assert_eq!(
            status.activity(now),
            None,
            "a result of a command before the prompt is no program that is there"
        );
        assert_eq!(
            status.records.len(),
            1,
            "the result is still there to be seen"
        );
        // A prompt with nothing to end moves the line all the same.
        status.apply(set("", State::Done), now);
        assert_eq!(status.activity(now), idle);
        assert!(!status.prompt(), "nothing live went");
        assert_eq!(status.activity(now), None);
    }

    #[test]
    fn a_prompt_ends_what_was_running_and_keeps_the_results() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        status.apply(set("a", State::Working), now);
        status.apply(set("b", State::Blocked), now);
        status.apply(set("c", State::Idle), now);
        status.apply(set("d", State::Done), now);
        status.apply(set("e", State::Error), now);
        assert!(status.prompt());
        assert_eq!(status.records.len(), 2);
        assert!(!status.prompt(), "nothing left to end");
    }

    #[test]
    fn the_oldest_update_is_evicted_past_the_cap() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        for index in 0..=MAX_RECORDS {
            status.apply(set(&format!("r{index}"), State::Working), now);
        }
        assert_eq!(status.records.len(), MAX_RECORDS);
        assert!(status.records.get("r0").is_none());
        assert!(status.records.get(&format!("r{MAX_RECORDS}")).is_some());
    }

    fn kept(id: &str, state: &str) -> StatusRecord {
        StatusRecord::new(id, state)
    }

    #[test]
    fn what_the_relay_kept_is_put_back_with_its_clock_and_what_it_said() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let mut root = kept("", "working");
        root.app = Some("claude-code".to_owned());
        root.title = Some("Refactor".to_owned());
        root.since = Some(1_000);
        let mut asking = kept("ask", "blocked");
        asking.msg = Some("Allow edit?".to_owned());
        asking.since = Some(1_090);
        assert!(status.seed(&[root, asking], 1_100, now));
        assert_eq!(status.app(), Some("claude-code"));
        let report = status.report(now).expect("a record");
        assert_eq!(
            report.state,
            State::Blocked,
            "the question outranks the work"
        );
        assert_eq!(report.message.as_deref(), Some("Allow edit?"));
        assert_eq!(report.held, Duration::from_secs(10));
        assert_eq!(
            status.activity(now),
            Some(ProgramActivity {
                working: Some(Duration::from_secs(100)),
                blocked: true,
                progress: None,
            }),
            "the ring turns for as long as the relay says the work has lasted"
        );
        assert_eq!(
            (status.done(), status.failed()),
            (0, 0),
            "a seed is no end of anything"
        );
    }

    #[test]
    fn a_result_the_relay_kept_is_no_new_end() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        assert!(status.seed(&[kept("", "done"), kept("b", "error")], 10, now));
        assert_eq!((status.done(), status.failed()), (0, 0));
        assert_eq!(
            status.activity(now),
            None,
            "the relay does not say which command its results are of: taken as before the prompt"
        );
        // The next time the program says done, it is an end: the seed only put the record back.
        status.apply(set("", State::Working), now);
        status.apply(set("", State::Done), now);
        assert_eq!(status.done(), 1);
    }

    #[test]
    fn a_seed_never_takes_the_place_of_a_report_the_reader_has_read() {
        let now = Instant::now();
        let relay = [kept("", "working")];
        // A report first.
        let mut status = ProgramStatus::default();
        status.apply(set("", State::Idle), now);
        assert!(!status.seed(&relay, 10, now));
        assert_eq!(status.report(now).expect("a record").state, State::Idle);
        // A `clear` is a report: the terminal knows the program has none.
        let mut status = ProgramStatus::default();
        status.apply(Report::Clear { id: String::new() }, now);
        assert!(!status.seed(&relay, 10, now));
        assert_eq!(status.report(now), None);
        // So is the progress bar, which the program's own reports will replace.
        let mut status = ProgramStatus::default();
        status.apply_progress(progress(b"4;1;10").expect("a bar"), now);
        assert!(!status.seed(&relay, 10, now));
        // And a seed is not read twice.
        let mut status = ProgramStatus::default();
        assert!(status.seed(&relay, 10, now));
        assert!(!status.seed(&[kept("", "idle")], 10, now));
        assert_eq!(status.report(now).expect("a record").state, State::Working);
    }

    #[test]
    fn what_comes_after_a_seed_replaces_it_and_a_clear_takes_it() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let mut root = kept("", "working");
        root.app = Some("claude-code".to_owned());
        assert!(status.seed(&[root], 10, now));
        status.apply(set("", State::Idle), now);
        let report = status.report(now).expect("a record");
        assert_eq!(report.state, State::Idle);
        assert_eq!(status.app(), Some("claude-code"), "the name is carried");
        status.apply(Report::Clear { id: String::new() }, now);
        assert_eq!(status.report(now), None);
        assert_eq!(status.app(), None);
    }

    #[test]
    fn a_record_the_rules_refuse_is_left_out_whole() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let mut long = kept("long", "working");
        long.title = Some("x".repeat(500));
        let mut named_wrongly = kept("named", "working");
        named_wrongly.app = Some("a b".to_owned());
        let records = [
            kept("", "sleeping"),
            // A separator in a word would read as another pair.
            kept("", "working:app=evil"),
            kept("a:b", "working"),
            kept("a=b", "working"),
            long,
            named_wrongly,
            kept("fine", "working"),
        ];
        assert!(status.seed(&records, 10, now));
        assert_eq!(status.records.len(), 1);
        assert!(status.records.get("fine").is_some());
        assert_eq!(status.app(), None, "nothing slipped in through a separator");
        assert!(!status.seed(&[kept("", "sleeping")], 10, now));
    }

    #[test]
    fn a_time_from_the_future_or_none_makes_a_record_as_old_as_the_seed() {
        let now = Instant::now();
        let mut status = ProgramStatus::default();
        let mut ahead = kept("a", "working");
        ahead.since = Some(500);
        let unknown = kept("b", "working");
        assert!(status.seed(&[ahead, unknown], 100, now));
        assert_eq!(
            status.activity(now),
            Some(ProgramActivity {
                working: Some(Duration::ZERO),
                blocked: false,
                progress: None,
            })
        );
    }
}
