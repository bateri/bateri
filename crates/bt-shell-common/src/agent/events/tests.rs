use kablo_proto::SessionId;
use kablo_proto::v1::{Activity, Exit, Notice, Size, State as Life, Status, StatusRecord};

use super::*;
use crate::agent::listing::{Group, Marks, ViewKind, Window};
use crate::split::Axis;

// ─── A scene to change ───────────────────────────────────────────────────

fn terminal(name: &str) -> Pane {
    Pane::Terminal(name.to_owned())
}

fn remote(machine: &str, name: &str) -> Pane {
    Pane::Remote {
        machine: machine.to_owned(),
        name: Some(name.to_owned()),
    }
}

fn leaf(pane: Pane) -> Node {
    Node::Pane(pane)
}

fn split(first: Node, second: Node) -> Node {
    Node::Split {
        axis: Axis::Horizontal,
        ratio: 0.5,
        first: Box::new(first),
        second: Box::new(second),
    }
}

fn status(name: &str, program: &str) -> Status {
    let mut status = Status::new(SessionId::new(name).expect("an id"));
    status.state = Life::RUNNING;
    status.program = Some(program.as_bytes().to_vec());
    status.size = Size {
        cols: 100,
        rows: 30,
        xpixel: 0,
        ypixel: 0,
    };
    status.started = Some(100);
    status
}

fn said(records: Option<Vec<StatusRecord>>) -> Activity {
    let mut said = Activity::default();
    said.records = records;
    said
}

fn working(since: u64) -> StatusRecord {
    let mut record = StatusRecord::new("", "working");
    record.app = Some("claude-code".to_owned());
    record.since = Some(since);
    record.updated_at = Some(since);
    record
}

fn row(status: Status) -> Row {
    Row {
        status,
        machine: None,
        opened_by: None,
        waiting: false,
        marks: Marks::default(),
    }
}

fn tab(id: u64, group: Option<u64>, tree: Node) -> Tab {
    Tab {
        id,
        group,
        keys: None,
        label: None,
        title: None,
        selected: false,
        zoomed: None,
        tree,
        cards: Vec::new(),
    }
}

/// A window with a group and two tabs, the first selected, `p1` and `p2` in it and a terminal of
/// another machine beside them, and the rows of `p1` (an agent that works), `p2` (a shell), a
/// terminal with no pane and `p1` of `rasp`.
fn base() -> Scene {
    let first = Tab {
        selected: true,
        label: Some("api".to_owned()),
        ..tab(
            1,
            Some(1),
            split(leaf(terminal("p1")), leaf(remote("rasp", "p1"))),
        )
    };
    let second = tab(2, None, leaf(terminal("p2")));
    let mut agent = status("p1", "claude");
    agent.activity = Some(said(Some(vec![working(100)])));
    agent.cwd = Some(b"/srv/api".to_vec());
    let mut shell = status("p2", "zsh");
    activity_of(&mut shell);
    let mut on_rasp = status("p1", "claude");
    on_rasp.activity = Some(said(Some(Vec::new())));
    let mut on_rasp = row(on_rasp);
    on_rasp.machine = Some("rasp".to_owned());
    Scene {
        caller: Some("p1".to_owned()),
        typing: Some("p1".to_owned()),
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: vec![Group {
                id: 1,
                label: "web".to_owned(),
            }],
            tabs: vec![first, second],
        }]),
        terminals: vec![row(agent), row(shell), row(status("b-9", "make")), on_rasp],
    }
}

fn activity_of(status: &mut Status) {
    status.activity = Some(said(Some(Vec::new())));
}

fn kinds(old: &Scene, new: &Scene) -> Vec<&'static str> {
    diff(old, new).iter().map(Event::kind).collect()
}

/// `base()` changed by `change`, and what that is told as.
fn told(change: impl FnOnce(&mut Scene)) -> Vec<&'static str> {
    let old = base();
    let mut new = base();
    change(&mut new);
    kinds(&old, &new)
}

fn row_of<'a>(scene: &'a mut Scene, name: &str, machine: Option<&str>) -> &'a mut Row {
    scene
        .terminals
        .iter_mut()
        .find(|row| row.status.id.as_str() == name && row.machine.as_deref() == machine)
        .expect("a row")
}

fn window(scene: &mut Scene) -> &mut Window {
    &mut scene.windows.as_mut().expect("windows")[0]
}

// ─── Each line of the table of what is told ──────────────────────────────

#[test]
fn nothing_changed_is_nothing_told() {
    assert!(diff(&base(), &base()).is_empty());
}

#[test]
fn a_window_a_group_and_a_tab_are_told_as_they_open_change_and_close() {
    assert_eq!(
        told(|scene| window(scene).hotkey = true),
        ["window_changed"]
    );
    assert_eq!(
        told(|scene| window(scene).groups[0].label = "api".to_owned()),
        ["group_changed"]
    );
    assert_eq!(
        told(|scene| window(scene).tabs[1].label = Some("logs".to_owned())),
        ["tab_changed"]
    );
    assert_eq!(
        told(|scene| window(scene).tabs[1].group = Some(1)),
        ["tab_changed", "pane_placed"],
        "the pane of the tab is in a group now"
    );
    assert_eq!(
        told(|scene| window(scene).tabs[0].title = Some("npm".to_owned())),
        ["tab_changed"]
    );
    assert_eq!(
        told(|scene| window(scene).tabs[0].zoomed = Some(terminal("p1"))),
        ["tab_changed"],
        "what was on screen still is"
    );
    assert_eq!(
        told(|scene| window(scene).tabs[0].zoomed = Some(remote("rasp", "p1"))),
        ["tab_changed", "pane_placed"],
        "a zoom changes what is on screen as well"
    );
    // A tab that opens has a layout, and one that closes has none to tell.
    assert_eq!(
        told(|scene| window(scene).tabs.push(tab(3, None, leaf(terminal("p3"))))),
        ["tab_opened", "layout_changed"]
    );
    assert_eq!(
        told(|scene| {
            window(scene).tabs.pop();
        }),
        ["pane_closed", "tab_closed"]
    );
    // The last tab of a group takes the group with it, and a window that goes takes all.
    assert_eq!(
        told(|scene| {
            window(scene).tabs[0].group = None;
        }),
        ["tab_changed", "pane_placed", "pane_placed", "group_closed"],
        "the tab's panes are in no group now, and the group is gone with its last tab"
    );
    assert_eq!(
        told(|scene| {
            scene.windows = Some(Vec::new());
        }),
        [
            "pane_closed",
            "pane_closed",
            "pane_closed",
            "tab_closed",
            "tab_closed",
            "group_closed",
            "window_closed"
        ]
    );
    let mut opened = base();
    opened.windows.as_mut().expect("windows").push(Window {
        id: 2,
        visible: true,
        hotkey: false,
        groups: Vec::new(),
        tabs: vec![tab(9, None, leaf(terminal("b-9")))],
    });
    assert_eq!(
        kinds(&base(), &opened),
        [
            "window_opened",
            "tab_opened",
            "layout_changed",
            "pane_placed"
        ]
    );
}

#[test]
fn a_window_that_is_another_machines_is_not_told() {
    // What `ls` does not name, the stream does not: a tab of nothing this level sees.
    let mut hidden = base();
    hidden.windows.as_mut().expect("windows").push(Window {
        id: 4,
        visible: true,
        hotkey: false,
        groups: Vec::new(),
        tabs: vec![tab(7, None, leaf(Pane::Elsewhere))],
    });
    assert!(diff(&base(), &hidden).is_empty());
}

#[test]
fn the_tab_that_is_selected_and_the_layout_are_told_apart() {
    assert_eq!(
        told(|scene| {
            let tabs = &mut window(scene).tabs;
            tabs[0].selected = false;
            tabs[1].selected = true;
        }),
        ["tab_selected", "pane_placed", "pane_placed"],
        "the panes of the one that is shown now are on screen, the other's are not"
    );
    assert_eq!(
        told(|scene| {
            window(scene).tabs[0].tree = split(leaf(terminal("p1")), leaf(remote("rasp", "p1")));
            if let Node::Split { ratio, .. } = &mut window(scene).tabs[0].tree {
                *ratio = 0.3;
            }
        }),
        ["layout_changed"]
    );
    // A card over the tab is the layout's, and its pane is told as placed, floating.
    let events = diff(&base(), &{
        let mut scene = base();
        window(&mut scene).tabs[1]
            .cards
            .push(crate::agent::listing::Card {
                tree: leaf(terminal("b-9")),
                minimized: false,
            });
        scene
    });
    let kinds: Vec<_> = events.iter().map(Event::kind).collect();
    assert_eq!(kinds, ["layout_changed", "pane_placed"]);
    let line = events[1].json(7);
    assert!(
        line.contains("\"floating\":true") && line.contains("\"on_screen\":false"),
        "a card of a tab that is not shown: {line}"
    );
    // It stands in the tab as `ls` says of it: placed in a tab, which tab named.
    assert!(
        line.contains("\"placed\":\"tab\"") && !line.contains("\"tab\":null"),
        "a pane in a card is in its tab: {line}"
    );
}

#[test]
fn a_pane_is_placed_where_it_is_and_closed_when_the_terminal_has_none() {
    assert_eq!(
        told(|scene| {
            window(scene).tabs[1].tree = leaf(Pane::Elsewhere);
        }),
        ["pane_closed", "tab_closed"],
        "a tab of nothing this level sees is not told, and what was in it has no pane"
    );
    assert_eq!(
        told(|scene| row_of(scene, "p2", None).opened_by = Some("p1".to_owned())),
        ["pane_placed"]
    );
    assert_eq!(
        told(|scene| window(scene).visible = false),
        ["window_changed", "pane_placed"],
        "what was on screen is not now (the terminal of another machine is not told so)"
    );
}

#[test]
fn what_a_terminals_row_says_is_told_by_the_key_that_changed() {
    type Change = fn(&mut Row);
    let cases: [(&str, Change); 11] = [
        ("program_changed", |row| {
            row.status.program = Some(b"npm".to_vec());
        }),
        ("program_changed", |row| {
            row.status.front_started = Some(300)
        }),
        ("directory_changed", |row| {
            row.status.cwd = Some(b"/srv/web".to_vec());
        }),
        ("resume_changed", |row| {
            row.status.resume = Some(b"claude".to_vec());
        }),
        ("size_changed", |row| row.status.size.cols = 120),
        ("label_changed", |row| {
            row.status.label = Some("api".to_owned())
        }),
        ("secret_changed", |row| row.status.secret = true),
        ("title_changed", |row| {
            let mut said = row.status.activity.clone().unwrap_or_default();
            said.title = Some("npm".to_owned());
            row.status.activity = Some(said);
        }),
        ("reply_changed", |row| {
            row.marks.reply = Some("Added a limiter.".to_owned());
        }),
        ("view_changed", |row| {
            row.marks.view = Some(ViewKind::Native)
        }),
        ("terminal_ended", |row| {
            row.status.state = Life::ENDED;
            row.status.exit = Some(Exit::Code(3));
        }),
    ];
    for (kind, change) in cases {
        assert_eq!(
            told(|scene| change(row_of(scene, "p1", None))),
            [kind],
            "{kind}"
        );
    }
    assert_eq!(
        told(|scene| row_of(scene, "p1", None).status.state = Life::BROKEN),
        ["terminal_changed"]
    );
    // Said once for the row it is of, not for the other machine's of the same name.
    let events = diff(&base(), &{
        let mut scene = base();
        row_of(&mut scene, "p1", Some("rasp")).status.cwd = Some(b"/tmp".to_vec());
        scene
    });
    assert_eq!(events.len(), 1);
    assert!(events[0].json(5).contains("\"pane\":\"p1@rasp\""));
    assert!(events[0].json(5).contains("\"machine\":\"rasp\""));
}

#[test]
fn a_terminal_that_comes_and_one_that_goes_are_told_whole() {
    let mut came = base();
    let mut fresh = status("p5", "node");
    fresh.activity = Some(said(Some(vec![working(120)])));
    came.terminals.push(row(fresh));
    let events = diff(&base(), &came);
    assert_eq!(
        events.iter().map(Event::kind).collect::<Vec<_>>(),
        ["terminal_started", "program_status_changed"]
    );
    let line = events[0].json(9);
    for key in [
        "\"type\":\"terminal_started\"",
        "\"at\":9",
        "\"pane\":\"p5\"",
        "\"program\":\"node\"",
        "\"cols\":100",
        "\"started\":100",
        "\"status\":[{\"id\":\"\",\"state\":\"working\"",
    ] {
        assert!(line.contains(key), "{key}: {line}");
    }

    // A terminal that comes says whether it knows what its program says: not known is `null`.
    let mut unknown = base();
    let mut quiet = status("p6", "zsh");
    quiet.activity = Some(said(None));
    unknown.terminals.push(row(quiet));
    let mut silent = status("p7", "zsh");
    silent.activity = Some(said(Some(Vec::new())));
    unknown.terminals.push(row(silent));
    let lines: Vec<String> = diff(&base(), &unknown)
        .iter()
        .map(|event| event.json(1))
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("\"pane\":\"p6\"") && lines[0].contains("\"status\":null"));
    assert!(lines[1].contains("\"pane\":\"p7\"") && lines[1].contains("\"status\":[]"));

    let mut went = base();
    went.terminals
        .retain(|row| row.status.id.as_str() != "p1" || row.machine.is_some());
    assert_eq!(
        kinds(&base(), &went),
        ["pane_closed", "terminal_ended"],
        "the pane first, then the terminal"
    );
    // A terminal with no number is told by its name.
    let mut named = base();
    named
        .terminals
        .retain(|row| row.status.id.as_str() != "b-9");
    let events = diff(&base(), &named);
    assert_eq!(events.len(), 1);
    let line = events[0].json(1);
    assert!(
        line.contains("\"pane\":null") && line.contains("\"name\":\"b-9\""),
        "{line}"
    );
    assert!(line.contains("\"gone\":true"), "{line}");
}

#[test]
fn what_the_program_reports_is_told_by_record_and_not_known_is_not_none() {
    // Each record is told when it is new or says another thing, and when it goes.
    let more = |scene: &mut Scene| {
        let mut asking = StatusRecord::new("sub", "blocked");
        asking.msg = Some("Allow?".to_owned());
        let said = row_of(scene, "p1", None)
            .status
            .activity
            .as_mut()
            .expect("said");
        said.records.as_mut().expect("records").push(asking);
    };
    assert_eq!(told(more), ["program_status_changed"]);
    assert_eq!(
        told(|scene| {
            let said = row_of(scene, "p1", None)
                .status
                .activity
                .as_mut()
                .expect("said");
            said.records.as_mut().expect("records")[0].state = "done".to_owned();
        }),
        ["program_status_changed"]
    );
    assert_eq!(
        told(|scene| {
            let said = row_of(scene, "p1", None)
                .status
                .activity
                .as_mut()
                .expect("said");
            said.records.as_mut().expect("records").clear();
        }),
        ["program_status_removed"]
    );
    let events = diff(&base(), &{
        let mut scene = base();
        let said = row_of(&mut scene, "p1", None)
            .status
            .activity
            .as_mut()
            .expect("said");
        said.records.as_mut().expect("records").clear();
        scene
    });
    let line = events[0].json(3);
    assert!(
        line.contains("\"id\":\"\""),
        "the root's id is empty: {line}"
    );

    // The server cannot say: the records a later reading has are the program's news, and the
    // reading that cannot say is no news (the next report corrects it).
    let unknown = |scene: &mut Scene| {
        row_of(scene, "p1", None).status.activity = Some(said(None));
    };
    assert!(told(unknown).is_empty());
    // And what the first report of one that was unknown says is told, record by record.
    let old = {
        let mut scene = base();
        unknown(&mut scene);
        scene
    };
    assert_eq!(kinds(&old, &base()), ["program_status_changed"]);
    // A server that says there is nothing, which it did not say before, says it.
    let mut none = base();
    row_of(&mut none, "p1", None).status.activity = Some(said(Some(Vec::new())));
    assert_eq!(kinds(&old, &none), ["program_status_cleared"]);
    assert_eq!(kinds(&none, &none), Vec::<&str>::new());
}

#[test]
fn what_a_terminal_stops_saying_is_kept_for_the_reader_until_the_server_says_it_again() {
    let (mut stream, _) = Stream::open(Format::Json, &base(), 1);
    let mut unknown = base();
    row_of(&mut unknown, "p1", None).status.activity = Some(said(None));
    assert!(stream.moved_events(&unknown).is_empty());
    // The records it says next are compared with what the reader has, not with nothing: the one
    // that was working is gone, and the reader is told so.
    let mut none = base();
    row_of(&mut none, "p1", None).status.activity = Some(said(Some(Vec::new())));
    let kinds: Vec<_> = stream.moved_events(&none).iter().map(Event::kind).collect();
    assert_eq!(kinds, ["program_status_removed"]);
    // And a terminal that was never known to say anything is told that it says nothing.
    let (mut stream, _) = Stream::open(Format::Json, &unknown, 1);
    let kinds: Vec<_> = stream.moved_events(&none).iter().map(Event::kind).collect();
    assert_eq!(kinds, ["program_status_cleared"]);
}

#[test]
fn the_counters_start_where_they_are_and_only_an_increase_after_that_is_told() {
    let bump = |change: fn(&mut Activity)| {
        told(|scene| {
            let said = row_of(scene, "p1", None)
                .status
                .activity
                .as_mut()
                .expect("said");
            change(said);
        })
    };
    assert_eq!(bump(|said| said.bells = 2), ["bell"]);
    assert_eq!(
        bump(|said| {
            said.notices = 1;
            said.notice = Some(Notice::new(Some("Build"), "done"));
        }),
        ["notification"]
    );
    assert_eq!(
        bump(|said| said.command_running = true),
        ["command_started"]
    );
    assert_eq!(
        bump(|said| {
            said.ended = 3;
            said.exit = Some(2);
        }),
        ["command_ended"]
    );
    let events = diff(&base(), &{
        let mut scene = base();
        let said = row_of(&mut scene, "p1", None)
            .status
            .activity
            .as_mut()
            .expect("said");
        said.ended = 3;
        said.exit = Some(2);
        scene
    });
    let line = events[0].json(1);
    assert!(
        line.contains("\"count\":3") && line.contains("\"exit_code\":2"),
        "{line}"
    );

    // One command ended and the next began between two readings: what ended is told first, and
    // the terminal is running at the end of it, whether it was running before or not.
    for before in [false, true] {
        let mut old = base();
        row_of(&mut old, "p1", None)
            .status
            .activity
            .as_mut()
            .expect("said")
            .command_running = before;
        let mut new = base();
        let said = row_of(&mut new, "p1", None)
            .status
            .activity
            .as_mut()
            .expect("said");
        said.command_running = true;
        said.ended = 1;
        said.exit = Some(0);
        assert_eq!(
            kinds(&old, &new),
            ["command_ended", "command_started"],
            "running before: {before}"
        );
    }

    // A first reading of a counter is its start, a counter that went back is a relay that was
    // taken over: neither is news.
    let mut silent = base();
    row_of(&mut silent, "p2", None).status.activity = None;
    let mut counted = base();
    let said = row_of(&mut counted, "p2", None)
        .status
        .activity
        .as_mut()
        .expect("said");
    said.bells = 7;
    said.ended = 4;
    assert_eq!(
        kinds(&silent, &counted),
        ["program_status_cleared"],
        "the counters are where they start from, and the program's records are known now"
    );
    let mut back = base();
    row_of(&mut back, "p1", None)
        .status
        .activity
        .as_mut()
        .expect("said")
        .bells = 9;
    assert!(
        kinds(&back, &base()).is_empty(),
        "fewer bells than before are no bell"
    );
}

#[test]
fn what_changes_at_every_read_is_no_event() {
    let mut louder = base();
    for row in &mut louder.terminals {
        row.status.output_at = Some(row.status.output_at.unwrap_or(0) + 5);
        row.marks.focus_rank = Some(3);
    }
    louder.caller = Some("p2".to_owned());
    window(&mut louder).tabs[0].keys = Some("⌘1".to_owned());
    assert!(diff(&base(), &louder).is_empty());
    // The keyboard is told, by the pane that has it.
    assert_eq!(
        told(|scene| scene.typing = Some("p2".to_owned())),
        ["focus_changed"]
    );
    assert_eq!(told(|scene| scene.typing = None), ["focus_changed"]);
}

// ─── The levels ──────────────────────────────────────────────────────────

/// The same world told at a level: `own` names no pane of another machine, `screen` names it
/// and has no row, `full` has its row.
fn at_level(level: &str, others_cwd: &str) -> Scene {
    let mut scene = base();
    let rasp_pane = window(&mut scene).tabs[0].tree.clone();
    if level == "own" {
        window(&mut scene).tabs[0].tree = split(leaf(terminal("p1")), leaf(Pane::Elsewhere));
        scene.terminals.retain(|row| row.machine.is_none());
    } else if level == "screen" {
        window(&mut scene).tabs[0].tree = rasp_pane;
        scene.terminals.retain(|row| row.machine.is_none());
    }
    if level == "full" {
        row_of(&mut scene, "p1", Some("rasp")).status.cwd = Some(others_cwd.as_bytes().to_vec());
    }
    scene
}

#[test]
fn what_another_machine_does_is_told_to_the_level_that_has_its_rows_and_to_no_other() {
    for level in ["own", "screen"] {
        assert!(
            diff(&at_level(level, "/a"), &at_level(level, "/b")).is_empty(),
            "{level}: the same scene is the same"
        );
    }
    assert_eq!(
        kinds(&at_level("full", "/a"), &at_level("full", "/b")),
        ["directory_changed"]
    );
    // A pane of another machine opening in a tab is the layout's at `screen` and nothing at `own`.
    assert_eq!(
        kinds(&at_level("screen", "/a"), &{
            let mut scene = at_level("screen", "/a");
            window(&mut scene).tabs[1].tree =
                split(leaf(terminal("p2")), leaf(remote("prod", "p9")));
            scene
        }),
        ["layout_changed"]
    );
}

// ─── The lines ───────────────────────────────────────────────────────────

/// One JSON object on one line, whatever the words in it were: quotes and brackets balance
/// outside strings, and no byte of control is in the line but the newline that ends it.
fn is_one_json_object(line: &str) -> bool {
    let Some(body) = line.strip_suffix('\n') else {
        return false;
    };
    if body.contains('\n') || body.chars().any(|c| c.is_control()) || !body.starts_with('{') {
        return false;
    }
    let (mut depth, mut inside, mut escaped) = (0i32, false, false);
    for c in body.chars() {
        if inside {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => inside = false,
                _ => {}
            }
        } else {
            match c {
                '"' => inside = true,
                '{' | '[' => depth += 1,
                '}' | ']' => depth -= 1,
                _ => {}
            }
        }
    }
    depth == 0 && !inside && body.ends_with('}')
}

#[test]
fn a_line_is_one_json_object_and_one_text_line_whatever_the_server_said() {
    let mut hostile = base();
    let said = row_of(&mut hostile, "p1", None)
        .status
        .activity
        .as_mut()
        .expect("said");
    let mut record = StatusRecord::new("sub", "blocked\u{1b}]0;x\u{7}");
    record.msg = Some("Allow\n`rm -rf`?\u{1b}[2J".to_owned());
    said.records.as_mut().expect("records").push(record);
    said.title = Some("a\u{1b}b\nc".to_owned());
    row_of(&mut hostile, "p2", None).status.cwd = Some(b"/tmp/\x1b[2Jx\ny".to_vec());
    row_of(&mut hostile, "p2", None).marks.reply = Some("line one\nline two".to_owned());
    let events = diff(&base(), &hostile);
    assert!(events.len() >= 3);
    for event in &events {
        let json = event.json(42);
        assert!(is_one_json_object(&json), "{json:?}");
        assert!(
            json.starts_with(&format!("{{\"type\":\"{}\",\"at\":42", event.kind())),
            "{json}"
        );
        let text = event.text();
        assert_eq!(text.matches('\n').count(), 1, "{text:?}");
        assert!(
            text.ends_with('\n') && !text[..text.len() - 1].chars().any(char::is_control),
            "{text:?}"
        );
        assert!(text.starts_with(event.kind()), "{text}");
    }
}

#[test]
fn the_first_line_is_the_scene_as_ls_tells_it_in_one_line() {
    let line = scene_line(&base(), 11);
    assert!(is_one_json_object(&line), "{line:?}");
    assert!(
        line.starts_with("{\"type\":\"scene\",\"at\":11,\"caller\":\"p1\""),
        "{line}"
    );
    assert!(line.contains("\"terminals\":["), "{line}");
    assert_eq!(line.matches("\"program\":").count(), 4, "{line}");
    // As a person reads it, the first block is what `ls` writes.
    let (_, text) = Stream::open(Format::Text, &base(), 11);
    assert_eq!(text, base().text(11));
    assert!(text.ends_with('\n') && text.contains("p1"), "{text}");
}

// ─── The scene and the events make the next scene ────────────────────────

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[usize::try_from(self.below(items.len() as u64)).expect("small")]
    }
}

fn random_record(rng: &mut Rng, id: &str) -> StatusRecord {
    let mut record = StatusRecord::new(id, rng.pick(&["working", "blocked", "done", "idle"]));
    if rng.chance(50) {
        record.msg = Some(rng.pick(&["Allow?", "ok", "line\nbreak"]).to_string());
    }
    if rng.chance(50) {
        record.app = Some("claude-code".to_owned());
    }
    record.progress = rng
        .chance(30)
        .then(|| u8::try_from(rng.below(100)).expect("small"));
    record.since = Some(rng.below(6));
    record.updated_at = Some(rng.below(6));
    record
}

fn random_row(rng: &mut Rng, name: &str, machine: Option<&str>) -> Row {
    let mut status = status(name, "zsh");
    status.state = *rng.pick(&[Life::RUNNING, Life::RUNNING, Life::ENDED, Life::BROKEN]);
    status.exit = (status.state == Life::ENDED)
        .then(|| Exit::Code(i32::try_from(rng.below(3)).expect("small")));
    status.program = rng
        .chance(80)
        .then(|| rng.pick(&["zsh", "claude", "node"]).as_bytes().to_vec());
    status.cwd = rng
        .chance(60)
        .then(|| rng.pick(&["/a", "/b c", "/d\te"]).as_bytes().to_vec());
    status.label = rng
        .chance(30)
        .then(|| rng.pick(&["build", "api"]).to_string());
    status.secret = rng.chance(10);
    status.size.cols = *rng.pick(&[80, 100]);
    status.front_started = rng.chance(50).then(|| rng.below(5));
    status.front_is_own = rng.chance(50).then(|| rng.chance(50));
    status.output_at = Some(rng.below(1000));
    status.activity = rng.chance(85).then(|| {
        let records = match rng.below(3) {
            0 => None,
            1 => Some(Vec::new()),
            _ => {
                let mut records = Vec::new();
                for id in ["", "a", "b"] {
                    if rng.chance(50) {
                        records.push(random_record(rng, id));
                    }
                }
                Some(records)
            }
        };
        let mut said = said(records);
        said.title = rng
            .chance(30)
            .then(|| rng.pick(&["npm", "vim"]).to_string());
        said.command_running = rng.chance(30);
        said.bells = rng.below(3);
        said.notices = rng.below(3);
        said.notice = rng.chance(50).then(|| Notice::new(Some("t"), "body"));
        said.ended = rng.below(3);
        said.exit = rng
            .chance(50)
            .then(|| i32::try_from(rng.below(3)).expect("small"));
        said
    });
    Row {
        status,
        machine: machine.map(str::to_owned),
        opened_by: rng.chance(20).then(|| "p9".to_owned()),
        waiting: rng.chance(10),
        marks: Marks {
            view: rng
                .chance(20)
                .then(|| *rng.pick(&[ViewKind::Native, ViewKind::Web])),
            reply: rng.chance(20).then(|| "said".to_owned()),
            focus_rank: None,
        },
    }
}

fn random_scene(rng: &mut Rng) -> Scene {
    let mut identities = vec![
        terminal("p1"),
        terminal("p2"),
        terminal("p3"),
        terminal("b-1"),
        remote("rasp", "p1"),
        remote("rasp", "p2"),
        remote("local", "p3"),
    ];
    for i in (1..identities.len()).rev() {
        let j = usize::try_from(rng.below(i as u64 + 1)).expect("small");
        identities.swap(i, j);
    }
    let mut next_tab = 1;
    let mut windows = Vec::new();
    for id in 1..=3 {
        if !rng.chance(70) {
            continue;
        }
        let mut groups: Vec<Group> = Vec::new();
        for id in 1..=2 {
            if rng.chance(50) {
                groups.push(Group {
                    id,
                    label: rng.pick(&["api", "web"]).to_string(),
                });
            }
        }
        let mut tabs: Vec<Tab> = Vec::new();
        for _ in 0..rng.below(3) {
            let mut pane = |rng: &mut Rng| {
                if rng.chance(85) {
                    identities.pop().unwrap_or(Pane::Elsewhere)
                } else {
                    Pane::Elsewhere
                }
            };
            let mut tree = leaf(pane(rng));
            for _ in 0..rng.below(3) {
                tree = split(tree, leaf(pane(rng)));
            }
            let cards = (0..rng.below(2))
                .map(|_| crate::agent::listing::Card {
                    tree: leaf(pane(rng)),
                    minimized: rng.chance(30),
                })
                .collect();
            let group = (!groups.is_empty() && rng.chance(60)).then(|| rng.pick(&groups).id);
            tabs.push(Tab {
                label: rng
                    .chance(30)
                    .then(|| rng.pick(&["logs", "ci"]).to_string()),
                title: rng.chance(30).then(|| "npm".to_owned()),
                cards,
                ..tab(next_tab, group, tree)
            });
            next_tab += 1;
        }
        // A window with tabs has one of them selected.
        if !tabs.is_empty() {
            let selected = usize::try_from(rng.below(tabs.len() as u64)).expect("small");
            tabs[selected].selected = true;
        }
        windows.push(Window {
            id,
            visible: rng.chance(70),
            hotkey: rng.chance(10),
            groups,
            tabs,
        });
    }
    let mut terminals = Vec::new();
    for (name, machine) in [
        ("p1", None),
        ("p2", None),
        ("p3", None),
        ("b-1", None),
        ("p1", Some("rasp")),
        ("p2", Some("rasp")),
        ("p3", Some("local")),
    ] {
        if rng.chance(70) {
            terminals.push(random_row(rng, name, machine));
        }
    }
    Scene {
        caller: None,
        typing: rng
            .chance(50)
            .then(|| rng.pick(&["p1", "p2", "b-1"]).to_string()),
        windows: rng.chance(95).then_some(windows),
        terminals,
    }
}

/// A scene that is `old` in some of its parts and a new one in the others.
fn evolved(rng: &mut Rng, old: &Scene) -> Scene {
    let fresh = random_scene(rng);
    let mut scene = old.clone();
    if rng.chance(40) {
        scene.windows.clone_from(&fresh.windows);
    } else if let (Some(own), Some(other)) = (scene.windows.as_mut(), fresh.windows.as_ref()) {
        for window in own.iter_mut() {
            if let Some(again) = other.iter().find(|again| again.id == window.id)
                && rng.chance(40)
            {
                *window = again.clone();
            }
        }
    }
    scene.typing = if rng.chance(30) {
        fresh.typing.clone()
    } else {
        scene.typing
    };
    for row in &mut scene.terminals {
        if rng.chance(50)
            && let Some(again) = fresh
                .terminals
                .iter()
                .find(|again| again.status.id == row.status.id && again.machine == row.machine)
        {
            *row = again.clone();
        }
    }
    for row in &fresh.terminals {
        let there = scene
            .terminals
            .iter()
            .any(|have| have.status.id == row.status.id && have.machine == row.machine);
        if !there && rng.chance(30) {
            scene.terminals.push(row.clone());
        }
    }
    scene.terminals.retain(|_| rng.chance(90));
    scene
}

fn key_of(event: &Event) -> Key {
    let (key, _) = event.parts();
    let get = |name: &str| {
        key.iter()
            .find(|(found, _)| *found == name)
            .map(|(_, value)| value.clone())
            .expect("a key")
    };
    let machine = get("machine");
    let machine = machine
        .strip_prefix('"')
        .map(|rest| rest.trim_end_matches('"').to_owned());
    let name = get("name");
    let pane = get("pane");
    let name = match name.strip_prefix('"') {
        Some(name) => name.trim_end_matches('"').to_owned(),
        None => {
            let pane = pane.trim_matches('"');
            pane.split('@').next().expect("a pane").to_owned()
        }
    };
    (machine, name)
}

fn number_of(text: &str) -> u64 {
    text.trim_matches('"')[1..].parse().expect("a number")
}

/// A reader that has a scene and takes the events: what a consumer of the stream does.
fn apply(state: &mut State, event: &Event) {
    let (keys, fields) = event.parts();
    let key = |name: &str| {
        keys.iter()
            .find(|(found, _)| *found == name)
            .map(|(_, value)| value.clone())
    };
    let field = |name: &str| {
        fields
            .iter()
            .find(|(found, _)| *found == name)
            .map(|(_, value)| value.clone())
    };
    let put = |into: &mut Fields| {
        for (name, value) in fields {
            into.insert(*name, value.clone());
        }
    };
    match event.kind() {
        "window_opened" | "window_changed" => {
            put(state
                .windows
                .entry(number_of(&key("window").expect("a window")))
                .or_default());
        }
        "window_closed" => {
            let id = number_of(&key("window").expect("a window"));
            state.windows.remove(&id);
            state.selected.remove(&id);
        }
        "group_opened" | "group_changed" => {
            put(state
                .groups
                .entry((
                    number_of(&key("window").expect("a window")),
                    number_of(&key("group").expect("a group")),
                ))
                .or_default());
        }
        "group_closed" => {
            state.groups.remove(&(
                number_of(&key("window").expect("a window")),
                number_of(&key("group").expect("a group")),
            ));
        }
        "tab_opened" | "tab_changed" => {
            put(state
                .tabs
                .entry(number_of(&key("tab").expect("a tab")))
                .or_default());
        }
        "tab_closed" => {
            let id = number_of(&key("tab").expect("a tab"));
            state.tabs.remove(&id);
            state.layouts.remove(&id);
            state.selected.retain(|_, tab| *tab != Some(id));
        }
        "layout_changed" => {
            put(state
                .layouts
                .entry(number_of(&key("tab").expect("a tab")))
                .or_default());
        }
        "tab_selected" => {
            state.selected.insert(
                number_of(&field("window").expect("a window")),
                key("tab")
                    .filter(|tab| tab != "null")
                    .map(|tab| number_of(&tab)),
            );
        }
        "focus_changed" => {
            let (pane, name) = (key("pane").expect("pane"), key("name").expect("name"));
            state.focus = if pane != "null" {
                Some(pane.trim_matches('"').to_owned())
            } else if name != "null" {
                Some(name.trim_matches('"').to_owned())
            } else {
                None
            };
        }
        "terminal_started" => {
            let at = key_of(event);
            let mut row = Fields::new();
            for (name, value) in fields {
                if *name != "status" {
                    row.insert(*name, value.clone());
                }
            }
            state.terminals.insert(at.clone(), row);
            // What it says of its program: not known, or known (each record follows).
            let known = field("status").expect("status") != "null";
            state.records.insert(at, known.then(BTreeMap::new));
        }
        "program_status_cleared" => {
            state.records.insert(key_of(event), Some(BTreeMap::new()));
        }
        "terminal_ended" | "terminal_changed" if field("gone").is_some() => {
            let at = key_of(event);
            state.terminals.remove(&at);
            state.records.remove(&at);
            state.placements.remove(&at);
        }
        "terminal_ended" | "terminal_changed" | "program_changed" | "size_changed"
        | "directory_changed" | "resume_changed" | "label_changed" | "secret_changed"
        | "title_changed" | "reply_changed" | "view_changed" => {
            put(state.terminals.entry(key_of(event)).or_default());
        }
        "program_status_changed" => {
            let id = field("id").expect("a record id");
            let id = serde_text(&id);
            let mut record = Fields::new();
            for (name, value) in fields {
                if *name != "id" {
                    record.insert(*name, value.clone());
                }
            }
            state
                .records
                .entry(key_of(event))
                .or_insert(None)
                .get_or_insert_with(BTreeMap::new)
                .insert(id, record);
        }
        "program_status_removed" => {
            let id = serde_text(&field("id").expect("a record id"));
            if let Some(Some(records)) = state.records.get_mut(&key_of(event)) {
                records.remove(&id);
            }
        }
        "pane_placed" | "pane_closed" => {
            put(state.placements.entry(key_of(event)).or_default());
        }
        "bell" | "notification" | "command_started" | "command_ended" => {}
        other => panic!("no reader for {other}"),
    }
}

/// A JSON string's text, for the ids the tests use (no escapes).
fn serde_text(json: &str) -> String {
    json.trim_matches('"').to_owned()
}

/// The parts the stream says of `scene`, as a reader that was told the scenes before it has them:
/// the records of a terminal the server cannot say are what the reader has of it.
fn expected_parts(scene: &Scene, reader: &State) -> State {
    let mut state = State::of(scene);
    for (key, records) in &mut state.records {
        if records.is_none()
            && let Some(Some(had)) = reader.records.get(key)
        {
            *records = Some(had.clone());
        }
    }
    // A terminal nobody told the pane of is where the list has it.
    for key in state.terminals.keys() {
        state.placements.entry(key.clone()).or_insert_with(nowhere);
    }
    state
}

fn assert_reader_has_the_scene(reader: &State, scene: &Scene, before: &State, told: &[Event]) {
    let mut reader = reader.clone();
    for key in reader.terminals.keys().cloned().collect::<Vec<_>>() {
        reader.placements.entry(key).or_insert_with(nowhere);
    }
    let wanted = expected_parts(scene, before);
    let told: Vec<_> = told.iter().map(|event| event.json(0)).collect();
    macro_rules! same {
        ($part:ident) => {
            assert_eq!(
                reader.$part,
                wanted.$part,
                "{}: {told:#?}",
                stringify!($part)
            );
        };
    }
    same!(windows);
    same!(groups);
    same!(tabs);
    same!(layouts);
    same!(selected);
    same!(terminals);
    same!(records);
    same!(placements);
    same!(focus);
}

/// What each counter that was read twice says, derived again from the two readings.
fn assert_counters_are_told(old: &State, new: &State, events: &[Event]) {
    for (key, now) in &new.counters {
        let Some(before) = old.counters.get(key) else {
            continue;
        };
        let (subject, _) = terminal_key(key);
        let count = |kind: &str| {
            events
                .iter()
                .filter(|event| event.kind() == kind && event.subject == subject)
                .count()
        };
        assert_eq!(
            count("bell"),
            usize::from(now.bells > before.bells),
            "{key:?}"
        );
        assert_eq!(
            count("notification"),
            usize::from(now.notices > before.notices),
            "{key:?}"
        );
        assert_eq!(
            count("command_ended"),
            usize::from(now.ended > before.ended),
            "{key:?}"
        );
        assert_eq!(
            count("command_started"),
            usize::from(now.running && (!before.running || now.ended > before.ended)),
            "{key:?}"
        );
    }
}

/// A stream is followed for several scenes by one reader that has only what it was told: it is
/// the scene each time, whatever happened in between.
fn follow(rng: &mut Rng, scenes: usize) {
    let first = random_scene(rng);
    let (mut stream, _) = Stream::open(Format::Json, &first, 0);
    let mut reader = State::of(&first);
    let mut seen = first;
    for _ in 0..scenes {
        // Two that are of one world, and two that have nothing to do with each other.
        let next = if rng.chance(30) {
            random_scene(rng)
        } else {
            evolved(rng, &seen)
        };
        let events = stream.moved_events(&next);
        let before = reader.clone();
        for event in &events {
            apply(&mut reader, event);
        }
        assert_reader_has_the_scene(&reader, &next, &before, &events);
        assert_counters_are_told(&State::of(&seen), &State::of(&next), &events);
        seen = next;
    }
}

#[test]
fn a_reader_that_has_the_first_scene_and_takes_the_events_has_each_scene_after_it() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..400 {
        follow(&mut rng, 5);
    }
}

/// A world as a level sees it: `own` sees no pane of another machine and none of its terminals,
/// `screen` sees the address of the panes and none of the terminals, `full` all.
fn seen_at(level: &str, world: &Scene) -> Scene {
    fn hide(node: &Node) -> Node {
        match node {
            Node::Pane(Pane::Remote { .. }) => Node::Pane(Pane::Elsewhere),
            Node::Pane(pane) => Node::Pane(pane.clone()),
            Node::Split {
                axis,
                ratio,
                first,
                second,
            } => Node::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(hide(first)),
                second: Box::new(hide(second)),
            },
        }
    }
    let mut scene = world.clone();
    if level != "full" {
        scene.terminals.retain(|row| row.machine.is_none());
    }
    if level == "own" {
        let hidden = |pane: &mut Option<Pane>| {
            if matches!(pane, Some(Pane::Remote { .. })) {
                *pane = Some(Pane::Elsewhere);
            }
        };
        for window in scene.windows.iter_mut().flatten() {
            for tab in &mut window.tabs {
                tab.tree = hide(&tab.tree);
                hidden(&mut tab.zoomed);
                for card in &mut tab.cards {
                    card.tree = hide(&card.tree);
                }
            }
        }
    }
    scene
}

#[test]
fn what_an_own_or_screen_reader_is_told_has_nothing_of_the_terminals_of_other_machines() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..400 {
        let (old, new) = (random_scene(&mut rng), random_scene(&mut rng));
        for level in ["own", "screen"] {
            let events = diff(&seen_at(level, &old), &seen_at(level, &new));
            for event in &events {
                let (key, _) = event.parts();
                let on_machine = key
                    .iter()
                    .any(|(name, value)| *name == "machine" && value != "null");
                assert!(!on_machine, "{level}: {}", event.json(0));
                if level == "own" {
                    let line = event.json(0);
                    assert!(
                        !line.contains("\"machine\":\"") && !line.contains('@'),
                        "{level}: {line}"
                    );
                }
            }
        }
    }
}

/// What `ls --json` says of a scene, less the keys that are no part of the difference
/// (`output_at`, the word of `activity`, `focus_rank`, a tab's `keys`, `caller`): a key that
/// differs between two scenes and is told by no event is lost to a reader of the stream.
fn what_ls_says(scene: &Scene) -> String {
    let mut json = scene.json();
    for key in [
        "\"activity\":\"",
        "\"output_at\":",
        "\"focus_rank\":",
        "\"keys\":",
        "\"caller\":",
    ] {
        while let Some(at) = json.find(key) {
            let rest = &json[at + key.len()..];
            let end = if key.ends_with('"') {
                rest.find('"').map_or(rest.len(), |end| end + 1)
            } else if let Some(inner) = rest.strip_prefix('"') {
                inner.find('"').map_or(rest.len(), |end| end + 2)
            } else {
                rest.find([',', '}']).unwrap_or(rest.len())
            };
            json.replace_range(at..at + key.len() + end, "");
        }
    }
    json
}

#[test]
fn no_key_of_ls_that_differs_between_two_scenes_is_lost_to_the_events() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for round in 0..1500 {
        let old = random_scene(&mut rng);
        let new = if round % 3 == 0 {
            random_scene(&mut rng)
        } else {
            evolved(&mut rng, &old)
        };
        if what_ls_says(&old) != what_ls_says(&new) {
            assert!(
                !diff(&old, &new).is_empty(),
                "ls says another thing and the stream nothing:\n{}\n{}",
                what_ls_says(&old),
                what_ls_says(&new)
            );
        }
    }
}

// ─── A reader's stream ───────────────────────────────────────────────────

#[test]
fn a_stream_begins_with_the_scene_and_tells_each_time_what_moved_since_the_one_before() {
    let (mut stream, first) = Stream::open(Format::Json, &base(), 5);
    assert_eq!(first, scene_line(&base(), 5));
    assert_eq!(stream.moved(&base(), 6), "", "nothing moved: nothing said");

    let mut typing = base();
    typing.typing = Some("p2".to_owned());
    let lines = stream.moved(&typing, 7);
    assert_eq!(
        lines,
        "{\"type\":\"focus_changed\",\"at\":7,\"pane\":\"p2\",\"name\":null,\"machine\":null}\n"
    );
    assert_eq!(
        stream.moved(&typing, 8),
        "",
        "what was said is not said again"
    );

    // Two things that moved are two lines, in the order a reader can apply them.
    let mut both = typing.clone();
    both.typing = None;
    row_of(&mut both, "p2", None).status.cwd = Some(b"/srv".to_vec());
    let lines = stream.moved(&both, 9);
    assert_eq!(lines.lines().count(), 2, "{lines}");
    assert!(
        lines.lines().all(|line| line.contains("\"at\":9")),
        "{lines}"
    );
}

#[test]
fn a_stream_in_text_is_one_line_a_person_reads_for_each_thing_that_moved() {
    let (mut stream, first) = Stream::open(Format::Text, &base(), 5);
    assert_eq!(first, base().text(5));
    let mut moved = base();
    row_of(&mut moved, "p1", None).status.cwd = Some(b"/srv/web".to_vec());
    assert_eq!(
        stream.moved(&moved, 6),
        "directory_changed p1 directory=/srv/web\n"
    );
}

#[test]
fn the_line_that_ends_a_stream_is_one_line_of_the_format_the_reader_asked_for() {
    let (stream, _) = Stream::open(Format::Json, &base(), 1);
    let line = stream.farewell("it did not read\nwhat it was told\u{1b}[2J", 3);
    assert!(is_one_json_object(&line), "{line:?}");
    assert!(
        line.starts_with("{\"type\":\"closed\",\"at\":3,\"reason\":\""),
        "{line}"
    );
    let (text, _) = Stream::open(Format::Text, &base(), 1);
    let line = text.farewell("commands are off", 3);
    assert_eq!(line, "closed commands are off\n");
    let hostile = text.farewell("a\nb\u{7}c", 3);
    assert_eq!(hostile.matches('\n').count(), 1, "{hostile:?}");
    assert!(
        !hostile.chars().any(|c| c.is_control() && c != '\n'),
        "{hostile:?}"
    );
}

#[test]
fn a_reader_that_sees_every_machine_has_every_accounts_list_asked_for() {
    use crate::agent::level::CommandLevel::{Full, Own, Screen};
    let machines = ["me@rasp:22", "local"];
    // `full` lists the other machines' terminals: their servers are asked, not only the reader's own.
    assert_eq!(
        accounts_to_refresh(&[("local", Full)], &machines),
        ["local", "me@rasp:22"]
    );
    // What a level does not list is not asked for.
    for level in [Own, Screen] {
        assert_eq!(
            accounts_to_refresh(&[("local", level)], &machines),
            ["local"]
        );
    }
    // A reader on a server that sees every machine is the reason for all of them; the rest of the
    // readers add only their own.
    assert_eq!(
        accounts_to_refresh(
            &[("a@b:22", Own), ("local", Full), ("a@b:22", Own)],
            &machines
        ),
        ["a@b:22", "local", "me@rasp:22"]
    );
    assert!(accounts_to_refresh(&[], &machines).is_empty());
}
