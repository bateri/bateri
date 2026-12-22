//! `bateri events`: what changes in bateri, one line each.
//!
//! An event is the **difference of two scenes**: the one `bateri ls` builds ([`Scene`]), taken
//! again when something it says may have changed. The first line of the stream is the scene
//! itself ([`scene_line`]), and every later line says what moved since the line before, so
//! nothing that happens between an `ls` and the stream's start is lost, and what a level may see
//! in `ls` is what it may see here: the scenes are built the same way, at the level read again at
//! each take.
//!
//! The scene is read as **parts** ([`State`]): the windows, the groups and tabs, the layout of
//! each tab, the terminals with their keys, the records each program keeps, where each terminal's
//! pane is. An event says one part by its name (`tab_changed`, `directory_changed`,
//! `program_status_changed`) and carries what that part is now, whole, so that a reader that
//! has the first scene and applies the events has the second one ([`diff`]; the test applies them
//! to random scenes). Said where a part is carried:
//!
//! - `…_opened`/`…_closed`/`…_changed` are a part appearing, going and changing; `terminal_started`
//!   carries every key of the row. A terminal that disappears from the list is `terminal_ended`
//!   with `gone: true`.
//! - **What is not an event.** `output_at` (it changes at every read), `activity` (what it says
//!   is the commands' beginning and end, `command_started` and `command_ended`), `focus_rank` and
//!   `typing` (the pane that has the keyboard is `focus_changed`), a tab's `keys` (the key
//!   window's), `caller`, and the order the tabs and windows are listed in (what is told is which
//!   there are and what each says).
//! - **A pane** is told by where its terminal stands (`pane_placed`, with the window, group and
//!   tab, whether it is on screen, floating or a capsule) and by `pane_closed` when it has none
//!   (the terminal is waiting, in the list, or gone). A terminal whose pane is in a floating card
//!   is placed in its tab as `ls` says it (`placed` `tab`, the window, group and tab named) and
//!   `floating` true. A window whose selected tab is one this level cannot see says
//!   `tab_selected` with no tab.
//! - **What counts.** The bell, the notifications and the commands that ended are counters the
//!   server keeps: the first reading of one is where it starts from, and only an increase after it
//!   is an event (`bell`, `notification`, `command_ended`, with how many there were in between,
//!   and the last notification's words). A relay that does not say them, or says them from
//!   nothing again (it was taken over), makes no event.
//! - **Not known is not none.** A terminal's records are `null` where the server does not say
//!   (`terminal_started` carries them as `status`, as `ls` does); the records it says after that are
//!   the program's changes (`program_status_changed` for each), and when it says there are none
//!   (`program_status_cleared`) that is news too. A terminal that stops being known says nothing:
//!   the reader keeps what it was told, and the next report corrects it ([`Stream::moved_events`]).
//!
//! The last line of a stream the app ends is `closed` with a `reason` ([`Stream::farewell`]): the
//! reader was too slow, or the commands of its server were turned off.
//!
//! Every line is one JSON object (`type`, `at` in seconds of the Unix epoch, and the part's keys;
//! a terminal's events say it by `pane` — `p7`, `p1@rasp` — or by `name` and `machine` when it
//! has no number) or, as text, one line a person can read.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use kablo_proto::v1::{Exit, StatusRecord};

use super::Terminal;
use super::listing::{
    Card, Layer, Node, Pane, Row, Scene, Tab, group_of, json_id, json_number, json_optional,
    json_pane_name, json_ratio, json_remote_name, json_string, named, printable, records_of,
    state_name,
};
use super::message::Format;
use crate::ids::Kind as IdKind;

// ─── The scene, read as parts ────────────────────────────────────────────

/// What a part says: each key with its value as JSON text, so that two readings of a part are
/// equal when their texts are, and an event carries them as they are.
pub type Fields = BTreeMap<&'static str, String>;

/// A key of a line with its value as JSON text.
pub type Part = (&'static str, String);

/// A terminal as the scene names it: the machine it is on (`None` for the server's own) and its
/// name there.
pub type Key = (Option<String>, String);

/// The counters a program's terminal keeps, as the server last said them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counters {
    bells: u64,
    notices: u64,
    notice: Option<(Option<String>, String)>,
    ended: u64,
    exit: Option<i32>,
    running: bool,
}

/// A scene in the parts the events say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// By number: `visible`, `hotkey`.
    pub windows: BTreeMap<u64, Fields>,
    /// By window and number: `label`.
    pub groups: BTreeMap<(u64, u64), Fields>,
    /// By number: `window`, `group`, `label`, `title`, `zoomed`.
    pub tabs: BTreeMap<u64, Fields>,
    /// By tab: `tree`, `cards`.
    pub layouts: BTreeMap<u64, Fields>,
    /// The tab that is selected in each window: `None` when it is one this level does not see.
    pub selected: BTreeMap<u64, Option<u64>>,
    /// By terminal: what its row says.
    pub terminals: BTreeMap<Key, Fields>,
    /// By terminal and the record's id: what the record says. `None` for a terminal whose
    /// records the server cannot say.
    pub records: BTreeMap<Key, Option<BTreeMap<String, Fields>>>,
    /// By terminal: where its pane is.
    pub placements: BTreeMap<Key, Fields>,
    /// By terminal: what its counters said.
    pub counters: BTreeMap<Key, Counters>,
    /// The terminal the user is typing in, when it is one of the server's.
    pub focus: Option<String>,
}

fn js(text: &str) -> String {
    let mut out = String::new();
    json_string(&mut out, text);
    out
}

fn jo(text: Option<&str>) -> String {
    let mut out = String::new();
    json_optional(&mut out, text);
    out
}

fn jn(number: Option<u64>) -> String {
    let mut out = String::new();
    json_number(&mut out, number);
    out
}

fn jb(flag: bool) -> String {
    flag.to_string()
}

fn jid(id: Option<(IdKind, u64)>) -> String {
    let mut out = String::new();
    json_id(&mut out, id);
    out
}

fn exit_json(exit: Option<Exit>) -> String {
    match exit {
        None => "null".to_owned(),
        Some(Exit::Code(code)) => format!("{{\"code\":{code}}}"),
        Some(Exit::Signal(signal)) => format!("{{\"signal\":{signal}}}"),
    }
}

fn fields(pairs: &[(&'static str, String)]) -> Fields {
    pairs.iter().cloned().collect()
}

fn pane_json(pane: &Pane) -> String {
    let mut out = String::from("{");
    match pane {
        Pane::Terminal(name) => json_pane_name(&mut out, name),
        Pane::Remote { machine, name } => json_remote_name(&mut out, machine, name.as_deref()),
        Pane::Elsewhere => out.push_str("\"elsewhere\":true"),
    }
    out.push('}');
    out
}

fn node_json(node: &Node) -> String {
    match node {
        Node::Pane(pane) => pane_json(pane),
        Node::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let mut out = String::from("{\"axis\":");
            json_string(
                &mut out,
                match axis {
                    crate::split::Axis::Horizontal => "side_by_side",
                    crate::split::Axis::Vertical => "stacked",
                },
            );
            out.push_str(",\"ratio\":");
            json_ratio(&mut out, *ratio);
            let _ = write!(
                out,
                ",\"first\":{},\"second\":{}}}",
                node_json(first),
                node_json(second)
            );
            out
        }
    }
}

fn cards_json(cards: &[Card]) -> String {
    let mut out = String::from("[");
    for (i, card) in cards.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"minimized\":{},\"tree\":{}}}",
            card.minimized,
            node_json(&card.tree.folded())
        );
    }
    out.push(']');
    out
}

/// The panes of a tree, in order.
fn leaves<'a>(node: &'a Node, into: &mut Vec<&'a Pane>) {
    match node {
        Node::Pane(pane) => into.push(pane),
        Node::Split { first, second, .. } => {
            leaves(first, into);
            leaves(second, into);
        }
    }
}

/// How a terminal's pane stands in its tab, where the scene finds it.
#[derive(Clone, Copy, Default)]
struct Standing {
    on_screen: bool,
    layer: Layer,
}

/// The standing of every terminal a window holds, by the key that names it.
fn standings(scene: &Scene) -> BTreeMap<Key, Standing> {
    let mut found = BTreeMap::new();
    for window in scene.windows.iter().flatten() {
        for tab in window.tabs.iter().filter(|tab| !tab.elsewhere()) {
            let visible = window.visible && tab.selected;
            let folded = tab.tree.folded();
            let mut flat = Vec::new();
            leaves(&folded, &mut flat);
            for pane in flat {
                match pane {
                    Pane::Terminal(name) => {
                        let on_screen = visible
                            && tab
                                .zoomed
                                .as_ref()
                                .is_none_or(|zoomed| *zoomed == Pane::Terminal(name.clone()));
                        found.entry((None, name.clone())).or_insert(Standing {
                            on_screen,
                            layer: Layer::FLAT,
                        });
                    }
                    Pane::Remote {
                        machine,
                        name: Some(name),
                    } => {
                        found
                            .entry((Some(machine.clone()), name.clone()))
                            .or_insert(Standing {
                                on_screen: false,
                                layer: Layer::FLAT,
                            });
                    }
                    _ => {}
                }
            }
            for (c, card) in tab.cards.iter().enumerate() {
                let layer = Layer::of(card);
                let folded = card.tree.folded();
                let mut inside = Vec::new();
                leaves(&folded, &mut inside);
                for pane in inside {
                    let (key, on_screen) = match pane {
                        Pane::Terminal(name) => (
                            (None, name.clone()),
                            visible && tab.card_in_view(c) && !card.minimized,
                        ),
                        Pane::Remote {
                            machine,
                            name: Some(name),
                        } => ((Some(machine.clone()), name.clone()), false),
                        _ => continue,
                    };
                    found.entry(key).or_insert(Standing { on_screen, layer });
                }
            }
        }
    }
    found
}

/// The keys of a record besides its `id`, in the order a line says them.
const RECORD_KEYS: &[&str] = &[
    "state",
    "kind",
    "progress",
    "app",
    "effective_app",
    "title",
    "msg",
    "updated_at",
    "since",
    "owner",
];

/// What `ls` says in `status`: `null` when the records are not known, else the list.
fn status_json(records: Option<&BTreeMap<String, Fields>>) -> String {
    let Some(records) = records else {
        return "null".to_owned();
    };
    let mut out = String::from("[");
    for (i, (id, record)) in records.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{}", js(id));
        for key in RECORD_KEYS {
            if let Some(value) = record.get(key) {
                let _ = write!(out, ",\"{key}\":{value}");
            }
        }
        out.push('}');
    }
    out.push(']');
    out
}

fn record_fields(record: &StatusRecord) -> Fields {
    fields(&[
        ("state", js(&record.state)),
        ("kind", jo(record.kind.as_deref())),
        ("progress", jn(record.progress.map(u64::from))),
        ("app", jo(record.app.as_deref())),
        ("effective_app", jo(record.effective_app.as_deref())),
        ("title", jo(record.title.as_deref())),
        ("msg", jo(record.msg.as_deref())),
        ("updated_at", jn(record.updated_at)),
        ("since", jn(record.since)),
        (
            "owner",
            jo(record
                .owner
                .as_deref()
                .map(String::from_utf8_lossy)
                .as_deref()),
        ),
    ])
}

impl State {
    /// The parts of `scene`.
    pub fn of(scene: &Scene) -> State {
        let mut state = State {
            focus: scene.typing.clone(),
            ..State::default()
        };
        for window in scene.windows.iter().flatten() {
            if window.tabs.iter().all(Tab::elsewhere) {
                continue;
            }
            state.windows.insert(
                window.id,
                fields(&[
                    ("visible", jb(window.visible)),
                    ("hotkey", jb(window.hotkey)),
                ]),
            );
            for group in &window.groups {
                let seen = window
                    .tabs
                    .iter()
                    .any(|tab| tab.group == Some(group.id) && !tab.elsewhere());
                if seen {
                    state.groups.insert(
                        (window.id, group.id),
                        fields(&[("label", js(&printable(&group.label)))]),
                    );
                }
            }
            for tab in window.tabs.iter().filter(|tab| !tab.elsewhere()) {
                state.tabs.insert(
                    tab.id,
                    fields(&[
                        ("window", jid(Some((IdKind::Window, window.id)))),
                        (
                            "group",
                            jid(group_of(window, tab).map(|group| (IdKind::Group, group.id))),
                        ),
                        ("label", jo(tab.label.as_deref())),
                        ("title", jo(tab.title.as_deref())),
                        (
                            "zoomed",
                            tab.zoomed
                                .as_ref()
                                .map_or_else(|| "null".to_owned(), pane_json),
                        ),
                    ]),
                );
                state.layouts.insert(
                    tab.id,
                    fields(&[
                        ("tree", node_json(&tab.tree.folded())),
                        ("cards", cards_json(&tab.cards)),
                    ]),
                );
                if tab.selected {
                    state.selected.insert(window.id, Some(tab.id));
                }
            }
            // The tab that is shown is one `ls` says `elsewhere` of: a window that has no tab to
            // name for it.
            if window
                .tabs
                .iter()
                .any(|tab| tab.selected && tab.elsewhere())
            {
                state.selected.insert(window.id, None);
            }
        }
        let standing = standings(scene);
        for row in &scene.terminals {
            state.add_row(scene, row, &standing);
        }
        state
    }

    fn add_row(&mut self, scene: &Scene, row: &Row, standing: &BTreeMap<Key, Standing>) {
        let status = &row.status;
        let key: Key = (row.machine.clone(), status.id.as_str().to_owned());
        let activity = status.activity.as_ref();
        self.terminals.insert(
            key.clone(),
            fields(&[
                ("state", js(&state_name(status.state))),
                ("exit", exit_json(status.exit)),
                ("started", jn(status.started)),
                (
                    "program",
                    jo(status
                        .program
                        .as_deref()
                        .map(String::from_utf8_lossy)
                        .as_deref()),
                ),
                ("front_started", jn(status.front_started)),
                (
                    "front_is_own",
                    status.front_is_own.map_or_else(|| "null".to_owned(), jb),
                ),
                (
                    "directory",
                    jo(status
                        .cwd
                        .as_deref()
                        .map(String::from_utf8_lossy)
                        .as_deref()),
                ),
                (
                    "resume",
                    jo(status
                        .resume
                        .as_deref()
                        .map(String::from_utf8_lossy)
                        .as_deref()),
                ),
                ("cols", status.size.cols.to_string()),
                ("rows", status.size.rows.to_string()),
                ("label", jo(status.label.as_deref())),
                ("secret", jb(status.secret)),
                ("title", jo(activity.and_then(|said| said.title.as_deref()))),
                ("reply", jo(row.marks.reply.as_deref())),
                (
                    "view",
                    jo(row.marks.view.map(super::listing::ViewKind::word)),
                ),
            ]),
        );
        self.records.insert(
            key.clone(),
            records_of(status).map(|records| {
                records
                    .iter()
                    .map(|record| (record.id.clone(), record_fields(record)))
                    .collect()
            }),
        );
        let place = scene.place_of(row);
        let (placed, at) = match place {
            Some(at) => ("tab", Some(at)),
            None if row.waiting => ("waiting", None),
            None if scene.windows.is_none() => ("unknown", None),
            None => ("list", None),
        };
        let held = standing.get(&key).copied().unwrap_or_default();
        self.placements.insert(
            key.clone(),
            fields(&[
                ("placed", js(placed)),
                (
                    "window",
                    jid(at.map(|(window, _)| (IdKind::Window, window.id))),
                ),
                (
                    "group",
                    jid(at
                        .and_then(|(window, tab)| group_of(window, tab))
                        .map(|group| (IdKind::Group, group.id))),
                ),
                ("tab", jid(at.map(|(_, tab)| (IdKind::Tab, tab.id)))),
                ("on_screen", jb(held.on_screen)),
                ("floating", jb(held.layer.floating)),
                ("minimized", jb(held.layer.minimized)),
                ("opened_by", jo(row.opened_by.as_deref())),
            ]),
        );
        if let Some(said) = activity {
            self.counters.insert(
                key,
                Counters {
                    bells: said.bells,
                    notices: said.notices,
                    notice: said
                        .notice
                        .as_ref()
                        .map(|notice| (notice.title.clone(), notice.body.clone())),
                    ended: said.ended,
                    exit: said.exit,
                    running: said.command_running,
                },
            );
        }
    }
}

// ─── The events ──────────────────────────────────────────────────────────

/// One thing that changed: its kind, what it is about, and what the part is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    kind: &'static str,
    /// What it is about, for a person: `w1`, `t3`, `p7`, `p1@rasp`, `name:"b-1"`.
    subject: String,
    /// The keys that say which part, as JSON text.
    key: Vec<(&'static str, String)>,
    /// What the part says now.
    fields: Vec<(&'static str, String)>,
}

impl Event {
    /// The kind: `tab_changed`, `bell`, `program_status_changed`…
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// The keys that say which part, and what it says now, as JSON text.
    pub fn parts(&self) -> (&[Part], &[Part]) {
        (&self.key, &self.fields)
    }

    /// The line `--json` writes: one object, `type` and `at` first.
    pub fn json(&self, at: u64) -> String {
        let mut out = String::from("{\"type\":");
        json_string(&mut out, self.kind);
        let _ = write!(out, ",\"at\":{at}");
        for (key, value) in self.key.iter().chain(&self.fields) {
            let _ = write!(out, ",\"{key}\":{value}");
        }
        out.push_str("}\n");
        out
    }

    /// The line a person reads: the kind, what it is about, and what the part says now. A value is
    /// told as JSON tells it unless it is a word.
    pub fn text(&self) -> String {
        let mut out = format!("{} {}", self.kind, self.subject);
        for (key, value) in &self.fields {
            let word = value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .filter(|inner| {
                    !inner.is_empty()
                        && inner
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "-_./@:".contains(c))
                })
                .unwrap_or(value);
            let _ = write!(out, " {key}={word}");
        }
        out.push('\n');
        out
    }
}

/// The stream's first line: the scene, as `ls --json` tells it, in one line, with its `type` and
/// `at`.
pub fn scene_line(scene: &Scene, at: u64) -> String {
    let body = scene.json().replace('\n', "");
    let rest = body.strip_prefix('{').unwrap_or(&body);
    format!("{{\"type\":\"scene\",\"at\":{at},{rest}\n")
}

/// The address of a terminal in a line a person reads, and the keys that say it in JSON.
fn terminal_key(key: &Key) -> (String, Vec<(&'static str, String)>) {
    let (machine, name) = key;
    let pane = Terminal::parse(name).map(|pane| match machine {
        Some(machine) => format!("{pane}@{}", printable(machine)),
        None => pane.to_string(),
    });
    let subject = match (&pane, machine) {
        (Some(pane), _) => pane.clone(),
        (None, Some(machine)) => format!("name:{} machine:{}", js(name), js(machine)),
        (None, None) => format!("name:{}", js(name)),
    };
    let keys = vec![
        ("pane", jo(pane.as_deref())),
        ("name", jo(pane.is_none().then_some(name.as_str()))),
        ("machine", jo(machine.as_deref())),
    ];
    (subject, keys)
}

fn event(
    kind: &'static str,
    subject: String,
    key: Vec<(&'static str, String)>,
    fields: Vec<(&'static str, String)>,
) -> Event {
    Event {
        kind,
        subject,
        key,
        fields,
    }
}

/// The values of `names` in `of`.
fn pick(of: &Fields, names: &[&'static str]) -> Vec<(&'static str, String)> {
    names
        .iter()
        .filter_map(|name| of.get(name).map(|value| (*name, value.clone())))
        .collect()
}

fn same(a: &Fields, b: &Fields, names: &[&'static str]) -> bool {
    names.iter().all(|name| a.get(name) == b.get(name))
}

/// The kinds a terminal's row is told in, each with the keys it carries.
const TERMINAL_PARTS: [(&str, &[&str]); 9] = [
    (
        "program_changed",
        &["program", "front_started", "front_is_own"],
    ),
    ("size_changed", &["cols", "rows"]),
    ("directory_changed", &["directory"]),
    ("resume_changed", &["resume"]),
    ("label_changed", &["label"]),
    ("secret_changed", &["secret"]),
    ("title_changed", &["title"]),
    ("reply_changed", &["reply"]),
    ("view_changed", &["view"]),
];

/// What a terminal does that is not a key of the row: the state and how it ended.
const LIFE: &[&str] = &["state", "exit", "started"];

/// Every key of a row, in the order a reader takes them.
const ROW_KEYS: &[&str] = &[
    "state",
    "exit",
    "started",
    "program",
    "front_started",
    "front_is_own",
    "directory",
    "resume",
    "cols",
    "rows",
    "label",
    "secret",
    "title",
    "reply",
    "view",
];

const PLACEMENT: &[&str] = &[
    "placed",
    "window",
    "group",
    "tab",
    "on_screen",
    "floating",
    "minimized",
    "opened_by",
];

/// Where the terminal is that no pane shows and the list has: what a reader takes it to be until
/// it is told another.
fn nowhere() -> Fields {
    fields(&[
        ("placed", js("list")),
        ("window", "null".to_owned()),
        ("group", "null".to_owned()),
        ("tab", "null".to_owned()),
        ("on_screen", jb(false)),
        ("floating", jb(false)),
        ("minimized", jb(false)),
        ("opened_by", "null".to_owned()),
    ])
}

/// Whether a placement is of a terminal that has a pane: one in a tab's flat area, or one of a card
/// (`ls` says `tab` of both).
fn holds_pane(placement: &Fields) -> bool {
    placement.get("placed").map(String::as_str) == Some("\"tab\"")
}

fn kind_word(kind: &'static str, fresh: bool, gone: bool) -> &'static str {
    // The kinds the three ways of a part are told in.
    match (kind, fresh, gone) {
        ("window", true, _) => "window_opened",
        ("window", _, true) => "window_closed",
        ("window", ..) => "window_changed",
        ("group", true, _) => "group_opened",
        ("group", _, true) => "group_closed",
        ("group", ..) => "group_changed",
        ("tab", true, _) => "tab_opened",
        ("tab", _, true) => "tab_closed",
        _ => "tab_changed",
    }
}

/// What changed from `old` to `new`, in the order a reader can apply it: what holds others first
/// (a window, a group, a tab), then the terminals, then what goes.
pub fn diff(old: &Scene, new: &Scene) -> Vec<Event> {
    diff_states(&State::of(old), &State::of(new))
}

/// [`diff`] of two scenes already read as parts.
pub fn diff_states(old: &State, new: &State) -> Vec<Event> {
    let mut events = Vec::new();
    // Windows, groups and tabs that are there now.
    for (id, now) in &new.windows {
        let before = old.windows.get(id);
        if before != Some(now) {
            let name = named(IdKind::Window, *id);
            events.push(event(
                kind_word("window", before.is_none(), false),
                name.clone(),
                vec![("window", js(&name))],
                pick(now, &["visible", "hotkey"]),
            ));
        }
    }
    for ((window, id), now) in &new.groups {
        let before = old.groups.get(&(*window, *id));
        if before != Some(now) {
            let name = named(IdKind::Group, *id);
            events.push(event(
                kind_word("group", before.is_none(), false),
                name.clone(),
                vec![
                    ("window", js(&named(IdKind::Window, *window))),
                    ("group", js(&name)),
                ],
                pick(now, &["label"]),
            ));
        }
    }
    for (id, now) in &new.tabs {
        let before = old.tabs.get(id);
        if before != Some(now) {
            let name = named(IdKind::Tab, *id);
            events.push(event(
                kind_word("tab", before.is_none(), false),
                name.clone(),
                vec![("tab", js(&name))],
                pick(now, &["window", "group", "label", "title", "zoomed"]),
            ));
        }
    }
    for (id, now) in &new.layouts {
        if old.layouts.get(id) != Some(now) {
            let name = named(IdKind::Tab, *id);
            events.push(event(
                "layout_changed",
                name.clone(),
                vec![("tab", js(&name))],
                pick(now, &["tree", "cards"]),
            ));
        }
    }
    for (window, tab) in &new.selected {
        if old.selected.get(window) != Some(tab) {
            let name = tab.map(|tab| named(IdKind::Tab, tab));
            events.push(event(
                "tab_selected",
                name.clone().unwrap_or_else(|| "-".to_owned()),
                vec![("tab", jo(name.as_deref()))],
                vec![("window", js(&named(IdKind::Window, *window)))],
            ));
        }
    }
    // Terminals.
    for (key, now) in &new.terminals {
        let (subject, keys) = terminal_key(key);
        let before = old.terminals.get(key);
        match before {
            None => {
                // The row as `ls` has it, and what the program says (`null` is not known, `[]` is
                // known to be nothing); each record is told after it, as the others are.
                let mut fields = pick(now, ROW_KEYS);
                let said = new.records.get(key).and_then(Option::as_ref);
                fields.push(("status", status_json(said)));
                events.push(event(
                    "terminal_started",
                    subject.clone(),
                    keys.clone(),
                    fields,
                ));
            }
            Some(before) => {
                if !same(before, now, LIFE) {
                    let kind = if now.get("state").map(String::as_str) == Some("\"ended\"") {
                        "terminal_ended"
                    } else {
                        "terminal_changed"
                    };
                    events.push(event(kind, subject.clone(), keys.clone(), pick(now, LIFE)));
                }
                for (kind, names) in TERMINAL_PARTS {
                    if !same(before, now, names) {
                        events.push(event(kind, subject.clone(), keys.clone(), pick(now, names)));
                    }
                }
            }
        }
        record_events(
            old,
            new,
            key,
            before.is_some(),
            &subject,
            &keys,
            &mut events,
        );
        counter_events(old, new, key, &subject, &keys, &mut events);
    }
    // Where each terminal's pane is: a terminal that no pane shows and is where `ls` says it is
    // (the list) is where a reader thinks it is.
    let nowhere = nowhere();
    for (key, now) in &new.placements {
        let (subject, keys) = terminal_key(key);
        let before = old.placements.get(key).unwrap_or(&nowhere);
        if before == now {
            continue;
        }
        let kind = if holds_pane(now) {
            "pane_placed"
        } else {
            "pane_closed"
        };
        events.push(event(kind, subject, keys, pick(now, PLACEMENT)));
    }
    // What goes: a terminal that is not on the list, its pane first.
    for (key, before) in &old.terminals {
        if new.terminals.contains_key(key) {
            continue;
        }
        let (subject, keys) = terminal_key(key);
        if old.placements.get(key).is_some_and(holds_pane) {
            events.push(event(
                "pane_closed",
                subject.clone(),
                keys.clone(),
                pick(&nowhere, PLACEMENT),
            ));
        }
        let mut fields = vec![
            ("state", js("ended")),
            (
                "exit",
                before
                    .get("exit")
                    .cloned()
                    .unwrap_or_else(|| "null".to_owned()),
            ),
            (
                "started",
                before
                    .get("started")
                    .cloned()
                    .unwrap_or_else(|| "null".to_owned()),
            ),
        ];
        fields.push(("gone", jb(true)));
        events.push(event("terminal_ended", subject, keys, fields));
    }
    if old.focus != new.focus {
        // Said as every terminal is: by `pane`, or by `name` for one with no number.
        let (subject, keys) = match &new.focus {
            Some(name) => terminal_key(&(None, name.clone())),
            None => (
                "-".to_owned(),
                vec![
                    ("pane", "null".to_owned()),
                    ("name", "null".to_owned()),
                    ("machine", "null".to_owned()),
                ],
            ),
        };
        events.push(event("focus_changed", subject, keys, Vec::new()));
    }
    // Tabs, groups and windows that are gone, the inner first.
    for id in old.tabs.keys().filter(|id| !new.tabs.contains_key(id)) {
        let name = named(IdKind::Tab, *id);
        events.push(event(
            kind_word("tab", false, true),
            name.clone(),
            vec![("tab", js(&name))],
            Vec::new(),
        ));
    }
    for (window, id) in old
        .groups
        .keys()
        .filter(|key| !new.groups.contains_key(key))
    {
        let name = named(IdKind::Group, *id);
        events.push(event(
            kind_word("group", false, true),
            name.clone(),
            vec![
                ("window", js(&named(IdKind::Window, *window))),
                ("group", js(&name)),
            ],
            Vec::new(),
        ));
    }
    for id in old
        .windows
        .keys()
        .filter(|id| !new.windows.contains_key(id))
    {
        let name = named(IdKind::Window, *id);
        events.push(event(
            kind_word("window", false, true),
            name.clone(),
            vec![("window", js(&name))],
            Vec::new(),
        ));
    }
    events
}

/// What a terminal's records did: each that is new or says another thing, each that is gone.
/// What was not known is counted as none, and what stops being known says nothing.
fn record_events(
    old: &State,
    new: &State,
    key: &Key,
    existed: bool,
    subject: &str,
    keys: &[(&'static str, String)],
    events: &mut Vec<Event>,
) {
    let Some(Some(now)) = new.records.get(key) else {
        return;
    };
    let empty = BTreeMap::new();
    let told = old.records.get(key).and_then(Option::as_ref);
    let before = told.unwrap_or(&empty);
    // The server says there is nothing, which it did not say before: the reader that took the
    // records as not known is told they are none.
    if existed && told.is_none() && now.is_empty() {
        events.push(event(
            "program_status_cleared",
            subject.to_owned(),
            keys.to_vec(),
            Vec::new(),
        ));
    }
    for (id, record) in now {
        if before.get(id) == Some(record) {
            continue;
        }
        let mut fields = vec![("id", js(id))];
        fields.extend(pick(record, RECORD_KEYS));
        events.push(event(
            "program_status_changed",
            subject.to_owned(),
            keys.to_vec(),
            fields,
        ));
    }
    for id in before.keys().filter(|id| !now.contains_key(*id)) {
        events.push(event(
            "program_status_removed",
            subject.to_owned(),
            keys.to_vec(),
            vec![("id", js(id))],
        ));
    }
}

/// What the counters of a terminal that was there say: an increase after the first reading.
fn counter_events(
    old: &State,
    new: &State,
    key: &Key,
    subject: &str,
    keys: &[(&'static str, String)],
    events: &mut Vec<Event>,
) {
    let (Some(before), Some(now)) = (old.counters.get(key), new.counters.get(key)) else {
        return;
    };
    let mut told = |kind: &'static str, fields: Vec<(&'static str, String)>| {
        events.push(event(kind, subject.to_owned(), keys.to_vec(), fields));
    };
    if now.bells > before.bells {
        told(
            "bell",
            vec![("count", (now.bells - before.bells).to_string())],
        );
    }
    if now.notices > before.notices {
        let (title, body) = now.notice.clone().unwrap_or_default();
        told(
            "notification",
            vec![
                ("count", (now.notices - before.notices).to_string()),
                ("title", jo(title.as_deref())),
                ("body", js(&body)),
            ],
        );
    }
    // What ended is told before what began: between two readings one command ended and the next
    // began, and the terminal is running at the end of it.
    if now.ended > before.ended {
        told(
            "command_ended",
            vec![
                ("count", (now.ended - before.ended).to_string()),
                (
                    "exit_code",
                    now.exit
                        .map_or_else(|| "null".to_owned(), |code| code.to_string()),
                ),
            ],
        );
    }
    if now.running && (!before.running || now.ended > before.ended) {
        told("command_started", Vec::new());
    }
}

// ─── One reader of the stream ────────────────────────────────────────────

/// A reader's side of the stream: the format it asked for and the scene it was last told, so that
/// each scene the app builds after it is told as what moved since.
#[derive(Debug)]
pub struct Stream {
    format: Format,
    last: State,
}

impl Stream {
    /// A stream that begins at `scene`, with its first line: the scene itself.
    pub fn open(format: Format, scene: &Scene, now: u64) -> (Stream, String) {
        let first = match format {
            Format::Json => scene_line(scene, now),
            // The scene as `bateri ls` writes it, in the lines that are its own.
            Format::Text => {
                let mut text = scene.text(now);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text
            }
        };
        (
            Stream {
                format,
                last: State::of(scene),
            },
            first,
        )
    }

    /// What moved from the scene told last to `scene`, as lines (none when nothing did), and
    /// `scene` is the one told last from now on.
    pub fn moved(&mut self, scene: &Scene, now: u64) -> String {
        self.moved_events(scene)
            .iter()
            .map(|event| match self.format {
                Format::Json => event.json(now),
                Format::Text => event.text(),
            })
            .collect()
    }

    /// [`Stream::moved`] as the events it writes. A terminal whose program's records are not
    /// known now keeps those the reader was told last: they are what it has until the server says
    /// the records again, when what is not in them any more is told as gone.
    pub fn moved_events(&mut self, scene: &Scene) -> Vec<Event> {
        let mut next = State::of(scene);
        for (key, records) in &mut next.records {
            if records.is_none()
                && let Some(Some(told)) = self.last.records.get(key)
            {
                *records = Some(told.clone());
            }
        }
        let events = diff_states(&self.last, &next);
        self.last = next;
        events
    }

    /// What the reader has been told, as parts.
    pub fn told(&self) -> &State {
        &self.last
    }

    /// The last line, which says why the stream ends here: one line in the format the reader
    /// asked for, so that a reader of JSON lines reads it as it reads the others.
    pub fn farewell(&self, reason: &str, now: u64) -> String {
        farewell(self.format, reason, now)
    }
}

/// The line that ends a stream the app closes (`type` is `closed`; a reader that does not know
/// the type skips it, as it skips any it does not know).
pub fn farewell(format: Format, reason: &str, now: u64) -> String {
    match format {
        Format::Json => format!(
            "{{\"type\":\"closed\",\"at\":{now},\"reason\":{}}}\n",
            js(&printable(reason))
        ),
        Format::Text => format!("closed {}\n", printable(reason)),
    }
}

/// The accounts the readers' refresh asks for their terminals: each reader's own server, and, for
/// a reader whose level reaches the other machines ([`super::level::lists_machines`]), every
/// other account `machines` names too: the list of what those machines run is part of what such a
/// reader is told, and a terminal a program starts on one of them is learned only by asking it.
/// Sorted and without repeats.
pub fn accounts_to_refresh(
    readers: &[(&str, super::level::CommandLevel)],
    machines: &[&str],
) -> Vec<String> {
    let mut accounts: Vec<String> = readers
        .iter()
        .map(|(account, _)| (*account).to_owned())
        .collect();
    if readers
        .iter()
        .any(|(_, level)| super::level::lists_machines(*level))
    {
        accounts.extend(machines.iter().map(|account| (*account).to_owned()));
    }
    accounts.sort();
    accounts.dedup();
    accounts
}

#[cfg(test)]
mod tests;
