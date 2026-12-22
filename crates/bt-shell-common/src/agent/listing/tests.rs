use crate::agent::Anchor;
use kablo_proto::SessionId;
use kablo_proto::v1::{Activity, Exit, Size, State, Status, StatusRecord};

use super::*;

const NOW: u64 = 1_000_000;

fn status(id: &str, program: &str) -> Status {
    let mut status = Status::new(SessionId::new(id).expect("a valid id"));
    status.program = Some(program.as_bytes().to_vec());
    status.size = Size {
        cols: 120,
        rows: 30,
        xpixel: 0,
        ypixel: 0,
    };
    status.state = State::RUNNING;
    status
}

/// What the server says of a program that keeps `records` (`None`: it cannot say), with `title`
/// as the title the program set.
fn said(records: Option<Vec<StatusRecord>>, title: Option<&str>) -> Activity {
    let mut said = Activity::default();
    said.records = records;
    said.title = title.map(str::to_owned);
    said
}

/// A record with the fields a program that reports a state gives, as the relay times it.
fn record(id: &str, state: &str, since: u64) -> StatusRecord {
    let mut record = StatusRecord::new(id, state);
    record.app = Some("claude-code".to_owned());
    record.effective_app = Some("claude-code".to_owned());
    record.updated_at = Some(since + 5);
    record.since = Some(since);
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

fn terminal(name: &str) -> Pane {
    Pane::Terminal(name.to_owned())
}

/// The tree of a tab whose panes are told by `names` (a pane not in it is another machine).
fn tree(shape: &Tree, names: &[(u64, &str)]) -> Node {
    Node::of(shape, &|id| {
        names
            .iter()
            .find(|(pane, _)| *pane == id)
            .map_or(Pane::Elsewhere, |(_, name)| terminal(name))
    })
}

fn pair(axis: Axis, ratio: f64, first: Tree, second: Tree) -> Tree {
    Tree::Split {
        axis,
        ratio,
        first: Box::new(first),
        second: Box::new(second),
    }
}

fn leaf(id: u64) -> Tree {
    Tree::Leaf(id)
}

/// A tab, as the scene builds them: the number, the group's number if it is in one, the shortcut.
fn tab(
    id: u64,
    group: Option<u64>,
    keys: Option<&str>,
    shape: &Tree,
    names: &[(u64, &str)],
) -> Tab {
    Tab {
        id,
        group,
        keys: keys.map(str::to_owned),
        label: None,
        title: None,
        selected: false,
        zoomed: None,
        tree: tree(shape, names),
        cards: Vec::new(),
    }
}

/// A scene with every kind of thing in it.
fn scene() -> Scene {
    // In a group, selected, named and titled.
    let first = Tab {
        label: Some("api".to_owned()),
        title: Some("npm".to_owned()),
        selected: true,
        ..tab(
            3,
            Some(1),
            Some("⌘1"),
            &pair(
                Axis::Horizontal,
                0.5,
                leaf(1),
                pair(Axis::Vertical, 0.6, leaf(2), leaf(3)),
            ),
            &[(1, "p4"), (2, "p7"), (3, "p9")],
        )
    };
    // Zoomed, and not the selected tab: nothing in it is on screen. Titled, not named.
    let zoomed = Tab {
        title: Some("htop".to_owned()),
        zoomed: Some(terminal("p12")),
        ..tab(
            4,
            Some(1),
            Some("⌘2"),
            &pair(Axis::Horizontal, 0.5, leaf(4), leaf(5)),
            &[(4, "p12"), (5, "p13")],
        )
    };
    // Nothing of this server's, in a group that has tabs that are: one line, no id.
    let alongside = tab(
        7,
        Some(1),
        Some("⌘3"),
        &pair(Axis::Horizontal, 0.5, leaf(12), leaf(13)),
        &[],
    );
    // In no group, no shortcut, and a side that is nothing of this server's folds into one node.
    let grouped = Tab {
        label: Some("logs".to_owned()),
        ..tab(
            5,
            None,
            None,
            &pair(
                Axis::Horizontal,
                0.3,
                leaf(6),
                pair(Axis::Vertical, 0.5, leaf(7), leaf(8)),
            ),
            &[(6, "p15")],
        )
    };
    // A group of nothing but other machines' tabs: one line, no id and no label.
    let foreign = tab(
        6,
        Some(2),
        Some("⌘4"),
        &pair(Axis::Horizontal, 0.5, leaf(9), leaf(10)),
        &[],
    );
    let loose = tab(8, None, Some("⌘5"), &leaf(14), &[]);
    // A terminal nobody numbered stands in a tab by its name.
    let behind = Tab {
        selected: true,
        ..tab(
            9,
            None,
            Some("⌘1"),
            &pair(Axis::Horizontal, 0.5, leaf(11), leaf(15)),
            &[(11, "p30"), (15, "b-0a1b")],
        )
    };
    let elsewhere = tab(10, None, None, &leaf(16), &[]);

    let mut shell = status("p4", "zsh");
    shell.started = Some(NOW - 3700);
    shell.front_is_own = Some(true);
    shell.output_at = Some(NOW - 5);
    shell.cwd = Some(b"/home/ada/api".to_vec());
    // The relay knows the program keeps no records: not the same as not knowing them.
    shell.activity = Some(said(Some(Vec::new()), None));

    let mut htop = status("p7", "htop");
    htop.started = Some(NOW - 900);
    htop.front_is_own = Some(false);
    htop.front_started = Some(NOW - 125);
    htop.output_at = Some(NOW);
    htop.cwd = Some(b"/home/ada".to_vec());
    let mut working = record("", "working", NOW - 125);
    working.kind = Some("task".to_owned());
    working.progress = Some(40);
    working.title = Some("htop".to_owned());
    htop.activity = Some(said(
        Some(vec![working, record("lint", "done", NOW - 30)]),
        Some("htop - ada"),
    ));

    let mut ssh = status("p9", "ssh");
    ssh.secret = true;
    ssh.started = Some(NOW - 12);
    ssh.front_is_own = Some(false);
    ssh.front_started = Some(NOW - 12);
    ssh.output_at = Some(NOW - 12);

    let mut ended = status("p12", "zsh");
    ended.state = State::ENDED;
    ended.exit = Some(Exit::Code(1));
    ended.started = Some(NOW - 400);
    ended.output_at = Some(NOW - 300);
    ended.label = Some("build".to_owned());
    ended.resume = Some(b"claude".to_vec());

    let mut killed = status("p13", "make");
    killed.state = State::ENDED;
    killed.exit = Some(Exit::Signal(9));

    let mut broken = status("p14", "zsh");
    broken.state = State::BROKEN;

    // The relay says nothing of the times: it runs, and that is all.
    let old = status("p15", "node");

    // A program started in place of the shell: in front, and its own, and not idle.
    let mut dev = status("p30", "node");
    dev.started = Some(NOW - 60);
    dev.front_is_own = Some(true);
    dev.output_at = Some(NOW - 1);
    dev.cwd = Some(b"/srv/app".to_vec());
    let mut asking = record("", "blocked", NOW - 20);
    asking.msg = Some("Allow `rm -rf build`?".to_owned());
    asking.owner = Some(b"node".to_vec());
    dev.activity = Some(said(Some(vec![asking]), None));

    // No pane has it: it is in the list of what runs in the background.
    let mut listed = status("p41", "zsh");
    listed.started = Some(NOW);
    listed.front_is_own = Some(true);
    listed.output_at = Some(NOW);

    // A terminal a person made with kablo itself.
    let mut named = status("b-0a1b", "zsh");
    named.started = Some(NOW - 90_000);
    named.front_is_own = Some(true);
    named.output_at = Some(NOW - 7200);

    let opened = |status: Status, by: &str| Row {
        opened_by: Some(by.to_owned()),
        ..row(status)
    };
    Scene {
        caller: Some("p4".to_owned()),
        typing: Some("p7".to_owned()),
        windows: Some(vec![
            Window {
                id: 1,
                visible: true,
                hotkey: false,
                groups: vec![
                    Group {
                        id: 1,
                        label: "api".to_owned(),
                    },
                    Group {
                        id: 2,
                        label: "vault".to_owned(),
                    },
                ],
                tabs: vec![first, zoomed, alongside, grouped, foreign, loose],
            },
            Window {
                id: 2,
                visible: false,
                hotkey: false,
                groups: Vec::new(),
                tabs: vec![behind],
            },
            Window {
                id: 5,
                visible: true,
                hotkey: false,
                groups: Vec::new(),
                tabs: vec![elsewhere],
            },
        ]),
        // Not in the order the table prints them.
        terminals: vec![
            row(named),
            opened(dev, "p4"),
            row(htop),
            opened(listed, "p4"),
            row(shell),
            opened(ended, "p4"),
            row(ssh),
            row(killed),
            row(broken),
            row(old),
        ],
    }
}

#[test]
fn the_scene_is_told_as_windows_groups_tabs_and_trees_and_then_a_table() {
    let expected = "\
You are p4. The user is typing in p7.

window id:w1
  group id:g1 label:\"api\"
    tab id:t3 keys:⌘1 label:\"api\" title:\"npm\" (selected)
      side by side 50/50
        pane id:p4 (on screen)
        stacked 60/40
          pane id:p7 (on screen)
          pane id:p9 (on screen)
    tab id:t4 keys:⌘2 title:\"htop\" (zoomed on p12)
      side by side 50/50
        pane id:p12 label:\"build\"
        pane id:p13
    tab keys:⌘3 another machine
  tab id:t5 label:\"logs\"
    side by side 30/70
      pane id:p15
      another machine
  group another machine
  tab keys:⌘5 another machine
window id:w2 (hidden)
  tab id:t9 keys:⌘1 (selected)
    side by side 50/50
      pane id:p30
      pane name:\"b-0a1b\"
window another machine

ID             TAB   LABEL  PROGRAM  STATE            STATUS   AGE      QUIET   SIZE    OPENED BY  DIRECTORY
p4             t3    -      zsh      idle             -        1h 01m   5s      120x30  -          /home/ada/api
p7             t3    -      htop     running 2m 05s   working  15m 00s  0s      120x30  -          /home/ada
p9             t3    -      ssh      password prompt  unknown  12s      12s     120x30  -          -
p12            t4    build  zsh      exited 1         -        6m 40s   5m 00s  120x30  p4         -
p13            t4    -      make     signal 9         -        -        -       120x30  -          -
p14            none  -      zsh      broken           -        -        -       120x30  -          -
p15            t5    -      node     running          unknown  -        -       120x30  -          -
p30            t9    -      node     running 1m 00s   blocked  1m 00s   1s      120x30  p4         /srv/app
p41            none  -      zsh      idle             unknown  0s       0s      120x30  p4         -
name:\"b-0a1b\"  t9    -      zsh      idle             unknown  25h 00m  2h 00m  120x30  -          -
";
    assert_eq!(scene().text(NOW), expected);
}

#[test]
fn a_tab_with_a_label_and_a_title_says_both_and_a_pane_its_id_and_label() {
    let mut server = status("p9", "npm");
    server.label = Some("server".to_owned());
    let scene = Scene {
        caller: None,
        typing: None,
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: vec![Group {
                id: 1,
                label: "api".to_owned(),
            }],
            tabs: vec![
                Tab {
                    label: Some("web".to_owned()),
                    title: Some("npm".to_owned()),
                    selected: true,
                    ..tab(3, Some(1), None, &leaf(1), &[(1, "p9")])
                },
                Tab {
                    title: Some("zsh".to_owned()),
                    ..tab(4, Some(1), None, &leaf(2), &[(2, "p12")])
                },
            ],
        }]),
        terminals: vec![row(server), row(status("p12", "zsh"))],
    };
    let text = scene.text(NOW);
    let layout = text.split("\n\n").next().expect("the layout");
    assert_eq!(
        layout,
        "\
window id:w1
  group id:g1 label:\"api\"
    tab id:t3 label:\"web\" title:\"npm\" (selected)
      pane id:p9 label:\"server\" (on screen)
    tab id:t4 title:\"zsh\"
      pane id:p12"
    );
}

#[test]
fn tabs_of_one_group_stand_together_and_a_tab_in_none_stands_alone() {
    let one = |id: u64, group: Option<u64>, pane: u64, name: &str| {
        tab(id, group, None, &leaf(pane), &[(pane, name)])
    };
    let scene = Scene {
        caller: None,
        typing: None,
        windows: Some(vec![Window {
            id: 2,
            visible: true,
            hotkey: false,
            groups: vec![
                Group {
                    id: 1,
                    label: "one".to_owned(),
                },
                Group {
                    id: 4,
                    label: "four".to_owned(),
                },
            ],
            tabs: vec![
                one(1, None, 1, "p1"),
                one(2, Some(1), 2, "p2"),
                one(3, Some(1), 3, "p3"),
                one(4, Some(4), 4, "p4"),
                one(5, None, 5, "p5"),
            ],
        }]),
        terminals: Vec::new(),
    };
    let text = scene.text(NOW);
    assert_eq!(
        text.split("\n\n").next().expect("the layout"),
        "\
window id:w2
  tab id:t1
    pane id:p1
  group id:g1 label:\"one\"
    tab id:t2
      pane id:p2
    tab id:t3
      pane id:p3
  group id:g4 label:\"four\"
    tab id:t4
      pane id:p4
  tab id:t5
    pane id:p5"
    );
}

#[test]
fn an_idle_terminal_is_a_shell_waiting_and_a_program_in_its_place_is_running() {
    let at = |program: &str, own: Option<bool>| {
        let mut one = status("p1", program);
        one.started = Some(NOW - 30);
        one.front_started = Some(NOW - 20);
        one.front_is_own = own;
        Doing::of(&one, NOW).text()
    };
    assert_eq!(at("zsh", Some(true)), "idle");
    assert_eq!(
        at("-zsh", Some(true)),
        "idle",
        "a login shell is named with a dash"
    );
    assert_eq!(at("fish", Some(true)), "idle");
    assert_eq!(
        at("vim", Some(true)),
        "running 20s",
        "its own program, from when it began"
    );
    assert_eq!(
        at("vim", Some(false)),
        "running 20s",
        "from when the program in front began"
    );
    let mut unread = status("p1", "vim");
    unread.started = Some(NOW - 30);
    unread.front_is_own = Some(true);
    assert_eq!(
        Doing::of(&unread, NOW).text(),
        "running 30s",
        "its own program, from the terminal's start when the front one's is not known"
    );
    assert_eq!(at("zsh", None), "running");
    let mut nameless = status("p1", "zsh");
    nameless.program = None;
    nameless.front_is_own = Some(true);
    assert_eq!(
        Doing::of(&nameless, NOW).text(),
        "running",
        "a program that is not named is not known to be a shell"
    );
    // A password prompt is a prompt whatever else the times say, and only while it runs.
    let mut asking = status("p1", "zsh");
    asking.secret = true;
    asking.front_is_own = Some(true);
    assert_eq!(Doing::of(&asking, NOW).text(), "password prompt");
    asking.state = State::ENDED;
    assert_eq!(Doing::of(&asking, NOW).text(), "exited");
    asking.state = State(9);
    assert_eq!(Doing::of(&asking, NOW).text(), "unknown");
}

#[test]
fn the_times_are_the_cards_and_the_counters() {
    // The same reading of a status as the card's rows make of a terminal in the background.
    let mut one = status("p1", "htop");
    one.front_is_own = Some(false);
    one.front_started = Some(NOW - 125);
    assert_eq!(
        crate::server_card::running_text(Some(Duration::from_secs(125))),
        "running 2m 05s"
    );
    assert_eq!(Doing::of(&one, NOW).text(), "running 2m 05s");
    // Below a second there is no counter: `running`, and an age of `0s`.
    one.front_started = Some(NOW);
    assert_eq!(Doing::of(&one, NOW).text(), "running");
    assert_eq!(since(NOW, Some(NOW)), "0s");
    // A clock that is behind is not a time in the future, and one that is far off is bounded.
    assert_eq!(since(NOW, Some(NOW + 50)), "0s");
    assert_eq!(since(NOW, None), "-");
    assert!(since(u64::MAX, Some(0)).ends_with('m'));
}

#[test]
fn what_is_not_this_servers_is_one_line_without_an_id_and_a_side_of_other_machines_is_one_node() {
    let text = scene().text(NOW);
    // A pane's side, a tab in a group, a group, a tab of its own and a window.
    assert_eq!(text.matches("another machine").count(), 5, "{text}");
    assert!(text.contains("    tab keys:⌘3 another machine\n"), "{text}");
    assert!(text.contains("  group another machine\n"), "{text}");
    assert!(text.contains("  tab keys:⌘5 another machine\n"), "{text}");
    assert!(text.contains("\nwindow another machine\n"), "{text}");
    // The ids and labels of what is not shown are in no line: not t6, t7, t10, w5, g2.
    for hidden in ["t6", "t7", "t10", "w5", "g2", "vault"] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    let json = scene().json();
    for hidden in ["\"t6\"", "\"t7\"", "\"t10\"", "\"w5\"", "\"g2\"", "vault"] {
        assert!(!json.contains(hidden), "{hidden} in {json}");
    }
    // A label the user gave a tab of other machines stays out too: the builder decides what a tab
    // may be called, and the listing never prints the name of a tab it does not show.
    let mut named = scene();
    if let Some(windows) = &mut named.windows {
        windows[0].tabs[4].label = Some("Deploy".to_owned());
        windows[0].tabs[5].label = Some("Deploy".to_owned());
        windows[0].tabs[5].title = Some("Deploy".to_owned());
    }
    assert!(!named.text(NOW).contains("Deploy"), "{}", named.text(NOW));
    assert!(!named.json().contains("Deploy"), "{}", named.json());
    // Whoever built the tree, the folding is the listing's.
    let loose = Node::Split {
        axis: Axis::Vertical,
        ratio: 0.5,
        first: Box::new(Node::Pane(Pane::Elsewhere)),
        second: Box::new(Node::Pane(Pane::Elsewhere)),
    };
    assert_eq!(loose.folded(), Node::Pane(Pane::Elsewhere));
}

#[test]
fn a_terminal_on_screen_is_in_a_visible_window_in_the_selected_tab_and_not_behind_a_zoom() {
    let shape = pair(Axis::Horizontal, 0.5, leaf(1), leaf(2));
    let names = [(1, "p1"), (2, "p2")];
    let one = |visible, selected, zoomed: Option<Pane>| {
        let scene = Scene {
            caller: None,
            typing: None,
            windows: Some(vec![Window {
                id: 1,
                visible,
                hotkey: false,
                groups: Vec::new(),
                tabs: vec![Tab {
                    selected,
                    zoomed,
                    ..tab(1, None, None, &shape, &names)
                }],
            }]),
            terminals: Vec::new(),
        };
        let text = scene.text(NOW);
        (
            text.contains("p1 (on screen)"),
            text.contains("p2 (on screen)"),
        )
    };
    assert_eq!(one(true, true, None), (true, true));
    assert_eq!(
        one(false, true, None),
        (false, false),
        "the window is not visible"
    );
    assert_eq!(
        one(true, false, None),
        (false, false),
        "the tab is not selected"
    );
    assert_eq!(
        one(true, true, Some(terminal("p2"))),
        (false, true),
        "p1 is behind the zoom"
    );
    assert_eq!(
        one(true, true, Some(Pane::Elsewhere)),
        (false, false),
        "the zoom is another machine's pane: nothing of this server's is shown"
    );
}

#[test]
fn a_text_from_the_server_cannot_move_the_readers_terminal() {
    let mut hostile = status("p1", "zsh\u{1b}]0;pwned\u{7}");
    hostile.label = Some("a\u{1b}[31mb".to_owned());
    hostile.cwd = Some(b"/tmp/\x1b[2Jx".to_vec());
    let scene = Scene {
        caller: None,
        typing: None,
        windows: None,
        terminals: vec![Row {
            opened_by: Some("p0\n\u{1b}".to_owned()),
            ..row(hostile)
        }],
    };
    let text = scene.text(NOW);
    assert!(
        text.chars().all(|c| c == '\n' || !c.is_control()),
        "{text:?}"
    );
    assert!(text.contains("zsh?]0;pwned?"), "{text}");
    assert!(text.contains("a?[31mb"), "{text}");
    // JSON escapes them instead.
    let json = scene.json();
    assert!(json.contains("\\u001b"), "{json}");
    assert!(
        json.chars().all(|c| c == '\n' || !c.is_control()),
        "{json:?}"
    );
}

#[test]
fn with_the_mac_away_the_table_stands_alone() {
    let mut waiting = row(status("p9", "npm"));
    waiting.waiting = true;
    waiting.opened_by = Some("p4".to_owned());
    let scene = Scene {
        caller: Some("p4".to_owned()),
        typing: None,
        windows: None,
        terminals: vec![waiting, row(status("p4", "zsh"))],
    };
    let expected = "\
You are p4.

The bateri app is not connected, so what is on screen is not known.

ID  TAB      LABEL  PROGRAM  STATE    STATUS   AGE  QUIET  SIZE    OPENED BY  DIRECTORY
p4  -        -      zsh      running  unknown  -    -      120x30  -          -
p9  waiting  -      npm      running  unknown  -    -      120x30  p4         -
";
    assert_eq!(scene.text(NOW), expected);
    let json = scene.json();
    let parsed = Json::parse(&json);
    assert_eq!(parsed.get("windows"), &Json::Null);
    let terminals = parsed.get("terminals").items();
    assert_eq!(terminals[0].get("placed").string(), "unknown");
    assert_eq!(terminals[1].get("placed").string(), "waiting");
}

#[test]
fn small_scenes_say_what_is_missing() {
    let empty = Scene {
        caller: None,
        typing: None,
        windows: Some(Vec::new()),
        terminals: Vec::new(),
    };
    assert_eq!(empty.text(NOW), "No windows are open.\n\nNo terminals.\n");
    let alone = Scene {
        caller: Some("p3".to_owned()),
        typing: Some("p3".to_owned()),
        ..empty.clone()
    };
    assert!(
        alone
            .text(NOW)
            .starts_with("You are p3, and the user is typing in it.\n\n")
    );
    let typing = Scene {
        typing: Some("p8".to_owned()),
        ..empty
    };
    assert!(
        typing
            .text(NOW)
            .starts_with("The user is typing in p8.\n\nNo windows")
    );
}

// ─── JSON ────────────────────────────────────────────────────────────────

/// Just enough JSON to hold the output to the grammar: the tests do not trust the writer to
/// check the writer.
#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Json {
        let mut at = Reader {
            chars: text.chars().collect(),
            at: 0,
        };
        let value = at.value();
        at.space();
        assert_eq!(at.at, at.chars.len(), "trailing text after the value");
        value
    }

    fn get(&self, key: &str) -> &Json {
        match self {
            Json::Object(pairs) => pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
                .unwrap_or_else(|| panic!("no key {key:?} in {self:?}")),
            other => panic!("{other:?} has no keys"),
        }
    }

    fn items(&self) -> &[Json] {
        match self {
            Json::Array(items) => items,
            other => panic!("{other:?} is no array"),
        }
    }

    fn string(&self) -> &str {
        match self {
            Json::String(text) => text,
            other => panic!("{other:?} is no string"),
        }
    }

    fn keys(&self) -> Vec<&str> {
        match self {
            Json::Object(pairs) => pairs.iter().map(|(name, _)| name.as_str()).collect(),
            other => panic!("{other:?} has no keys"),
        }
    }
}

struct Reader {
    chars: Vec<char>,
    at: usize,
}

impl Reader {
    fn space(&mut self) {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn take(&mut self, c: char) {
        self.space();
        assert_eq!(
            self.chars.get(self.at),
            Some(&c),
            "expected {c:?} at {}",
            self.at
        );
        self.at += 1;
    }

    fn word(&mut self, word: &str) {
        for c in word.chars() {
            assert_eq!(
                self.chars.get(self.at),
                Some(&c),
                "in {word:?} at {}",
                self.at
            );
            self.at += 1;
        }
    }

    fn value(&mut self) -> Json {
        self.space();
        match self.chars.get(self.at).copied() {
            Some('n') => {
                self.word("null");
                Json::Null
            }
            Some('t') => {
                self.word("true");
                Json::Bool(true)
            }
            Some('f') => {
                self.word("false");
                Json::Bool(false)
            }
            Some('"') => Json::String(self.string()),
            Some('[') => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.chars.get(self.at) == Some(&']') {
                    self.at += 1;
                    return Json::Array(items);
                }
                loop {
                    items.push(self.value());
                    self.space();
                    match self.chars.get(self.at) {
                        Some(',') => self.at += 1,
                        Some(']') => {
                            self.at += 1;
                            return Json::Array(items);
                        }
                        other => panic!("in an array: {other:?} at {}", self.at),
                    }
                }
            }
            Some('{') => {
                self.at += 1;
                let mut pairs = Vec::new();
                self.space();
                if self.chars.get(self.at) == Some(&'}') {
                    self.at += 1;
                    return Json::Object(pairs);
                }
                loop {
                    self.space();
                    let key = self.string();
                    self.take(':');
                    pairs.push((key, self.value()));
                    self.space();
                    match self.chars.get(self.at) {
                        Some(',') => self.at += 1,
                        Some('}') => {
                            self.at += 1;
                            return Json::Object(pairs);
                        }
                        other => panic!("in an object: {other:?} at {}", self.at),
                    }
                }
            }
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = self.at;
                while self
                    .chars
                    .get(self.at)
                    .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+'))
                {
                    self.at += 1;
                }
                let text: String = self.chars[start..self.at].iter().collect();
                Json::Number(text.parse().unwrap_or_else(|_| panic!("number {text:?}")))
            }
            other => panic!("a value was expected: {other:?} at {}", self.at),
        }
    }

    fn string(&mut self) -> String {
        self.take('"');
        let mut out = String::new();
        loop {
            let c = *self.chars.get(self.at).expect("a string that ends");
            self.at += 1;
            match c {
                '"' => return out,
                '\\' => {
                    let escape = *self.chars.get(self.at).expect("an escape");
                    self.at += 1;
                    out.push(match escape {
                        '"' => '"',
                        '\\' => '\\',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            let digits: String = self.chars[self.at..self.at + 4].iter().collect();
                            self.at += 4;
                            char::from_u32(u32::from_str_radix(&digits, 16).expect("hex"))
                                .expect("a scalar value")
                        }
                        other => panic!("escape {other:?}"),
                    });
                }
                c => {
                    assert!(
                        !c.is_control(),
                        "a raw control character in a string: {c:?}"
                    );
                    out.push(c);
                }
            }
        }
    }
}

#[test]
fn the_json_is_json_and_says_what_the_text_says() {
    let json = scene().json();
    let parsed = Json::parse(&json);
    assert_eq!(parsed.get("caller").string(), "p4");
    assert_eq!(parsed.get("typing").string(), "p7");

    let windows = parsed.get("windows").items();
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].keys(), ["id", "visible", "groups", "tabs"]);
    assert_eq!(windows[0].get("id").string(), "w1");
    assert_eq!(windows[0].get("visible"), &Json::Bool(true));
    assert_eq!(windows[1].get("id").string(), "w2");
    assert_eq!(windows[1].get("visible"), &Json::Bool(false));
    // A window of nothing but other machines' tabs is told as that and nothing more.
    assert_eq!(
        windows[2],
        Json::Object(vec![("elsewhere".to_owned(), Json::Bool(true))])
    );
    // The groups that have a tab to see: g1, not g2.
    let groups = windows[0].get("groups").items();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].keys(), ["id", "label"]);
    assert_eq!(groups[0].get("id").string(), "g1");
    assert_eq!(groups[0].get("label").string(), "api");
    let tabs = windows[0].get("tabs").items();
    assert_eq!(tabs.len(), 6);

    // The tree is the tree: an axis, the first share, two sides.
    let root = tabs[0].get("tree");
    assert_eq!(root.keys(), ["axis", "ratio", "first", "second"]);
    assert_eq!(root.get("axis").string(), "side_by_side");
    assert_eq!(root.get("ratio"), &Json::Number(0.5));
    assert_eq!(root.get("first").get("id").string(), "p4");
    assert_eq!(root.get("first").get("name"), &Json::Null);
    assert_eq!(root.get("first").get("on_screen"), &Json::Bool(true));
    // Every pane of a terminal says the layer it is in, the flat area's too.
    assert_eq!(
        root.get("first").keys(),
        [
            "id",
            "name",
            "machine",
            "label",
            "on_screen",
            "floating",
            "minimized"
        ]
    );
    assert_eq!(root.get("first").get("floating"), &Json::Bool(false));
    assert_eq!(root.get("first").get("minimized"), &Json::Bool(false));
    let stacked = root.get("second");
    assert_eq!(stacked.get("axis").string(), "stacked");
    assert_eq!(stacked.get("ratio"), &Json::Number(0.6));

    // A tab's id, group, label and title; a zoom; a side of other machines.
    assert_eq!(
        tabs[0].keys(),
        [
            "id", "group", "keys", "label", "title", "selected", "zoomed", "tree", "cards"
        ]
    );
    assert_eq!(tabs[0].get("cards"), &Json::Array(Vec::new()));
    assert_eq!(tabs[0].get("id").string(), "t3");
    assert_eq!(tabs[0].get("group").string(), "g1");
    assert_eq!(tabs[0].get("label").string(), "api");
    assert_eq!(tabs[0].get("title").string(), "npm");
    assert_eq!(tabs[0].get("keys").string(), "⌘1");
    assert_eq!(tabs[0].get("zoomed"), &Json::Null);
    assert_eq!(tabs[1].get("label"), &Json::Null);
    assert_eq!(tabs[1].get("title").string(), "htop");
    assert_eq!(tabs[1].get("zoomed").get("id").string(), "p12");
    assert_eq!(tabs[1].get("zoomed").get("label").string(), "build");
    assert_eq!(
        tabs[1].get("tree").get("first").get("on_screen"),
        &Json::Bool(false)
    );
    // A tab of other machines in a group that has others: no id, no group, no label.
    assert_eq!(
        tabs[2],
        Json::Object(vec![
            ("elsewhere".to_owned(), Json::Bool(true)),
            ("keys".to_owned(), Json::String("⌘3".to_owned())),
            ("selected".to_owned(), Json::Bool(false)),
        ])
    );
    // No group and no shortcut: `null`, the key is there.
    assert_eq!(tabs[3].get("id").string(), "t5");
    assert_eq!(tabs[3].get("group"), &Json::Null);
    assert_eq!(tabs[3].get("keys"), &Json::Null);
    assert_eq!(
        tabs[3].get("tree").get("second"),
        &Json::Object(vec![("elsewhere".to_owned(), Json::Bool(true))])
    );
    // A terminal nobody numbered has no id, and its name instead.
    let behind = windows[1].get("tabs").items()[0].get("tree");
    assert_eq!(behind.get("second").get("id"), &Json::Null);
    assert_eq!(behind.get("second").get("name").string(), "b-0a1b");

    // The terminals, in the table's order, with kablo's names for what kablo names.
    let rows = parsed.get("terminals").items();
    let ids: Vec<Option<&str>> = rows
        .iter()
        .map(|row| match row.get("id") {
            Json::Null => None,
            id => Some(id.string()),
        })
        .collect();
    assert_eq!(
        ids,
        [
            Some("p4"),
            Some("p7"),
            Some("p9"),
            Some("p12"),
            Some("p13"),
            Some("p14"),
            Some("p15"),
            Some("p30"),
            Some("p41"),
            None
        ]
    );
    assert_eq!(rows[9].get("name").string(), "b-0a1b");
    assert_eq!(rows[0].get("name"), &Json::Null);
    assert_eq!(
        rows[0].keys(),
        [
            "id",
            "name",
            "machine",
            "state",
            "activity",
            "program",
            "directory",
            "resume",
            "cols",
            "rows",
            "exit",
            "secret",
            "label",
            "started",
            "front_started",
            "front_is_own",
            "output_at",
            "opened_by",
            "view",
            "status",
            "title",
            "reply",
            "focus_rank",
            "placed",
            "window",
            "group",
            "tab"
        ]
    );
    let by_id = |id: &str| {
        rows.iter()
            .find(|row| row.get("id") != &Json::Null && row.get("id").string() == id)
            .expect(id)
    };
    assert_eq!(by_id("p4").get("activity").string(), "idle");
    assert_eq!(by_id("p4").get("state").string(), "running");
    assert_eq!(by_id("p4").get("directory").string(), "/home/ada/api");
    assert_eq!(by_id("p4").get("resume"), &Json::Null);
    assert_eq!(by_id("p12").get("resume").string(), "claude");
    assert_eq!(by_id("p4").get("cols"), &Json::Number(120.0));
    assert_eq!(by_id("p4").get("front_is_own"), &Json::Bool(true));
    assert_eq!(by_id("p4").get("front_started"), &Json::Null);
    assert_eq!(
        by_id("p4").get("started"),
        &Json::Number((NOW - 3700) as f64)
    );
    assert_eq!(by_id("p4").get("placed").string(), "tab");
    assert_eq!(by_id("p4").get("window").string(), "w1");
    assert_eq!(by_id("p4").get("group").string(), "g1");
    assert_eq!(by_id("p4").get("tab").string(), "t3");
    // In a tab that is in no group: the key is there, `null`.
    assert_eq!(by_id("p15").get("tab").string(), "t5");
    assert_eq!(by_id("p15").get("group"), &Json::Null);
    assert_eq!(by_id("p7").get("activity").string(), "running");
    assert_eq!(by_id("p9").get("activity").string(), "password_prompt");
    assert_eq!(by_id("p9").get("secret"), &Json::Bool(true));
    assert_eq!(by_id("p12").get("state").string(), "ended");
    assert_eq!(by_id("p12").get("activity").string(), "exited");
    assert_eq!(
        by_id("p12").get("exit"),
        &Json::Object(vec![("code".to_owned(), Json::Number(1.0))])
    );
    assert_eq!(
        by_id("p13").get("exit"),
        &Json::Object(vec![("signal".to_owned(), Json::Number(9.0))])
    );
    assert_eq!(by_id("p12").get("label").string(), "build");
    assert_eq!(by_id("p12").get("opened_by").string(), "p4");
    assert_eq!(by_id("p14").get("activity").string(), "broken");
    assert_eq!(by_id("p41").get("placed").string(), "list");
    assert_eq!(by_id("p41").get("window"), &Json::Null);
    assert_eq!(by_id("p41").get("tab"), &Json::Null);
    assert_eq!(by_id("p30").get("window").string(), "w2");
    assert_eq!(rows[9].get("tab").string(), "t9");
}

#[test]
fn the_json_of_a_small_scene_is_this_exactly() {
    let mut shell = status("p4", "zsh");
    shell.front_is_own = Some(true);
    shell.started = Some(100);
    shell.output_at = Some(160);
    shell.cwd = Some(b"/home/ada".to_vec());
    let scene = Scene {
        caller: Some("p4".to_owned()),
        typing: None,
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: vec![Group {
                id: 1,
                label: "api".to_owned(),
            }],
            tabs: vec![Tab {
                selected: true,
                ..tab(
                    3,
                    Some(1),
                    Some("⌘1"),
                    &pair(Axis::Vertical, 1.0 / 3.0, leaf(1), leaf(2)),
                    &[(1, "p4"), (2, "p5")],
                )
            }],
        }]),
        terminals: vec![row(shell)],
    };
    let expected = "{\"caller\":\"p4\",\"typing\":null,\"windows\":[
{\"id\":\"w1\",\"visible\":true,\"groups\":[{\"id\":\"g1\",\"label\":\"api\"}],\"tabs\":[{\"id\":\"t3\",\"group\":\"g1\",\"keys\":\"⌘1\",\"label\":null,\"title\":null,\"selected\":true,\"zoomed\":null,\"tree\":{\"axis\":\"stacked\",\"ratio\":0.333,\"first\":{\"id\":\"p4\",\"name\":null,\"machine\":null,\"label\":null,\"on_screen\":true,\"floating\":false,\"minimized\":false},\"second\":{\"id\":\"p5\",\"name\":null,\"machine\":null,\"label\":null,\"on_screen\":true,\"floating\":false,\"minimized\":false}},\"cards\":[]}]}
],\"terminals\":[
{\"id\":\"p4\",\"name\":null,\"machine\":null,\"state\":\"running\",\"activity\":\"idle\",\"program\":\"zsh\",\"directory\":\"/home/ada\",\"resume\":null,\"cols\":120,\"rows\":30,\"exit\":null,\"secret\":false,\"label\":null,\"started\":100,\"front_started\":null,\"front_is_own\":true,\"output_at\":160,\"opened_by\":null,\"view\":null,\"status\":null,\"title\":null,\"reply\":null,\"focus_rank\":null,\"placed\":\"tab\",\"window\":\"w1\",\"group\":\"g1\",\"tab\":\"t3\"}
]}
";
    assert_eq!(scene.json(), expected);
    Json::parse(&scene.json());
    // Nothing at all.
    let nothing = Scene {
        caller: None,
        typing: None,
        windows: Some(Vec::new()),
        terminals: Vec::new(),
    };
    assert_eq!(
        nothing.json(),
        "{\"caller\":null,\"typing\":null,\"windows\":[],\"terminals\":[]}\n"
    );
}

/// The hotkey window is marked, and only it: the text says `(hotkey)` after its number and the JSON
/// has a member `"hotkey": true` **after** the ones that were always there, so that every other
/// window — and a reader that knows the old shape — gets the same bytes it always did.
#[test]
fn the_hotkey_window_is_marked_in_the_text_and_the_json_and_no_other_window_is() {
    let scene = |hotkey: bool| Scene {
        caller: None,
        typing: None,
        windows: Some(vec![Window {
            id: 2,
            visible: false,
            hotkey,
            groups: Vec::new(),
            tabs: vec![tab(
                3,
                None,
                None,
                &pair(Axis::Vertical, 0.5, leaf(1), leaf(2)),
                &[(1, "p4"), (2, "p5")],
            )],
        }]),
        terminals: Vec::new(),
    };
    let marked = scene(true);
    let plain = scene(false);
    // The text: after the number, after `(hidden)` when it is also that.
    assert!(
        marked
            .text(NOW)
            .contains("window id:w2 (hidden) (hotkey)\n"),
        "{}",
        marked.text(NOW)
    );
    assert!(!plain.text(NOW).contains("hotkey"), "{}", plain.text(NOW));
    // The JSON: the member is the window's last, and a window that is not it has none; the rest
    // of the bytes are the same.
    let (with, without) = (marked.json(), plain.json());
    assert!(with.contains("],\"hotkey\":true}"), "{with}");
    assert!(!without.contains("hotkey"), "{without}");
    assert_eq!(with.replacen(",\"hotkey\":true", "", 1), without);
    let parsed = Json::parse(&with);
    let keys = parsed.get("windows").items()[0].keys();
    assert_eq!(keys, ["id", "visible", "groups", "tabs", "hotkey"]);
    let parsed = Json::parse(&without);
    assert_eq!(
        parsed.get("windows").items()[0].keys(),
        ["id", "visible", "groups", "tabs"]
    );
}

/// A scene of one tab that holds this server's `p4` and, at a level that sees every machine,
/// the panes of others: an agent's `p9` on `prod`, a terminal nobody numbered there, one with no
/// name at all.
fn seen_by_screen() -> Scene {
    let remote = |machine: &str, name: Option<&str>| Pane::Remote {
        machine: machine.to_owned(),
        name: name.map(str::to_owned),
    };
    let shape = pair(
        Axis::Horizontal,
        0.5,
        leaf(1),
        pair(
            Axis::Vertical,
            0.5,
            leaf(2),
            pair(Axis::Vertical, 0.5, leaf(3), leaf(4)),
        ),
    );
    let tree = Node::of(&shape, &|id| match id {
        1 => terminal("p4"),
        2 => remote("prod", Some("p9")),
        3 => remote("prod", Some("b-0a1b")),
        _ => remote("local", None),
    });
    Scene {
        caller: Some("p4".to_owned()),
        typing: None,
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: Vec::new(),
            tabs: vec![Tab {
                selected: true,
                tree,
                ..tab(3, None, None, &leaf(1), &[(1, "p4")])
            }],
        }]),
        terminals: vec![row(status("p4", "zsh"))],
    }
}

#[test]
fn a_pane_of_another_machine_is_told_by_its_machine_where_the_level_sees_it() {
    let text = seen_by_screen().text(NOW);
    assert!(text.contains("pane id:p4"), "{text}");
    assert!(text.contains("pane id:p9@prod\n"), "{text}");
    assert!(
        text.contains("pane name:\"b-0a1b\" machine:\"prod\"\n"),
        "{text}"
    );
    assert!(text.contains("pane machine:\"local\"\n"), "{text}");
    assert!(!text.contains("another machine"), "{text}");
    let json = seen_by_screen().json();
    let parsed = Json::parse(&json);
    assert!(
        json.contains("\"id\":\"p9@prod\",\"name\":null,\"machine\":\"prod\""),
        "{json}"
    );
    assert!(
        json.contains("\"id\":null,\"name\":\"b-0a1b\",\"machine\":\"prod\""),
        "{json}"
    );
    assert!(
        json.contains("\"id\":null,\"name\":null,\"machine\":\"local\""),
        "{json}"
    );
    // This server's own pane is not told by a machine.
    assert!(
        json.contains("\"id\":\"p4\",\"name\":null,\"machine\":null"),
        "{json}"
    );
    assert_eq!(parsed.get("caller").string(), "p4");
    // A zoom on another machine's pane is told by its address.
    let mut zoomed = seen_by_screen();
    if let Some(windows) = &mut zoomed.windows {
        windows[0].tabs[0].zoomed = Some(Pane::Remote {
            machine: "prod".to_owned(),
            name: Some("p9".to_owned()),
        });
    }
    assert!(
        zoomed.text(NOW).contains("zoomed on p9@prod"),
        "{}",
        zoomed.text(NOW)
    );
}

#[test]
fn a_string_is_escaped_the_way_kablo_escapes_it() {
    let mut out = String::new();
    json_string(&mut out, "a\"b\\c\nd\re\tf\u{1}g\u{7f}é✓");
    assert_eq!(out, "\"a\\\"b\\\\c\\nd\\re\\tf\\u0001g\\u007fé✓\"");
    assert_eq!(Json::parse(&out).string(), "a\"b\\c\nd\re\tf\u{1}g\u{7f}é✓");
    for (ratio, text) in [
        (0.0, "0"),
        (1.0, "1"),
        (0.5, "0.5"),
        (0.25, "0.25"),
        (2.0 / 3.0, "0.667"),
        (7.0, "1"),
        (-1.0, "0"),
    ] {
        let mut out = String::new();
        json_ratio(&mut out, ratio);
        assert_eq!(out, text, "{ratio}");
    }
}

#[test]
fn the_rows_know_who_opened_each_terminal_and_which_wait_for_a_pane() {
    let records = [
        (
            Terminal(7),
            Record {
                opener: Anchor::parse("p4"),
                keep_open: false,
            },
        ),
        (
            Terminal(8),
            Record {
                opener: None,
                keep_open: false,
            },
        ),
    ];
    let rows = rows(
        vec![
            status("p7", "npm"),
            status("p8", "make"),
            status("p9", "zsh"),
            // A terminal a person made with kablo has no number to be found by.
            status("mine", "vim"),
        ],
        &records,
        &|terminal| terminal == Terminal(9),
        &|_| Marks::default(),
    );
    let opened: Vec<_> = rows.iter().map(|row| row.opened_by.as_deref()).collect();
    assert_eq!(opened, [Some("p4"), None, None, None]);
    let waiting: Vec<_> = rows.iter().map(|row| row.waiting).collect();
    assert_eq!(waiting, [false, false, true, false]);
    // And they read in the table.
    let scene = Scene {
        caller: None,
        typing: None,
        windows: Some(Vec::new()),
        terminals: rows,
    };
    let text = scene.text(NOW);
    let line = text
        .lines()
        .find(|line| line.starts_with("p7"))
        .expect("p7");
    assert!(line.contains("p4"), "{line}");
    let line = text
        .lines()
        .find(|line| line.starts_with("p9"))
        .expect("p9");
    assert!(line.contains("waiting"), "{line}");
}

/// A selected tab with `1 | 2` flat (p4, p5) and the cards `cards` over it.
fn floated(cards: Vec<Card>) -> Scene {
    let names = [(1, "p4"), (2, "p5"), (3, "p9"), (4, "p10")];
    Scene {
        caller: None,
        typing: None,
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: Vec::new(),
            tabs: vec![Tab {
                selected: true,
                cards,
                ..tab(
                    3,
                    None,
                    None,
                    &pair(Axis::Horizontal, 0.5, leaf(1), leaf(2)),
                    &names,
                )
            }],
        }]),
        terminals: Vec::new(),
    }
}

fn card_of(shape: &Tree, minimized: bool) -> Card {
    Card {
        tree: tree(shape, &[(1, "p4"), (2, "p5"), (3, "p9"), (4, "p10")]),
        minimized,
    }
}

#[test]
fn a_floating_pane_is_marked_in_the_text_and_a_capsule_is_not_on_screen() {
    let scene = floated(vec![card_of(&leaf(3), false), card_of(&leaf(4), true)]);
    let text = scene.text(NOW);
    let layout = text.split("\n\n").next().expect("the layout");
    assert_eq!(
        layout,
        "window id:w1\n  tab id:t3 (selected)\n    side by side 50/50\n      pane id:p4 (on screen)\n      pane id:p5 (on screen)\n    pane id:p9 (on screen) (floating)\n    pane id:p10 (floating) (minimized)"
    );
}

#[test]
fn a_card_stays_on_screen_over_a_zoom_and_goes_with_its_tab() {
    let mut scene = floated(vec![card_of(&leaf(3), false)]);
    let tab = &mut scene.windows.as_mut().expect("windows")[0].tabs[0];
    tab.zoomed = Some(terminal("p4"));
    let text = scene.text(NOW);
    // The flat pane that is not zoomed is behind the zoom; the card is over it.
    assert!(text.contains("pane id:p5\n"), "{text}");
    assert!(text.contains("pane id:p9 (on screen) (floating)"), "{text}");
    // The tab is not the selected one: nothing of it is on screen.
    let mut scene = floated(vec![card_of(&leaf(3), false)]);
    scene.windows.as_mut().expect("windows")[0].tabs[0].selected = false;
    let text = scene.text(NOW);
    assert!(text.contains("pane id:p9 (floating)\n"), "{text}");
}

#[test]
fn a_card_that_fills_the_tab_is_the_only_thing_of_it_on_screen() {
    // Two cards over two flat panes; the first card's pane is zoomed.
    let mut scene = floated(vec![card_of(&leaf(3), false), card_of(&leaf(4), false)]);
    let tab = &mut scene.windows.as_mut().expect("windows")[0].tabs[0];
    tab.zoomed = Some(terminal("p9"));
    let text = scene.text(NOW);
    assert!(text.contains("zoomed on p9"), "{text}");
    // The flat panes are under it and the other card behind it.
    assert!(text.contains("pane id:p4\n"), "{text}");
    assert!(text.contains("pane id:p5\n"), "{text}");
    assert!(text.contains("pane id:p9 (on screen) (floating)"), "{text}");
    assert!(text.contains("pane id:p10 (floating)\n"), "{text}");
    let parsed = Json::parse(&scene.json());
    let tab = &parsed.get("windows").items()[0].get("tabs").items()[0];
    assert_eq!(tab.get("zoomed").get("id").string(), "p9");
    let cards = tab.get("cards").items();
    assert_eq!(cards[0].get("on_screen"), &Json::Bool(true));
    assert_eq!(cards[1].get("on_screen"), &Json::Bool(false));
    assert_eq!(
        tab.get("tree").get("first").get("on_screen"),
        &Json::Bool(false)
    );
    // Every pane of a split card that fills the tab is on screen.
    let shape = pair(Axis::Vertical, 0.5, leaf(3), leaf(4));
    let mut scene = floated(vec![card_of(&shape, false)]);
    scene.windows.as_mut().expect("windows")[0].tabs[0].zoomed = Some(terminal("p10"));
    let text = scene.text(NOW);
    assert!(text.contains("pane id:p9 (on screen) (floating)"), "{text}");
    assert!(
        text.contains("pane id:p10 (on screen) (floating)"),
        "{text}"
    );
}

#[test]
fn a_card_with_several_panes_marks_each_of_them() {
    let shape = pair(Axis::Vertical, 0.5, leaf(3), leaf(4));
    let text = floated(vec![card_of(&shape, false)]).text(NOW);
    assert!(text.contains("    stacked 50/50\n      pane id:p9 (on screen) (floating)\n      pane id:p10 (on screen) (floating)\n"), "{text}");
}

#[test]
fn the_json_gives_every_pane_the_floating_and_minimized_keys_and_the_cards_a_list() {
    let scene = floated(vec![card_of(&leaf(3), false), card_of(&leaf(4), true)]);
    let parsed = Json::parse(&scene.json());
    let tab = &parsed.get("windows").items()[0].get("tabs").items()[0];
    let cards = tab.get("cards").items();
    assert_eq!(cards.len(), 2);
    for card in cards {
        assert_eq!(
            card.keys(),
            [
                "id",
                "name",
                "machine",
                "label",
                "on_screen",
                "floating",
                "minimized"
            ]
        );
    }
    assert_eq!(cards[0].get("id").string(), "p9");
    assert_eq!(cards[0].get("floating"), &Json::Bool(true));
    assert_eq!(cards[0].get("minimized"), &Json::Bool(false));
    assert_eq!(cards[0].get("on_screen"), &Json::Bool(true));
    assert_eq!(cards[1].get("id").string(), "p10");
    assert_eq!(cards[1].get("floating"), &Json::Bool(true));
    assert_eq!(cards[1].get("minimized"), &Json::Bool(true));
    assert_eq!(cards[1].get("on_screen"), &Json::Bool(false));
    // The flat panes have the same keys, with the flat values.
    let flat = tab.get("tree").get("first");
    assert_eq!(flat.get("floating"), &Json::Bool(false));
    assert_eq!(flat.get("minimized"), &Json::Bool(false));
}

#[test]
fn a_card_of_other_machines_is_told_as_that_and_a_tab_of_only_such_is_one_line() {
    // A card of a pane nothing is told of: the line says there is something, and no more.
    let none = Card {
        tree: Node::Pane(Pane::Elsewhere),
        minimized: false,
    };
    let text = floated(vec![none.clone()]).text(NOW);
    assert!(text.contains("    another machine\n"), "{text}");
    assert!(!text.contains("floating"), "{text}");
    let json = floated(vec![none]).json();
    assert!(json.contains("\"cards\":[{\"elsewhere\":true}]"), "{json}");
    // A tab whose flat area and every card are other machines' is the one line, with no id.
    let mut scene = floated(vec![Card {
        tree: Node::Pane(Pane::Elsewhere),
        minimized: false,
    }]);
    let tab = &mut scene.windows.as_mut().expect("windows")[0].tabs[0];
    tab.tree = Node::Pane(Pane::Elsewhere);
    let text = scene.text(NOW);
    assert!(text.contains("window another machine"), "{text}");
}

#[test]
fn a_card_that_is_a_terminal_of_another_machine_seen_by_the_level_is_marked_too() {
    let remote = Card {
        tree: Node::Pane(Pane::Remote {
            machine: "prod".to_owned(),
            name: Some("p9".to_owned()),
        }),
        minimized: true,
    };
    let scene = floated(vec![remote]);
    let text = scene.text(NOW);
    assert!(
        text.contains("    pane id:p9@prod (floating) (minimized)\n"),
        "{text}"
    );
    let parsed = Json::parse(&scene.json());
    let card = &parsed.get("windows").items()[0].get("tabs").items()[0]
        .get("cards")
        .items()[0];
    assert_eq!(card.get("floating"), &Json::Bool(true));
    assert_eq!(card.get("minimized"), &Json::Bool(true));
    // The level sees another machine's pane but not whether it is on screen: no such key.
    assert!(!card.keys().contains(&"on_screen"), "{card:?}");
}

#[test]
fn a_terminal_in_a_floating_card_is_in_its_tab_like_one_in_the_flat_area() {
    // p4 is flat, p9 floats and p10 is a capsule; each is on a tab of the window, so each row
    // says the tab (a pane in a card was told `list` and no tab).
    let mut scene = floated(vec![card_of(&leaf(3), false), card_of(&leaf(4), true)]);
    scene.terminals = vec![
        row(status("p4", "zsh")),
        row(status("p9", "zsh")),
        row(status("p10", "zsh")),
    ];
    let parsed = Json::parse(&scene.json());
    for id in ["p4", "p9", "p10"] {
        let row = row_of(parsed.get("terminals").items(), id);
        assert_eq!(row.get("placed").string(), "tab", "{id}: {row:?}");
        assert_eq!(row.get("window").string(), "w1", "{id}");
        assert_eq!(row.get("tab").string(), "t3", "{id}");
    }
    let text = scene.text(NOW);
    for id in ["p4", "p9", "p10"] {
        let line = text
            .lines()
            .find(|line| line.starts_with(id) && line.contains("zsh"))
            .unwrap_or_else(|| panic!("{id}: {text}"));
        assert!(line.contains("t3"), "{line}");
    }
    // Another machine's terminal in a card is in the tab as well.
    let mut scene = floated(vec![Card {
        tree: Node::Pane(Pane::Remote {
            machine: "prod".to_owned(),
            name: Some("p9".to_owned()),
        }),
        minimized: false,
    }]);
    let mut remote = row(status("p9", "claude"));
    remote.machine = Some("prod".to_owned());
    scene.terminals = vec![remote];
    let parsed = Json::parse(&scene.json());
    let row = row_of(parsed.get("terminals").items(), "p9@prod");
    assert_eq!(row.get("placed").string(), "tab", "{row:?}");
    assert_eq!(row.get("tab").string(), "t3");
}

/// `scene()` with the marks of its terminals: the view each pane shows and the order the keyboard
/// has been in them.
fn marked(marks: &[(&str, Marks)]) -> Scene {
    let mut scene = scene();
    for (name, mark) in marks {
        if let Some(row) = scene
            .terminals
            .iter_mut()
            .find(|row| row.status.id.as_str() == *name)
        {
            row.marks = mark.clone();
        }
    }
    scene
}

#[test]
fn the_pane_with_the_keyboard_is_focused_and_a_pane_that_shows_a_view_says_so_in_the_table() {
    let scene = marked(&[
        (
            "p7",
            Marks {
                view: Some(ViewKind::Native),
                focus_rank: Some(1),
                ..Marks::default()
            },
        ),
        (
            "p9",
            Marks {
                view: Some(ViewKind::Web),
                focus_rank: Some(2),
                ..Marks::default()
            },
        ),
    ]);
    let text = scene.text(NOW);
    // Only the pane that has the keyboard now is focused, wherever it stands in the layout.
    assert!(
        text.contains("pane id:p7 (on screen) (focused) (view)\n"),
        "{text}"
    );
    assert!(text.contains("pane id:p9 (on screen) (view)\n"), "{text}");
    assert!(!text.contains("p4 (on screen) (focused)"), "{text}");
    assert_eq!(text.matches("(focused)").count(), 1, "{text}");
    // The program says it is a view.
    let table: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("p7 "))
        .collect();
    assert!(table.iter().any(|line| line.contains("(view)")), "{text}");

    let parsed = Json::parse(&scene.json());
    let rows = parsed.get("terminals").items();
    let row = |name: &str| {
        rows.iter()
            .find(|row| row.get("id") == &Json::String(name.to_owned()))
            .unwrap_or_else(|| panic!("no {name}: {rows:?}"))
    };
    assert_eq!(row("p7").get("view"), &Json::String("native".to_owned()));
    assert_eq!(row("p7").get("focus_rank"), &Json::Number(1.0));
    assert_eq!(row("p9").get("view"), &Json::String("web".to_owned()));
    assert_eq!(row("p9").get("focus_rank"), &Json::Number(2.0));
    // A pane that shows no view and has not had the keyboard says neither.
    assert_eq!(row("p4").get("view"), &Json::Null);
    assert_eq!(row("p4").get("focus_rank"), &Json::Null);
}

#[test]
fn no_pane_is_focused_while_none_has_had_the_keyboard() {
    let text = scene().text(NOW);
    assert!(!text.contains("(focused)"), "{text}");
    assert!(!text.contains("(view)"), "{text}");
}

// ─── What the program says of itself, and the other machines' rows ──────────

fn row_of<'a>(rows: &'a [Json], id: &str) -> &'a Json {
    rows.iter()
        .find(|row| row.get("id") == &Json::String(id.to_owned()))
        .unwrap_or_else(|| panic!("no {id}: {rows:?}"))
}

#[test]
fn the_status_of_a_terminal_is_its_records_and_not_known_is_not_nothing() {
    let mut scene = scene();
    scene.terminals.iter_mut().for_each(|row| {
        if row.status.id.as_str() == "p7" {
            row.marks.reply = Some("Added a limiter and 12 tests.".to_owned());
        }
    });
    let parsed = Json::parse(&scene.json());
    let rows = parsed.get("terminals").items();

    // The program that reports: every record, by the protocol's names, and `since`.
    let htop = row_of(rows, "p7");
    let records = htop.get("status").items();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0].keys(),
        [
            "state",
            "kind",
            "progress",
            "app",
            "effective_app",
            "id",
            "title",
            "msg",
            "updated_at",
            "since",
            "owner"
        ]
    );
    assert_eq!(records[0].get("state"), &Json::String("working".to_owned()));
    assert_eq!(records[0].get("kind"), &Json::String("task".to_owned()));
    assert_eq!(records[0].get("progress"), &Json::Number(40.0));
    assert_eq!(
        records[0].get("app"),
        &Json::String("claude-code".to_owned())
    );
    assert_eq!(
        records[0].get("id"),
        &Json::String(String::new()),
        "the root's id is empty"
    );
    assert_eq!(records[0].get("since"), &Json::Number((NOW - 125) as f64));
    assert_eq!(
        records[0].get("updated_at"),
        &Json::Number((NOW - 120) as f64)
    );
    assert_eq!(records[0].get("msg"), &Json::Null);
    assert_eq!(records[1].get("id"), &Json::String("lint".to_owned()));
    assert_eq!(htop.get("title"), &Json::String("htop - ada".to_owned()));
    assert_eq!(
        htop.get("reply"),
        &Json::String("Added a limiter and 12 tests.".to_owned())
    );

    // A record of a program in front, with the question it asks and who reported it.
    let dev = row_of(rows, "p30");
    let asking = &dev.get("status").items()[0];
    assert_eq!(asking.get("state"), &Json::String("blocked".to_owned()));
    assert_eq!(
        asking.get("msg"),
        &Json::String("Allow `rm -rf build`?".to_owned())
    );
    assert_eq!(asking.get("owner"), &Json::String("node".to_owned()));

    // The relay knows and there are none: an empty list. It does not know: `null`.
    assert_eq!(row_of(rows, "p4").get("status"), &Json::Array(Vec::new()));
    assert_eq!(row_of(rows, "p4").get("title"), &Json::Null);
    assert_eq!(row_of(rows, "p4").get("reply"), &Json::Null);
    assert_eq!(row_of(rows, "p9").get("status"), &Json::Null);
    assert_eq!(row_of(rows, "p15").get("status"), &Json::Null);

    // The table says the state of the program's own record, `-` where there is none and
    // `unknown` where the server cannot say.
    let text = scene.text(NOW);
    let cells = |id: &str| -> Vec<String> {
        text.lines()
            .find(|line| line.starts_with(&format!("{id} ")))
            .unwrap_or_else(|| panic!("no {id}: {text}"))
            .split("  ")
            .filter(|cell| !cell.trim().is_empty())
            .map(|cell| cell.trim().to_owned())
            .collect()
    };
    assert!(cells("p7").contains(&"working".to_owned()), "{text}");
    assert!(cells("p30").contains(&"blocked".to_owned()), "{text}");
    assert!(cells("p9").contains(&"unknown".to_owned()), "{text}");
    assert!(!cells("p4").contains(&"unknown".to_owned()), "{text}");
}

#[test]
fn a_record_from_the_server_cannot_move_the_readers_terminal() {
    let mut hostile = status("p1", "zsh");
    let mut record = StatusRecord::new("", "working\u{1b}]0;x\u{7}");
    record.msg = Some("Allow \u{1b}[2J?".to_owned());
    hostile.activity = Some(said(Some(vec![record]), Some("a\u{1b}b")));
    let scene = Scene {
        caller: None,
        typing: None,
        windows: None,
        terminals: vec![row(hostile)],
    };
    let text = scene.text(NOW);
    assert!(
        text.chars().all(|c| c == '\n' || !c.is_control()),
        "{text:?}"
    );
    let json = scene.json();
    assert!(
        json.chars().all(|c| c == '\n' || !c.is_control()),
        "{json:?}"
    );
    Json::parse(&json);
}

/// A tab with this server's `p4` and `p5` and the panes of `rasp` and of this computer.
fn with_other_machines(listed: bool) -> Scene {
    let remote = |machine: &str, name: &str| Pane::Remote {
        machine: machine.to_owned(),
        name: Some(name.to_owned()),
    };
    let shape = pair(
        Axis::Horizontal,
        0.5,
        leaf(1),
        pair(Axis::Vertical, 0.5, leaf(2), leaf(3)),
    );
    let tree = Node::of(&shape, &|id| match id {
        1 => terminal("p4"),
        2 => remote("rasp", "p1"),
        _ => remote("local", "p3"),
    });
    let mut rasp = status("p1", "claude");
    rasp.cwd = Some(b"/srv/api".to_vec());
    rasp.activity = Some(said(Some(vec![record("", "blocked", NOW - 10)]), None));
    let mut other = status("p1", "zsh");
    other.activity = Some(said(Some(Vec::new()), None));
    let mut here = status("p3", "vim");
    here.activity = Some(said(None, None));
    let mut terminals = vec![row(status("p4", "zsh"))];
    if listed {
        let marks = |_: &str| Marks::default();
        terminals.extend(machine_rows(
            "rasp",
            vec![rasp, status("b-0a1b", "make")],
            &marks,
        ));
        terminals.extend(machine_rows("prod", vec![other], &marks));
        terminals.extend(machine_rows("local", vec![here], &marks));
    }
    Scene {
        caller: Some("p4".to_owned()),
        typing: None,
        windows: Some(vec![Window {
            id: 1,
            visible: true,
            hotkey: false,
            groups: Vec::new(),
            tabs: vec![Tab {
                selected: true,
                tree,
                ..tab(3, None, None, &leaf(1), &[(1, "p4")])
            }],
        }]),
        terminals,
    }
}

#[test]
fn a_level_that_reaches_other_machines_has_a_full_row_for_each_of_their_terminals() {
    let scene = with_other_machines(true);
    let text = scene.text(NOW);
    let table = text.split("\n\n").last().expect("the table");
    let lines: Vec<&str> = table.lines().collect();
    // This server's first, then each machine by its name, each in the order of its numbers; a pane
    // that is on screen has its tab.
    let ids: Vec<&str> = lines
        .iter()
        .skip(1)
        .map(|line| line.split("  ").next().expect("a cell"))
        .collect();
    assert_eq!(
        ids,
        [
            "p4",
            "p3@local",
            "p1@prod",
            "p1@rasp",
            "name:\"b-0a1b\" machine:\"rasp\""
        ],
        "{table}"
    );
    let rasp = lines
        .iter()
        .find(|line| line.starts_with("p1@rasp"))
        .expect("p1@rasp");
    for cell in ["t3", "claude", "blocked", "/srv/api"] {
        assert!(rasp.contains(cell), "{rasp}");
    }
    let prod = lines
        .iter()
        .find(|line| line.starts_with("p1@prod"))
        .expect("p1@prod");
    assert!(
        prod.contains("none"),
        "a terminal in no pane here is in no tab: {prod}"
    );
    // The tree's lines say what they said, and the terminal of the same number on this server is
    // not mistaken for the other's.
    assert!(text.contains("pane id:p1@rasp\n"), "{text}");
    assert!(!text.contains("pane id:p1 "), "{text}");

    let parsed = Json::parse(&scene.json());
    let rows = parsed.get("terminals").items();
    assert_eq!(rows.len(), 5);
    let rasp = row_of(rows, "p1@rasp");
    assert_eq!(rasp.get("machine"), &Json::String("rasp".to_owned()));
    assert_eq!(rasp.get("program"), &Json::String("claude".to_owned()));
    assert_eq!(rasp.get("directory"), &Json::String("/srv/api".to_owned()));
    assert_eq!(rasp.get("placed"), &Json::String("tab".to_owned()));
    assert_eq!(rasp.get("tab"), &Json::String("t3".to_owned()));
    assert_eq!(
        rasp.get("status").items()[0].get("state"),
        &Json::String("blocked".to_owned())
    );
    assert_eq!(
        row_of(rows, "p1@prod").get("status"),
        &Json::Array(Vec::new())
    );
    assert_eq!(row_of(rows, "p3@local").get("status"), &Json::Null);
    let numbered = rows
        .iter()
        .find(|row| row.get("name") == &Json::String("b-0a1b".to_owned()))
        .expect("the named one");
    assert_eq!(numbered.get("id"), &Json::Null);
    assert_eq!(numbered.get("machine"), &Json::String("rasp".to_owned()));
    // This server's own row is as it was: no machine.
    assert_eq!(row_of(rows, "p4").get("machine"), &Json::Null);
}

#[test]
fn a_level_that_does_not_reach_them_says_the_address_and_no_row() {
    let scene = with_other_machines(false);
    let text = scene.text(NOW);
    assert!(text.contains("pane id:p1@rasp\n"), "{text}");
    assert!(text.contains("pane id:p3@local\n"), "{text}");
    let table = text.split("\n\n").last().expect("the table");
    assert_eq!(table.lines().count(), 2, "{table}");
    assert!(!table.contains('@'), "{table}");
    let parsed = Json::parse(&scene.json());
    assert_eq!(parsed.get("terminals").items().len(), 1);
}
