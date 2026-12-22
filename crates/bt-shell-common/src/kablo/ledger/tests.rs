use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::settings::TempRoot;

const PANE: &str = "0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0";

fn pane() -> PaneUuid {
    PaneUuid::parse(PANE).expect("a uuid")
}

fn other_pane() -> PaneUuid {
    PaneUuid::parse("1A2B3C4D-5E6F-7081-92A3-B4C5D6E7F801").expect("a pane")
}

fn id(name: &str) -> SessionId {
    SessionId::new(name).expect("an id")
}

fn server(key: &str, args: &[&str]) -> KabloHost {
    KabloHost {
        host: "rasp".to_owned(),
        port: Some(2222),
        argv: args.iter().map(|arg| (*arg).to_owned()).collect(),
        // What `ssh -G` said: never kept.
        config: "user ada\nidentityfile ~/.ssh/id\n".to_owned(),
        key: key.to_owned(),
    }
}

fn installed() -> Installed {
    Installed {
        target: Target::LinuxAarch64,
        version: "0.2.0".to_owned(),
        path: ".local/share/kablo/0.2.0/kablo".to_owned(),
        fresh: true,
        census: None,
    }
}

/// A ledger with an account that has a live terminal, an account with another, and a
/// terminal to end of an account the ledger never made. Their kablo is in the former root, which
/// is where a ledger of version 1 or 2 puts every account.
fn rich() -> Rows {
    let mut rows = Rows::default();
    let known = Known {
        key: "ada@rasp:2222 via my jump:22".to_owned(),
        host: "rasp".to_owned(),
        port: Some(2222),
        argv: ["ssh", "-p", "2222", "-J", "my jump", "ada@rasp"]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
        target: Target::LinuxAarch64,
        version: "0.2.0".to_owned(),
        root: Root::Former,
    };
    rows.accounts.insert(known.key.clone(), known);
    rows.accounts.insert(
        "root@prod:22".to_owned(),
        Known {
            key: "root@prod:22".to_owned(),
            host: "prod".to_owned(),
            port: None,
            argv: vec!["ssh".to_owned(), "prod".to_owned()],
            target: Target::MacosAarch64,
            version: "0.2.1-rc.1".to_owned(),
            root: Root::Former,
        },
    );
    rows.terminals.push(Row {
        account: "ada@rasp:2222 via my jump:22".to_owned(),
        terminal: id("b-0123456789abcdef0123456789abcdef"),
        pane: Some(pane()),
        ending: false,
        view: false,
        program: None,
        waits: None,
    });
    rows.terminals.push(Row {
        account: "root@prod:22".to_owned(),
        terminal: id("b-fedcba9876543210fedcba9876543210"),
        pane: None,
        ending: false,
        view: false,
        program: None,
        waits: None,
    });
    rows.terminals.push(Row {
        account: "gone@elsewhere:22".to_owned(),
        terminal: id("b-1"),
        pane: None,
        ending: true,
        view: false,
        program: None,
        waits: None,
    });
    rows
}

/// Version 1 for [`rich`], frozen: the text a bateri of this version wrote, which every later
/// one reads. Never updated — a change of the format is a new version with a new fixture
/// beside this one.
const V1_FIXTURE: &str = concat!(
    "bateri-kablo 1\n",
    r"A ada@rasp:2222\svia\smy\sjump:22 rasp 2222 aarch64-unknown-linux-musl 0.2.0 ssh -p 2222 -J my\sjump ada@rasp",
    "\n",
    "A root@prod:22 prod - aarch64-apple-darwin 0.2.1-rc.1 ssh prod\n",
    r"T ada@rasp:2222\svia\smy\sjump:22 b-0123456789abcdef0123456789abcdef 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live",
    "\n",
    "T root@prod:22 b-fedcba9876543210fedcba9876543210 - live\n",
    "T gone@elsewhere:22 b-1 - ending\n",
);

#[test]
fn the_text_of_the_first_version_is_read_and_written_byte_for_byte() {
    assert_eq!(Rows::parse(V1_FIXTURE), Some(rich()));
    assert_eq!(rich().render(), V1_FIXTURE);
}

/// This Mac's account as the ledger remembers it: no server to name, no arguments.
fn mac() -> Known {
    Known {
        key: local::ACCOUNT.to_owned(),
        host: String::new(),
        port: None,
        argv: Vec::new(),
        target: Target::MacosAarch64,
        version: "0.2.0-dev+222309ff9090".to_owned(),
        root: Root::Former,
    }
}

/// [`rich`] with this Mac's account and a terminal of it.
fn richer() -> Rows {
    let mut rows = rich();
    rows.accounts.insert(local::ACCOUNT.to_owned(), mac());
    rows.terminals.push(Row {
        account: local::ACCOUNT.to_owned(),
        terminal: id("t1"),
        pane: Some(pane()),
        ending: false,
        view: false,
        program: None,
        waits: None,
    });
    rows
}

/// Version 2 for [`richer`], frozen like [`V1_FIXTURE`]: the account of this Mac is an `L` row
/// (the sort is by key, so it stands between the servers'). Version 1 stays beside it, because
/// a ledger with no such account is still written as version 1.
const V2_FIXTURE: &str = concat!(
    "bateri-kablo 2\n",
    r"A ada@rasp:2222\svia\smy\sjump:22 rasp 2222 aarch64-unknown-linux-musl 0.2.0 ssh -p 2222 -J my\sjump ada@rasp",
    "\n",
    "L aarch64-apple-darwin 0.2.0-dev+222309ff9090\n",
    "A root@prod:22 prod - aarch64-apple-darwin 0.2.1-rc.1 ssh prod\n",
    r"T ada@rasp:2222\svia\smy\sjump:22 b-0123456789abcdef0123456789abcdef 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live",
    "\n",
    "T root@prod:22 b-fedcba9876543210fedcba9876543210 - live\n",
    "T gone@elsewhere:22 b-1 - ending\n",
    "T local t1 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live\n",
);

#[test]
fn the_account_of_this_mac_is_the_second_version_and_the_first_stays_what_it_was() {
    assert_eq!(Rows::parse(V2_FIXTURE), Some(richer()));
    assert_eq!(richer().render(), V2_FIXTURE);
    // Without the account the text is the first version's, byte for byte: an earlier bateri reads
    // it, and the next write after the account went is not one it would drop.
    let mut without = richer();
    without.accounts.remove(local::ACCOUNT);
    without.terminals.pop();
    assert_eq!(without.render(), V1_FIXTURE);
    assert_eq!(Rows::parse(V1_FIXTURE), Some(rich()));
}

#[test]
fn a_row_for_this_mac_is_understood_exactly_or_not_at_all() {
    let broken = |from: &str, to: &str| {
        assert!(V2_FIXTURE.contains(from), "{from:?}");
        V2_FIXTURE.replacen(from, to, 1)
    };
    for text in [
        // The first version has no such row.
        V2_FIXTURE.replacen("bateri-kablo 2", "bateri-kablo 1", 1),
        // Twice, or as an `A` with the key: this Mac's account has the one row.
        format!("{V2_FIXTURE}L aarch64-apple-darwin 0.2.0\n"),
        format!("{V2_FIXTURE}A local here - aarch64-apple-darwin 0.2.0 ssh here\n"),
        broken("L aarch64-apple-darwin", "L vax-unknown-vms"),
        broken("0.2.0-dev+222309ff9090", "../x"),
        broken(
            "L aarch64-apple-darwin 0.2.0-dev+222309ff9090\n",
            "L aarch64-apple-darwin\n",
        ),
        broken("0.2.0-dev+222309ff9090\n", "0.2.0-dev+222309ff9090 extra\n"),
    ] {
        assert_eq!(Rows::parse(&text), None, "{text:?}");
    }
    assert!(Rows::parse(V2_FIXTURE).is_some(), "the control");
}

/// [`richer`] with kablo moved to the current root on this Mac and on `prod`, and left in the
/// former one on `rasp`: what a ledger is once some accounts were renewed and some were not.
fn moved() -> Rows {
    let mut rows = richer();
    for key in [local::ACCOUNT, "root@prod:22"] {
        rows.accounts.get_mut(key).expect("an account").root = Root::Current;
    }
    rows
}

/// Version 3 for [`moved`], frozen like the others: every `A` and `L` row says its root, the
/// directory itself, right after the version. The texts of version 1 and 2 stay beside it: a row
/// with no root is a row of the former root.
const V3_FIXTURE: &str = concat!(
    "bateri-kablo 3\n",
    r"A ada@rasp:2222\svia\smy\sjump:22 rasp 2222 aarch64-unknown-linux-musl 0.2.0 .local/share/kablo ssh -p 2222 -J my\sjump ada@rasp",
    "\n",
    "L aarch64-apple-darwin 0.2.0-dev+222309ff9090 .local/share/bateri/kablo\n",
    "A root@prod:22 prod - aarch64-apple-darwin 0.2.1-rc.1 .local/share/bateri/kablo ssh prod\n",
    r"T ada@rasp:2222\svia\smy\sjump:22 b-0123456789abcdef0123456789abcdef 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live",
    "\n",
    "T root@prod:22 b-fedcba9876543210fedcba9876543210 - live\n",
    "T gone@elsewhere:22 b-1 - ending\n",
    "T local t1 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live\n",
);

#[test]
fn the_root_of_an_accounts_kablo_is_the_third_version_and_the_earlier_ones_stay_what_they_were() {
    assert_eq!(Rows::parse(V3_FIXTURE), Some(moved()));
    assert_eq!(moved().render(), V3_FIXTURE);
    // The texts before it have no root and say the former one for every row.
    let before = Rows::parse(V2_FIXTURE).expect("version 2");
    assert!(
        before
            .accounts
            .values()
            .all(|known| known.root == Root::Former)
    );
    assert_eq!(before, richer());
    // A ledger whose accounts are all in the former root is still written as the version before:
    // an earlier bateri reads it, and the row it wrote means the same.
    assert_eq!(richer().render(), V2_FIXTURE);
    assert_eq!(rich().render(), V1_FIXTURE);
    // One account in the current root is enough for the third.
    let mut one = rich();
    one.accounts
        .get_mut("root@prod:22")
        .expect("an account")
        .root = Root::Current;
    assert!(one.render().starts_with("bateri-kablo 3\n"));
}

#[test]
fn a_row_with_a_root_is_understood_exactly_or_not_at_all() {
    let broken = |from: &str, to: &str| {
        assert!(V3_FIXTURE.contains(from), "{from:?}");
        V3_FIXTURE.replacen(from, to, 1)
    };
    for text in [
        // The third version says the root in every row; a row without one is not read.
        broken(" .local/share/bateri/kablo ssh prod", " ssh prod"),
        broken(
            "0.2.0-dev+222309ff9090 .local/share/bateri/kablo\n",
            "0.2.0-dev+222309ff9090\n",
        ),
        // A root is one of the two, not a path.
        broken(
            ".local/share/bateri/kablo ssh prod",
            ".local/share/other ssh prod",
        ),
        broken(
            "0.2.0-dev+222309ff9090 .local/share/bateri/kablo\n",
            "0.2.0-dev+222309ff9090 .local/share/kablo/0.2.0\n",
        ),
        // And not twice.
        broken(
            "0.2.0-dev+222309ff9090 .local/share/bateri/kablo\n",
            "0.2.0-dev+222309ff9090 .local/share/bateri/kablo .local/share/kablo\n",
        ),
        // A version this bateri does not know.
        V3_FIXTURE.replacen("bateri-kablo 3", "bateri-kablo 5", 1),
    ] {
        assert_eq!(Rows::parse(&text), None, "{text:?}");
    }
    assert!(Rows::parse(V3_FIXTURE).is_some(), "the control");
}

#[test]
fn the_root_of_the_kablo_on_an_account_is_where_the_account_was_remembered_it() {
    let ledger = Ledger::memory();
    let server = server("ada@rasp:2222", &["ssh", "rasp"]);
    // What a bateri before the move wrote, or what a renewal that did not happen left: its place is
    // the former root's, and the path the account is dialed with is that one.
    ledger.remember(&server, &installed());
    let known = ledger.known(&server.key).expect("the account");
    assert_eq!(known.root, Root::Former);
    assert_eq!(known.installed().path, ".local/share/kablo/0.2.0/kablo");
    // Once the account was renewed it is the current root's.
    let renewed = Installed {
        path: ".local/share/bateri/kablo/0.2.0/kablo".to_owned(),
        ..installed()
    };
    ledger.remember(&server, &renewed);
    let known = ledger.known(&server.key).expect("the account");
    assert_eq!(known.root, Root::Current);
    assert_eq!(
        known.installed().path,
        ".local/share/bateri/kablo/0.2.0/kablo"
    );
    assert!(!known.installed().fresh);
}

/// [`richer`] with the view of the pane the terminal of this Mac carries open and the mark that
/// the bateri before left to be updated.
fn watched() -> Rows {
    let mut rows = richer();
    rows.terminals
        .last_mut()
        .expect("the terminal of this Mac")
        .view = true;
    rows.updating = true;
    rows
}

/// What [`watched`] is as text, frozen like the other versions: still version 2, the view a
/// word after the state and the update's mark a line of its own after the header.
const V2_WATCHED_FIXTURE: &str = concat!(
    "bateri-kablo 2\n",
    "U\n",
    r"A ada@rasp:2222\svia\smy\sjump:22 rasp 2222 aarch64-unknown-linux-musl 0.2.0 ssh -p 2222 -J my\sjump ada@rasp",
    "\n",
    "L aarch64-apple-darwin 0.2.0-dev+222309ff9090\n",
    "A root@prod:22 prod - aarch64-apple-darwin 0.2.1-rc.1 ssh prod\n",
    r"T ada@rasp:2222\svia\smy\sjump:22 b-0123456789abcdef0123456789abcdef 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live",
    "\n",
    "T root@prod:22 b-fedcba9876543210fedcba9876543210 - live\n",
    "T gone@elsewhere:22 b-1 - ending\n",
    "T local t1 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live view\n",
);

#[test]
fn a_view_and_the_marks_of_an_update_are_the_second_version_and_the_texts_before_stay_what_they_were()
 {
    assert_eq!(Rows::parse(V2_WATCHED_FIXTURE), Some(watched()));
    assert_eq!(watched().render(), V2_WATCHED_FIXTURE);
    // A ledger with a view or an update and no account of this Mac is still not version 1.
    let mut alone = rich();
    alone.updating = true;
    assert!(alone.render().starts_with("bateri-kablo 2\nU\n"));
    let mut viewing = rich();
    viewing.terminals[0].view = true;
    assert!(viewing.render().starts_with("bateri-kablo 2\n"));
    assert_eq!(Rows::parse(&viewing.render()), Some(viewing));
    // The earlier texts are read as they were: no view, no update.
    assert!(!Rows::parse(V2_FIXTURE).expect("v2").updating);
    assert!(
        Rows::parse(V2_FIXTURE)
            .expect("v2")
            .terminals
            .iter()
            .all(|row| !row.view)
    );
    // And neither word exists in the first version.
    for text in [
        V1_FIXTURE.replacen(" live\n", " live view\n", 1),
        V1_FIXTURE.replacen("bateri-kablo 1\n", "bateri-kablo 1\nU\n", 1),
        V2_WATCHED_FIXTURE.replacen("U\n", "U\nU\n", 1),
        V2_WATCHED_FIXTURE.replacen(" live view\n", " live view extra\n", 1),
        V2_WATCHED_FIXTURE.replacen(" live view\n", " live seen\n", 1),
    ] {
        assert_eq!(Rows::parse(&text), None, "{text:?}");
    }
}

#[test]
fn the_view_of_a_pane_and_the_departure_for_an_update_outlive_the_process() {
    let dir = crate::settings::TempRoot::new("ledger-view");
    let path = dir.0.join("kablo");
    let mac_installed = Installed {
        target: Target::MacosAarch64,
        version: "0.2.0-dev+222309ff9090".to_owned(),
        path: String::new(),
        fresh: true,
        census: None,
    };
    let ledger = Ledger::open(path.clone());
    ledger.remember(&local::host(), &mac_installed);
    ledger.shown(local::ACCOUNT, &id("t1"), Some(&pane()));
    assert!(!ledger.view_of(local::ACCOUNT, &id("t1")));
    ledger.set_view(local::ACCOUNT, &id("t1"), true, None);
    ledger.leave_for_update();
    // Another process: it reads the file.
    let next = Ledger::open(path);
    assert!(next.view_of(local::ACCOUNT, &id("t1")));
    assert_eq!(next.local_terminal_of(&pane()), Some(id("t1")));
    assert!(next.arrived_by_update(), "the update's launch");
    assert!(
        !next.arrived_by_update(),
        "said once: the launch after a crash is not the update's"
    );
    next.set_view(local::ACCOUNT, &id("t1"), false, None);
    assert!(!next.view_of(local::ACCOUNT, &id("t1")));
    // A terminal the ledger does not have has no view, and saying one changes nothing.
    next.set_view(local::ACCOUNT, &id("nope"), true, None);
    assert!(!next.view_of(local::ACCOUNT, &id("nope")));
}

/// What [`watched`] is when its view's program has a name and the view waits: the fourth
/// version, the two words after the state.
const V4_WAITING_FIXTURE: &str = concat!(
    "bateri-kablo 4\n",
    "U\n",
    r"A ada@rasp:2222\svia\smy\sjump:22 rasp 2222 aarch64-unknown-linux-musl 0.2.0 .local/share/kablo ssh -p 2222 -J my\sjump ada@rasp",
    "\n",
    "L aarch64-apple-darwin 0.2.0-dev+222309ff9090 .local/share/kablo\n",
    "A root@prod:22 prod - aarch64-apple-darwin 0.2.1-rc.1 .local/share/kablo ssh prod\n",
    r"T ada@rasp:2222\svia\smy\sjump:22 b-0123456789abcdef0123456789abcdef 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live",
    "\n",
    "T root@prod:22 b-fedcba9876543210fedcba9876543210 - live\n",
    "T gone@elsewhere:22 b-1 - ending\n",
    r"T local t1 0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0 live view waits name:line\sear",
    "\n",
);

#[test]
fn a_view_that_waits_and_the_name_of_its_program_are_the_fourth_version_and_nothing_else_is() {
    let mut waiting = watched();
    let row = waiting
        .terminals
        .last_mut()
        .expect("the terminal of this Mac");
    row.waits = Some(WaitCause::Quit);
    row.program = Some("line ear".to_owned());
    assert_eq!(Rows::parse(V4_WAITING_FIXTURE), Some(waiting.clone()));
    assert_eq!(waiting.render(), V4_WAITING_FIXTURE);
    // A view whose page stopped says so in a word of its own, and reads back as it was said.
    let stopped_text = V4_WAITING_FIXTURE.replacen(" view waits", " view stopped", 1);
    let mut stopped = waiting.clone();
    stopped.terminals.last_mut().expect("row").waits = Some(WaitCause::Stopped);
    assert_eq!(Rows::parse(&stopped_text), Some(stopped.clone()));
    assert_eq!(stopped.render(), stopped_text);
    // A name alone is the fourth version too; a view with neither is the second, as it was.
    let mut named = watched();
    named.terminals.last_mut().expect("row").program = Some("textpen".to_owned());
    assert!(named.render().starts_with("bateri-kablo 4\n"));
    assert_eq!(Rows::parse(&named.render()), Some(named));
    assert_eq!(watched().render(), V2_WATCHED_FIXTURE);
    // What the fourth version has is in no earlier one, in no other order, and not twice; a
    // wait with no view open is no row.
    for text in [
        V2_WATCHED_FIXTURE.replacen(" live view\n", " live view name:x\n", 1),
        V2_WATCHED_FIXTURE.replacen(" live view\n", " live view waits\n", 1),
        V4_WAITING_FIXTURE.replacen(
            " view waits name:line\\sear",
            " view name:line\\sear waits",
            1,
        ),
        V4_WAITING_FIXTURE.replacen(" view waits", " view waits waits", 1),
        V4_WAITING_FIXTURE.replacen(" view waits", " view waits stopped", 1),
        V4_WAITING_FIXTURE.replacen(" view waits", " view stopped waits", 1),
        V2_WATCHED_FIXTURE.replacen(" live view\n", " live view stopped\n", 1),
        V4_WAITING_FIXTURE.replacen(" live view waits", " live waits", 1),
        V4_WAITING_FIXTURE.replacen("name:line\\sear", "name:line\\qear", 1),
    ] {
        assert_eq!(Rows::parse(&text), None, "{text:?}");
    }
}

#[test]
fn a_view_that_waits_stays_waiting_until_it_opens_again_or_ends() {
    let dir = crate::settings::TempRoot::new("ledger-view-waits");
    let path = dir.0.join("kablo");
    let installed = Installed {
        target: Target::MacosAarch64,
        version: "0.2.0-dev+222309ff9090".to_owned(),
        path: String::new(),
        fresh: true,
        census: None,
    };
    let ledger = Ledger::open(path.clone());
    ledger.remember(&local::host(), &installed);
    ledger.shown(local::ACCOUNT, &id("t1"), Some(&pane()));
    // No view, no mark; and no wait can be put on a terminal with none.
    assert_eq!(ledger.view_mark(local::ACCOUNT, &id("t1")), None);
    ledger.set_view_waits(local::ACCOUNT, &id("t1"), Some(WaitCause::Quit));
    assert_eq!(ledger.view_mark(local::ACCOUNT, &id("t1")), None);
    // The view opens with the program's name, and does not wait.
    ledger.set_view(local::ACCOUNT, &id("t1"), true, Some("textpen"));
    assert_eq!(
        Ledger::open(path.clone()).view_mark(local::ACCOUNT, &id("t1")),
        Some(ViewMark {
            program: Some("textpen".to_owned()),
            waits: None
        })
    );
    // The wait outlives the process, and the name stays with it — and so does why it waits: the
    // card of a page that stopped is not the card of a quit.
    for wait in [WaitCause::Quit, WaitCause::Stopped] {
        ledger.set_view_waits(local::ACCOUNT, &id("t1"), Some(wait));
        assert_eq!(
            Ledger::open(path.clone()).view_mark(local::ACCOUNT, &id("t1")),
            Some(ViewMark {
                program: Some("textpen".to_owned()),
                waits: Some(wait)
            })
        );
    }
    // Opened again (the card answered), the view waits no more; ended, nothing is left.
    ledger.set_view(local::ACCOUNT, &id("t1"), true, Some("textpen"));
    assert_eq!(
        ledger
            .view_mark(local::ACCOUNT, &id("t1"))
            .map(|mark| mark.waits),
        Some(None)
    );
    ledger.set_view_waits(local::ACCOUNT, &id("t1"), Some(WaitCause::Stopped));
    ledger.set_view(local::ACCOUNT, &id("t1"), false, None);
    assert_eq!(ledger.view_mark(local::ACCOUNT, &id("t1")), None);
    assert!(!ledger.view_of(local::ACCOUNT, &id("t1")));
    // A row an earlier bateri wrote has a view and no name.
    let text = V2_WATCHED_FIXTURE;
    let rows = Rows::parse(text).expect("v2");
    assert!(
        rows.terminals
            .iter()
            .any(|row| row.view && row.program.is_none() && row.waits.is_none())
    );
}

#[test]
fn a_pane_is_shown_the_terminal_of_this_mac_it_had_while_it_is_meant_to_live() {
    let ledger = Ledger::memory();
    let server = server("ada@rasp:2222", &["ssh", "-p", "2222", "ada@rasp"]);
    ledger.remember(&server, &installed());
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    assert_eq!(
        ledger.local_terminal_of(&pane()),
        None,
        "a server's terminal is shown by the pipe, not found as the pane's own"
    );
    ledger.shown(local::ACCOUNT, &id("t1"), Some(&pane()));
    assert_eq!(ledger.local_terminal_of(&pane()), Some(id("t1")));
    assert_eq!(ledger.local_terminal_of(&other_pane()), None);
    ledger.end(local::ACCOUNT, &id("t1"));
    assert_eq!(
        ledger.local_terminal_of(&pane()),
        None,
        "one asked to end is not shown again"
    );
}

#[test]
fn the_account_of_this_mac_is_remembered_like_a_servers_and_starts_no_ssh() {
    let ledger = Ledger::memory();
    let mac_installed = Installed {
        target: Target::MacosAarch64,
        version: "0.2.0-dev+222309ff9090".to_owned(),
        path: ".local/share/kablo/0.2.0-dev+222309ff9090/kablo".to_owned(),
        fresh: true,
        census: None,
    };
    ledger.remember(&local::host(), &mac_installed);
    let known = ledger.known(local::ACCOUNT).expect("remembered");
    assert_eq!(known, mac());
    assert!(known.is_local());
    // What the service starts a client from: this Mac, not a server with an address.
    assert_eq!(known.server(), local::host());
    assert_eq!(
        known.installed(),
        Installed {
            fresh: false,
            ..mac_installed
        }
    );
    // The terminals of the account are the ledger's to hand to a renewal, and those of no other.
    ledger.shown(local::ACCOUNT, &id("t1"), Some(&pane()));
    ledger.shown(local::ACCOUNT, &id("t2"), None);
    ledger.shown("ada@rasp:2222", &id("b-1"), None);
    assert_eq!(ledger.terminals_of(local::ACCOUNT), [id("t1"), id("t2")]);
    assert!(ledger.terminals_of("nobody").is_empty());
    // It is there as long as one terminal is meant to live, like a server's.
    ledger.gone(local::ACCOUNT, &id("t1"));
    assert!(ledger.known(local::ACCOUNT).is_some());
    ledger.gone(local::ACCOUNT, &id("t2"));
    assert!(ledger.known(local::ACCOUNT).is_none());
}

#[test]
fn text_that_is_not_exactly_understood_is_an_empty_ledger() {
    let broken = |from: &str, to: &str| {
        assert!(V1_FIXTURE.contains(from), "{from:?}");
        V1_FIXTURE.replacen(from, to, 1)
    };
    for text in [
        String::new(),
        "bateri-kablo 5\n".to_owned(),
        "bateri-kablo 0\n".to_owned(),
        "bateri-kablo 1 extra\n".to_owned(),
        "bateri-kablo 1".to_owned(),
        broken("aarch64-unknown-linux-musl", "vax-unknown-vms"),
        broken("rasp 2222", "rasp 70000"),
        broken(" 0.2.0 ssh", " ../x ssh"),
        // An account that names no way to reach the server.
        broken("0.2.1-rc.1 ssh prod\n", "0.2.1-rc.1\n"),
        broken(" live\nT root@prod:22", " idle\nT root@prod:22"),
        broken("b-1 - ending", "b/1 - ending"),
        broken("b-1 - ending", "b-1 not-a-pane ending"),
        // The same terminal twice.
        format!("{V1_FIXTURE}T gone@elsewhere:22 b-1 - live\n"),
        format!("{V1_FIXTURE}X something\n"),
        format!("{V1_FIXTURE}\n"),
    ] {
        assert_eq!(Rows::parse(&text), None, "{text:?}");
    }
    assert!(Rows::parse(V1_FIXTURE).is_some(), "the control");
}

#[test]
fn what_a_terminal_needs_to_come_back_is_what_the_ledger_was_told() {
    let ledger = Ledger::memory();
    let server = server("ada@rasp:2222", &["ssh", "-p", "2222", "ada@rasp"]);
    ledger.remember(&server, &installed());
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));

    let known = ledger.known("ada@rasp:2222").expect("remembered");
    assert_eq!(known.server().argv, server.argv);
    assert_eq!(known.server().host, "rasp");
    assert_eq!(known.server().port, Some(2222));
    assert_eq!(known.server().key, "ada@rasp:2222");
    // `ssh -G`'s dump is never kept.
    assert_eq!(known.server().config, "");
    let again = known.installed();
    assert_eq!(again.target, Target::LinuxAarch64);
    assert_eq!(again.version, "0.2.0");
    assert_eq!(again.path, ".local/share/kablo/0.2.0/kablo");
    assert!(!again.fresh, "what was installed is not new again");
    assert!(ledger.keeps("ada@rasp:2222", &id("b-1")));
    assert!(
        !ledger.keeps("ada@rasp:2222", &id("b-2")),
        "another terminal"
    );
    assert!(!ledger.keeps("root@rasp:22", &id("b-1")), "another account");
}

#[test]
fn a_terminal_asked_to_end_waits_in_the_ledger_until_it_is_seen_to_have() {
    let ledger = Ledger::memory();
    ledger.remember(&server("ada@rasp:2222", &["ssh", "rasp"]), &installed());
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    ledger.shown("ada@rasp:2222", &id("b-2"), None);

    ledger.end("ada@rasp:2222", &id("b-1"));
    assert!(
        !ledger.keeps("ada@rasp:2222", &id("b-1")),
        "no pane is shown it again"
    );
    assert_eq!(ledger.ending("ada@rasp:2222"), [id("b-1")]);
    assert!(
        ledger.ending("root@rasp:22").is_empty(),
        "another account's"
    );
    // Asking twice changes nothing.
    ledger.end("ada@rasp:2222", &id("b-1"));
    assert_eq!(ledger.ending("ada@rasp:2222"), [id("b-1")]);
    // Starting it again does not take the request back.
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    assert!(!ledger.keeps("ada@rasp:2222", &id("b-1")));

    ledger.gone("ada@rasp:2222", &id("b-1"));
    assert!(ledger.ending("ada@rasp:2222").is_empty());
    // The other terminal keeps its account.
    assert!(ledger.known("ada@rasp:2222").is_some());
    ledger.gone("ada@rasp:2222", &id("b-2"));
    assert!(
        ledger.known("ada@rasp:2222").is_none(),
        "an account with no terminal left is only a row to show them with"
    );
    // A terminal nobody started is ended by name all the same.
    ledger.end("ada@rasp:2222", &id("b-9"));
    assert_eq!(ledger.ending("ada@rasp:2222"), [id("b-9")]);
}

#[test]
fn an_account_is_there_from_its_making_to_its_last_terminal() {
    let ledger = Ledger::memory();
    ledger.remember(&server("ada@rasp:2222", &["ssh", "rasp"]), &installed());
    assert!(
        ledger.known("ada@rasp:2222").is_some(),
        "its first terminal comes a moment after it"
    );
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    ledger.end_all();
    assert!(ledger.known("ada@rasp:2222").is_none());
}

#[test]
fn a_server_bateri_was_removed_from_is_forgotten_with_every_terminal_of_it_and_no_other() {
    let ledger = Ledger::memory();
    ledger.remember(&server("ada@rasp:2222", &["ssh", "rasp"]), &installed());
    ledger.remember(&server("ada@pi:22", &["ssh", "pi"]), &installed());
    ledger.shown("ada@pi:22", &id("b-3"), Some(&other_pane()));
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    ledger.shown("ada@rasp:2222", &id("b-2"), None);
    ledger.end("ada@rasp:2222", &id("b-2"));

    ledger.forget_account("ada@rasp:2222");
    assert!(ledger.known("ada@rasp:2222").is_none());
    assert!(ledger.terminals_of("ada@rasp:2222").is_empty());
    assert!(
        ledger.ending("ada@rasp:2222").is_empty(),
        "nothing is left there to end"
    );
    assert!(ledger.known("ada@pi:22").is_some());
    assert!(ledger.keeps("ada@pi:22", &id("b-3")));
    // A server that is not there is no trouble.
    ledger.forget_account("nobody@nowhere:22");
}

#[test]
fn every_live_terminal_can_be_marked_to_end_at_once() {
    let ledger = Ledger::memory();
    ledger.remember(&server("ada@rasp:2222", &["ssh", "rasp"]), &installed());
    ledger.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    ledger.shown("ada@rasp:2222", &id("b-2"), None);
    ledger.end("ada@rasp:2222", &id("b-2"));

    assert_eq!(ledger.end_all(), 1, "the one that was not already ending");
    assert_eq!(ledger.end_all(), 0);
    assert_eq!(ledger.ending("ada@rasp:2222"), [id("b-1"), id("b-2")]);
    assert!(!ledger.keeps("ada@rasp:2222", &id("b-1")));
}

#[test]
fn the_ledger_lives_in_its_file_and_a_second_process_sees_it() {
    let root = TempRoot::new("ledger-file");
    // The directory does not exist yet: the first write makes it, private.
    let path = root.0.join("session").join("kablo");
    let first = Ledger::open(path.clone());
    assert!(first.known("ada@rasp:2222").is_none());
    assert!(!path.exists(), "reading writes nothing");

    first.remember(
        &server("ada@rasp:2222", &["ssh", "-p", "2222", "rasp"]),
        &installed(),
    );
    first.shown("ada@rasp:2222", &id("b-1"), Some(&pane()));
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("exists")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().expect("a directory")), 0o700);

    // Another ledger over the same file is another process of the same bundle.
    let second = Ledger::open(path.clone());
    assert!(second.keeps("ada@rasp:2222", &id("b-1")));
    second.end("ada@rasp:2222", &id("b-1"));
    assert!(
        !first.keeps("ada@rasp:2222", &id("b-1")),
        "the file is the truth"
    );
    assert_eq!(first.ending("ada@rasp:2222"), [id("b-1")]);

    let text = std::fs::read_to_string(&path).expect("the file");
    assert!(text.starts_with("bateri-kablo 1\n"), "{text}");
    assert!(
        !text.contains("identityfile"),
        "what `ssh -G` said is not kept: {text}"
    );
}

#[test]
fn a_file_that_is_not_understood_is_an_empty_ledger_and_the_next_change_replaces_it() {
    let root = TempRoot::new("ledger-broken");
    let path = root.0.join("kablo");
    std::fs::write(&path, "bateri-kablo 99\nA from the future\n").expect("write");
    let ledger = Ledger::open(path.clone());
    assert!(ledger.terminals().is_empty());
    ledger.end("ada@rasp:2222", &id("b-1"));
    let text = std::fs::read_to_string(&path).expect("the file");
    assert_eq!(
        text, "bateri-kablo 1\nT ada@rasp:2222 b-1 - ending\n",
        "written in the version this bateri writes"
    );
}

#[test]
fn a_ledger_in_memory_touches_no_disk() {
    let ledger = Ledger::memory();
    assert!(ledger.path().is_none());
    ledger.end("ada@rasp:2222", &id("b-1"));
    assert_eq!(ledger.ending("ada@rasp:2222"), [id("b-1")]);
}

/// What no pane that is there shows: a terminal of this Mac meant to live whose pane is not among
/// the shown ones (or that has no pane). Not one to end, not a server's, not one a pane shows.
#[test]
fn the_terminals_of_this_mac_no_pane_shows_are_the_live_ones_without_a_shown_pane() {
    let ledger = Ledger::memory();
    ledger.shown(local::ACCOUNT, &id("p1"), Some(&pane()));
    ledger.shown(local::ACCOUNT, &id("p2"), Some(&other_pane()));
    ledger.shown(local::ACCOUNT, &id("p3"), None);
    ledger.shown(local::ACCOUNT, &id("p4"), Some(&other_pane()));
    ledger.end(local::ACCOUNT, &id("p4"));
    ledger.shown("u@prod:22", &id("t9"), None);

    assert_eq!(ledger.unshown_local(&[pane()]), vec![id("p2"), id("p3")]);
    assert_eq!(
        ledger.unshown_local(&[pane(), other_pane()]),
        vec![id("p3")]
    );
    assert_eq!(
        ledger.unshown_local(&[]),
        vec![id("p1"), id("p2"), id("p3")]
    );
}

/// One this process could not start again is no pane's and is not offered to it again — a tab for
/// it would only fail once more — while the next bateri, which reads the file, tries it.
#[test]
fn a_terminal_that_could_not_be_started_is_left_for_the_next_launch() {
    let dir = crate::settings::TempRoot::new("ledger-unstarted");
    let path = dir.0.join("kablo");
    let ledger = Ledger::open(path.clone());
    ledger.remember(&local::host(), &installed());
    ledger.shown(local::ACCOUNT, &id("p1"), Some(&pane()));
    ledger.unbind(local::ACCOUNT, &id("p1"));

    assert!(ledger.unshown_local(&[]).is_empty());
    assert_eq!(Ledger::open(path).unshown_local(&[]), vec![id("p1")]);
}

/// A pane that did not come back hands what it carried to the tab its terminal of this Mac comes
/// back in: that terminal and the server's one its pipe shows, written to the file, and nothing of
/// another pane's.
#[test]
fn what_a_pane_that_did_not_come_back_carried_goes_to_the_tab_its_terminal_comes_back_in() {
    let dir = crate::settings::TempRoot::new("ledger-rehome");
    let path = dir.0.join("kablo");
    let ledger = Ledger::open(path.clone());
    let tab = PaneUuid::parse("2B3C4D5E-6F70-8192-A3B4-C5D6E7F80912").expect("a pane");
    ledger.remember(&server("u@rasp:2222", &["ssh", "rasp"]), &installed());
    ledger.shown(local::ACCOUNT, &id("t1"), Some(&pane()));
    ledger.shown("u@rasp:2222", &id("p7"), Some(&pane()));
    ledger.shown("u@rasp:2222", &id("p8"), Some(&other_pane()));
    assert_eq!(ledger.rehome(&pane(), &tab), 2);
    let next = Ledger::open(path);
    assert_eq!(next.local_terminal_of(&tab), Some(id("t1")));
    assert_eq!(next.local_terminal_of(&pane()), None);
    assert_eq!(next.pane_of("u@rasp:2222", &id("p7")), Some(tab.clone()));
    assert_eq!(next.pane_of("u@rasp:2222", &id("p8")), Some(other_pane()));
    assert!(next.keeps("u@rasp:2222", &id("p7")), "still meant to live");
    // Nothing names the pane any more: a second move moves nothing.
    assert_eq!(next.rehome(&pane(), &tab), 0);
}
