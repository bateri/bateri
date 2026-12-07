use kablo_proto::v1::{
    Activity as Said, ClientName, Exit, Notice, State, StatusRecord, TerminalState,
};

use super::*;

fn id(name: &str) -> SessionId {
    SessionId::new(name).expect("an id")
}

/// A running terminal that wrote at `output_at`.
fn status(name: &str, output_at: Option<u64>) -> Status {
    let mut status = Status::new(id(name));
    status.output_at = output_at;
    status
}

fn names(found: &[Background]) -> Vec<&str> {
    found.iter().map(|b| b.terminal.as_str()).collect()
}

fn listed(statuses: Vec<Status>) -> Roster {
    let mut roster = Roster::default();
    roster.apply(&Event::Listed(statuses));
    roster
}

fn shown_nowhere(_: &SessionId) -> bool {
    false
}

/// The two halves of the list, one at a time.
trait Halves {
    fn background(
        &self,
        account: &str,
        host: &str,
        argv: &[String],
        hidden: impl Fn(&SessionId) -> bool,
    ) -> Vec<Background>;
    fn elsewhere(
        &self,
        account: &str,
        host: &str,
        argv: &[String],
        hidden: impl Fn(&SessionId) -> bool,
    ) -> Vec<Background>;
}

impl Halves for Roster {
    fn background(
        &self,
        account: &str,
        host: &str,
        argv: &[String],
        hidden: impl Fn(&SessionId) -> bool,
    ) -> Vec<Background> {
        self.split(account, host, argv, hidden).0
    }

    fn elsewhere(
        &self,
        account: &str,
        host: &str,
        argv: &[String],
        hidden: impl Fn(&SessionId) -> bool,
    ) -> Vec<Background> {
        self.split(account, host, argv, hidden).1
    }
}

#[test]
fn what_the_server_lists_is_what_runs_in_the_background_the_last_to_write_first() {
    let roster = listed(vec![
        status("quiet", None),
        status("old", Some(100)),
        status("recent", Some(900)),
        status("middle", Some(500)),
    ]);
    let found = roster.background("u@rasp:22", "rasp", &[], shown_nowhere);
    assert_eq!(names(&found), ["recent", "middle", "old", "quiet"]);
    assert_eq!(found[0].account, "u@rasp:22");
    assert_eq!(found[0].host, "rasp");
}

#[test]
fn a_terminal_that_a_pane_shows_or_that_was_asked_to_end_is_not_in_the_background() {
    let roster = listed(vec![
        status("here", Some(3)),
        status("ending", Some(2)),
        status("away", Some(1)),
    ]);
    let hidden = |terminal: &SessionId| matches!(terminal.as_str(), "here" | "ending");
    let found = roster.background("a", "rasp", &[], hidden);
    assert_eq!(names(&found), ["away"]);
}

#[test]
fn only_a_running_terminal_is_in_the_background() {
    let mut ended = status("ended", Some(9));
    ended.state = State::ENDED;
    let mut broken = status("broken", Some(8));
    broken.state = State::BROKEN;
    let roster = listed(vec![ended, broken, status("running", Some(1))]);
    let found = roster.background("a", "rasp", &[], shown_nowhere);
    assert_eq!(names(&found), ["running"]);
}

#[test]
fn the_times_the_server_says_are_read_as_they_are() {
    let mut full = status("busy", Some(1_000));
    full.started = Some(400);
    full.front_started = Some(700);
    full.front_is_own = Some(false);
    full.clients = 2;
    let roster = listed(vec![full]);
    let [found] = &roster.background("a", "rasp", &[], shown_nowhere)[..] else {
        panic!("one terminal");
    };
    assert_eq!(
        (
            found.started,
            found.front_started,
            found.front_is_own,
            found.output_at,
            found.clients
        ),
        (Some(400), Some(700), Some(false), Some(1_000), 2)
    );
    assert_eq!(
        found.activity(1_420),
        Activity::Running(Some(Duration::from_secs(720))),
        "a program in front since 700 has run twelve minutes at 1420"
    );
}

#[test]
fn a_shell_waiting_is_idle_since_its_last_output_and_an_unknown_one_says_nothing() {
    let mut waiting = status("shell", Some(1_000));
    waiting.started = Some(400);
    waiting.front_is_own = Some(true);
    let mut silent = status("silent", None);
    silent.started = Some(400);
    silent.front_is_own = Some(true);
    let roster = listed(vec![waiting, silent, status("old-relay", Some(5))]);
    let found = roster.background("a", "rasp", &[], shown_nowhere);
    let by_name = |name: &str| {
        found
            .iter()
            .find(|b| b.terminal.as_str() == name)
            .expect("it")
    };
    assert_eq!(
        by_name("shell").activity(2_000),
        Activity::Idle { since: Some(1_000) }
    );
    assert_eq!(
        by_name("silent").activity(2_000),
        Activity::Idle { since: Some(400) },
        "no output yet: since its start"
    );
    assert_eq!(by_name("old-relay").activity(2_000), Activity::Unknown);
}

#[test]
fn an_answer_to_a_list_replaces_the_cache_and_an_answer_to_a_status_sets_one_terminal() {
    let mut roster = listed(vec![status("a", Some(1)), status("b", Some(2))]);
    roster.apply(&Event::Listed(vec![
        status("b", Some(2)),
        status("c", Some(3)),
    ]));
    assert_eq!(
        names(&roster.background("x", "h", &[], shown_nowhere)),
        ["c", "b"],
        "a is gone from the server"
    );
    roster.apply(&Event::Status(status("b", Some(10))));
    roster.apply(&Event::Created(status("d", Some(4))));
    assert_eq!(
        names(&roster.background("x", "h", &[], shown_nowhere)),
        ["b", "d", "c"]
    );
}

#[test]
fn a_terminal_that_ended_or_is_not_there_is_taken_away() {
    let mut roster = listed(vec![
        status("a", Some(1)),
        status("b", Some(2)),
        status("c", Some(3)),
    ]);
    roster.apply(&Event::Ended {
        terminal: id("a"),
        exit: kablo_proto::v1::Exit::Code(0),
    });
    roster.apply(&Event::Failed {
        terminal: Some(id("b")),
        code: ErrorCode::UNKNOWN_SESSION,
        text: String::new(),
    });
    // Any other failure says nothing of whether the terminal is there.
    roster.apply(&Event::Failed {
        terminal: Some(id("c")),
        code: ErrorCode::UNAVAILABLE,
        text: String::new(),
    });
    assert_eq!(
        names(&roster.background("x", "h", &[], shown_nowhere)),
        ["c"]
    );
}

#[test]
fn the_program_in_front_is_renewed_and_what_was_said_of_the_old_one_is_forgotten() {
    let mut busy = status("t", Some(1));
    busy.program = Some(b"zsh".to_vec());
    busy.front_started = Some(10);
    busy.front_is_own = Some(true);
    let mut roster = listed(vec![busy]);
    let mut state = TerminalState::default();
    state.program = Some(b"claude".to_vec());
    state.cwd = Some(b"/srv/app".to_vec());
    roster.apply(&Event::State {
        terminal: id("t"),
        state,
    });
    let [found] = &roster.background("a", "h", &[], shown_nowhere)[..] else {
        panic!("one terminal");
    };
    assert_eq!(found.program.as_deref(), Some("claude"));
    assert_eq!(found.cwd.as_deref(), Some("/srv/app"));
    assert_eq!((found.front_started, found.front_is_own), (None, None));
    // A terminal the cache does not know is not made up from its state.
    roster.apply(&Event::State {
        terminal: id("unknown"),
        state: TerminalState::default(),
    });
    assert_eq!(roster.background("a", "h", &[], shown_nowhere).len(), 1);
}

#[test]
fn what_a_person_reads_has_no_control_character_in_it() {
    let mut odd = status("odd", Some(1));
    odd.program = Some(b"cla\x1b[31mude\x07".to_vec());
    odd.cwd = Some(b"/srv/\napp".to_vec());
    odd.label = Some("night\r\nbuild".to_owned());
    let found = listed(vec![odd]).background("a", "h", &[], shown_nowhere);
    assert_eq!(found[0].program.as_deref(), Some("cla[31mude"));
    assert_eq!(found[0].cwd.as_deref(), Some("/srv/app"));
    assert_eq!(found[0].label.as_deref(), Some("nightbuild"));
}

#[test]
fn events_that_say_nothing_of_the_terminals_change_nothing() {
    let mut roster = listed(vec![status("a", Some(1))]);
    for event in [
        Event::Linked,
        Event::Output {
            terminal: id("a"),
            data: b"x".to_vec(),
        },
        Event::Taken {
            terminal: id("a"),
            by: None,
        },
    ] {
        roster.apply(&event);
    }
    assert_eq!(
        names(&roster.background("x", "h", &[], shown_nowhere)),
        ["a"]
    );
}

fn waiting(names: &[&str]) -> Vec<Background> {
    let roster = listed(names.iter().map(|name| status(name, None)).collect());
    roster.background("u@rasp:22", "rasp", &[], shown_nowhere)
}

#[test]
fn a_new_terminal_is_told_of_the_others_only_when_they_are_not_the_ones_it_last_named() {
    // Nothing waits: nothing to say.
    assert_eq!(background_note("rasp", &waiting(&[]), None), None);

    // The first time: how many, and where to look.
    let (text, named) = background_note("rasp", &waiting(&["b-2", "b-1"]), None).expect("a note");
    assert_eq!(
        text,
        "bateri: 2 more terminals are running on rasp; click \u{21c4} rasp below to see them"
    );
    assert_eq!(named, [id("b-1"), id("b-2")], "named in a fixed order");

    // The same terminals again, in whatever order the list has them: said once.
    assert_eq!(
        background_note("rasp", &waiting(&["b-1", "b-2"]), Some(&named)),
        None
    );

    // One more, or another one in its place: news again.
    let (text, again) = background_note("rasp", &waiting(&["b-1", "b-2", "b-3"]), Some(&named))
        .expect("a note for three");
    assert!(text.contains("3 more terminals are running"), "{text}");
    assert_eq!(again.len(), 3);
    assert!(background_note("rasp", &waiting(&["b-1", "b-9"]), Some(&named)).is_some());

    // One is told in the singular.
    let (text, _) = background_note("rasp", &waiting(&["b-1"]), None).expect("a note");
    assert_eq!(
        text,
        "bateri: 1 more terminal is running on rasp; click \u{21c4} rasp below to see it"
    );
}

/// A status that says who is attached, as a relay that names its clients does.
fn attached_by(name: &str, who: &[Option<&str>]) -> Status {
    let mut status = status(name, Some(1));
    status.clients = u32::try_from(who.len()).expect("a few");
    status.clients_named = who
        .iter()
        .map(|name| name.and_then(ClientName::new))
        .collect();
    status
}

/// The two halves of the one list: what another Mac has open is not in the background, and what
/// nobody has open is not on another Mac. A client with no name (an agent's `kablo wait`) is not a
/// computer; one name is said once however many of its connections there are.
#[test]
fn a_terminal_a_named_client_has_open_is_on_another_mac_and_not_in_the_background() {
    let roster = listed(vec![
        attached_by("imac", &[Some("iMac")]),
        attached_by("both", &[Some("iMac"), Some("Studio"), Some("iMac")]),
        attached_by("watched", &[None]),
        attached_by("free", &[]),
    ]);
    let background = roster.background("a", "rasp", &[], shown_nowhere);
    let elsewhere = roster.elsewhere("a", "rasp", &[], shown_nowhere);
    assert_eq!(names(&background), ["free", "watched"]);
    assert_eq!(names(&elsewhere), ["both", "imac"]);
    assert_eq!(elsewhere[0].elsewhere(), ["iMac", "Studio"]);
    assert_eq!(elsewhere[1].elsewhere(), ["iMac"]);
    assert!(background[1].elsewhere().is_empty());
}

/// A relay from before the names counts its clients and lists none (or fewer): who has the
/// terminal is not known, so it stays in the background and nothing can be moved.
#[test]
fn a_relay_that_does_not_name_its_clients_cannot_say_a_terminal_is_on_another_mac() {
    let mut old = status("old", Some(1));
    old.clients = 1;
    let mut short = attached_by("short", &[Some("iMac")]);
    short.clients = 2;
    let roster = listed(vec![old, short]);
    assert_eq!(
        names(&roster.background("a", "rasp", &[], shown_nowhere)),
        ["old", "short"]
    );
    assert!(roster.elsewhere("a", "rasp", &[], shown_nowhere).is_empty());
}

/// What the server counted may have this Mac in it (it was attached when the server answered): from
/// the moment this Mac attaches or is let go until the server answers again, nothing is said to be
/// on another Mac on that count.
#[test]
fn a_count_taken_while_this_mac_was_attached_is_not_believed_until_the_server_answers() {
    let mut roster = listed(vec![attached_by("imac", &[Some("iMac")])]);
    roster.attached(&id("imac"));
    assert!(roster.elsewhere("a", "rasp", &[], shown_nowhere).is_empty());
    assert_eq!(
        names(&roster.background("a", "rasp", &[], shown_nowhere)),
        ["imac"]
    );
    roster.apply(&Event::Status(attached_by("imac", &[Some("iMac")])));
    assert_eq!(
        names(&roster.elsewhere("a", "rasp", &[], shown_nowhere)),
        ["imac"]
    );

    // Being let go does the same.
    roster.apply(&Event::Taken {
        terminal: id("imac"),
        by: Some("iMac".into()),
    });
    assert!(roster.elsewhere("a", "rasp", &[], shown_nowhere).is_empty());
}

/// What the stream says of a program: the records it keeps, and nothing more.
fn said(records: Option<Vec<StatusRecord>>) -> Said {
    let mut said = Said::default();
    said.records = records;
    said
}

fn working() -> StatusRecord {
    let mut record = StatusRecord::new("", "working");
    record.app = Some("claude-code".to_owned());
    record.since = Some(100);
    record
}

fn known_of(roster: &Roster, name: &str) -> Known {
    roster
        .known()
        .into_iter()
        .find(|known| known.terminal.as_str() == name)
        .expect("the terminal")
}

#[test]
fn what_a_list_says_of_the_stream_is_kept_whole_and_what_it_does_not_say_is_not_known() {
    let mut told = status("new", Some(1));
    told.activity = Some(said(Some(vec![working()])));
    told.size = Size {
        cols: 100,
        rows: 30,
        xpixel: 0,
        ypixel: 0,
    };
    told.secret = true;
    let mut none = status("none", Some(1));
    none.activity = Some(said(Some(Vec::new())));
    let mut unsure = status("unsure", Some(1));
    unsure.activity = Some(said(None));
    let old = status("old", Some(1));
    let roster = listed(vec![told, none, unsure, old]);

    let new = known_of(&roster, "new");
    assert_eq!(new.records(), Some(&[working()][..]));
    assert_eq!(new.size.map(|size| (size.cols, size.rows)), Some((100, 30)));
    assert!(new.secret);
    assert_eq!(
        known_of(&roster, "none").records(),
        Some(&[][..]),
        "the relay knows and there are none"
    );
    assert_eq!(
        known_of(&roster, "unsure").records(),
        None,
        "the relay does not know them"
    );
    let old = known_of(&roster, "old");
    assert_eq!(
        old.records(),
        None,
        "a relay from before the records says nothing"
    );
    assert_eq!(old.activity, None);
}

#[test]
fn a_state_of_a_relay_that_says_the_stream_renews_all_of_it_and_one_that_does_not_leaves_it() {
    let mut first = status("t", Some(7));
    first.label = Some("build".to_owned());
    first.started = Some(50);
    first.front_started = Some(60);
    first.front_is_own = Some(true);
    first.activity = Some(said(Some(Vec::new())));
    let mut roster = listed(vec![first]);

    // A state that says the stream: the program, the times and the records are the relay's word.
    let mut now = TerminalState::default();
    now.program = Some(b"claude".to_vec());
    now.cwd = Some(b"/srv/app".to_vec());
    now.size = Some(Size {
        cols: 90,
        rows: 20,
        xpixel: 0,
        ypixel: 0,
    });
    now.front_started = Some(70);
    now.front_is_own = Some(false);
    now.label = Some("night\nbuild".to_owned());
    let mut activity = said(Some(vec![working()]));
    activity.title = Some("tab\ttitle".to_owned());
    activity.notices = 2;
    activity.notice = Some(Notice::new(Some("t\u{7}"), "body\r\n"));
    now.activity = Some(activity);
    roster.apply(&Event::State {
        terminal: id("t"),
        state: now,
    });
    let known = known_of(&roster, "t");
    assert_eq!(known.program.as_deref(), Some("claude"));
    assert_eq!(known.records(), Some(&[working()][..]));
    assert_eq!(
        (known.front_started, known.front_is_own),
        (Some(70), Some(false))
    );
    assert_eq!(
        known.started,
        Some(50),
        "a state that does not say it leaves what a list said"
    );
    assert_eq!(known.size.map(|size| size.cols), Some(90));
    assert_eq!(known.label.as_deref(), Some("nightbuild"));
    assert_eq!(
        known.output_at,
        Some(7),
        "a state never says it: only a list does"
    );
    let said = known.activity.expect("what the stream says");
    assert_eq!(
        said.title.as_deref(),
        Some("tabtitle"),
        "no control character is left"
    );
    assert_eq!(said.notice, Some(Notice::new(Some("t"), "body")));
    assert_eq!(said.notices, 2);

    // A state with no word on the stream (an old relay, or the last of a program that ended) says
    // the program and nothing else: what it did not say is not made nothing.
    let mut last = TerminalState::default();
    last.program = Some(b"zsh".to_vec());
    roster.apply(&Event::State {
        terminal: id("t"),
        state: last,
    });
    let known = known_of(&roster, "t");
    assert_eq!(known.program.as_deref(), Some("zsh"));
    assert_eq!(known.records(), Some(&[working()][..]));
    assert_eq!(known.label.as_deref(), Some("nightbuild"));
    assert_eq!((known.front_started, known.front_is_own), (None, None));
}

#[test]
fn the_end_of_a_program_nobody_attached_leaves_the_terminal_listed_as_not_running() {
    let mut roster = listed(vec![status("a", Some(1)), status("b", Some(2))]);
    roster.apply(&Event::Stopped {
        terminal: id("a"),
        exit: Exit::Code(2),
    });
    let a = known_of(&roster, "a");
    assert!(!a.running);
    assert_eq!(a.exit, Some(Exit::Code(2)));
    assert!(known_of(&roster, "b").running);
    assert_eq!(
        roster.exited(shown_nowhere),
        [id("a")],
        "it waits for someone to hear of it, as a terminal the server lists as ended does"
    );
    assert_eq!(
        names(&roster.background("x", "h", &[], shown_nowhere)),
        ["b"]
    );
    // Not made up for a terminal the cache does not know.
    roster.apply(&Event::Stopped {
        terminal: id("unknown"),
        exit: Exit::Code(0),
    });
    assert_eq!(roster.known().len(), 2);
}

#[test]
fn only_a_running_terminal_nothing_watches_is_asked_to_be_watched() {
    let mut roster = listed(vec![
        status("a", None),
        status("b", None),
        status("c", None),
    ]);
    roster.apply(&Event::Stopped {
        terminal: id("c"),
        exit: Exit::Code(0),
    });
    let watching_b = |terminal: &SessionId| terminal.as_str() == "b";
    assert_eq!(roster.unwatched(watching_b), [id("a")]);
}

#[test]
fn a_known_terminal_is_written_as_the_status_it_was_taken_from() {
    let mut told = status("t", Some(7));
    told.state = State::RUNNING;
    told.program = Some(b"claude".to_vec());
    told.cwd = Some(b"/srv/app".to_vec());
    told.label = Some("build".to_owned());
    told.started = Some(50);
    told.front_started = Some(60);
    told.front_is_own = Some(false);
    told.secret = true;
    told.size = Size {
        cols: 100,
        rows: 30,
        xpixel: 0,
        ypixel: 0,
    };
    told.activity = Some(said(Some(vec![working()])));
    let mut ended = status("e", None);
    ended.state = State::ENDED;
    ended.exit = Some(Exit::Code(2));
    let mut broken = status("b", None);
    broken.state = State::BROKEN;
    let roster = listed(vec![told.clone(), ended, broken]);

    let back = known_of(&roster, "t").status();
    for (was, now) in [(told.program, back.program), (told.cwd, back.cwd)] {
        assert_eq!(was, now);
    }
    assert_eq!(back.state, State::RUNNING);
    assert_eq!(back.label, told.label);
    assert_eq!(
        (
            back.started,
            back.front_started,
            back.front_is_own,
            back.output_at
        ),
        (Some(50), Some(60), Some(false), Some(7))
    );
    assert!(back.secret);
    assert_eq!((back.size.cols, back.size.rows), (100, 30));
    assert_eq!(back.activity, told.activity);

    // Not running is told as the state it is: ended with its exit, or the relay that fails.
    let end = known_of(&roster, "e").status();
    assert_eq!((end.state, end.exit), (State::ENDED, Some(Exit::Code(2))));
    assert_eq!(known_of(&roster, "b").status().state, State::BROKEN);
}
