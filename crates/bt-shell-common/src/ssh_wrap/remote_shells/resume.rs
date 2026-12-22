//! A server's shell and the program its terminal is to come back with: the same scenarios as on
//! this Mac ([`crate::child::tests::resume`]), and the start the bootstrap makes itself where no
//! integration would read the run file.

use std::cell::RefCell;

use super::*;
use crate::child::tests::resume::{
    Fixture, WORDS, brings_the_program_back, interrupts_the_program_and_keeps_the_shell,
    stops_the_program_and_brings_it_back,
};

/// The server's shell `name` in a pane that shows its dock, with the fixture's run file in the
/// environment the terminal starts it with; `None` (and a line that says why) where the shell is
/// not on this machine.
fn resumed(name: &str, fixture: &Fixture) -> Option<(PathBuf, Session)> {
    let Some(shell) = which(name) else {
        println!("SKIPPED: {name} is not installed");
        return None;
    };
    if name == "bash"
        && !crate::child::bash_version(&shell).is_some_and(crate::child::BashVersion::integrates)
    {
        println!("SKIPPED: this bash is older than the integration's 4.4");
        return None;
    }
    let session = sshd_with(&shell, &fixture.home, &fixture.env(), true);
    Some((shell, session))
}

fn brings_back(name: &str) {
    let fixture = Fixture::new(&format!("remote-{name}"), name, &WORDS);
    let Some((shell, session)) = resumed(name, &fixture) else {
        return;
    };
    brings_the_program_back(name, &shell, &fixture, &session);
    close(&session);
}

fn stops_and_goes_on(name: &str) {
    let fixture = Fixture::new(&format!("remote-{name}-stop"), name, &["wait"]);
    let Some((_, session)) = resumed(name, &fixture) else {
        return;
    };
    stops_the_program_and_brings_it_back(name, &fixture, &session);
    close(&session);
}

fn interrupts(name: &str) {
    let fixture = Fixture::new(&format!("remote-{name}-interrupt"), name, &["sleep"]);
    let Some((_, session)) = resumed(name, &fixture) else {
        return;
    };
    interrupts_the_program_and_keeps_the_shell(name, &fixture, &session);
    close(&session);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_servers_zsh_brings_the_program_back_as_a_command_of_its_own() {
    brings_back("zsh");
    stops_and_goes_on("zsh");
    interrupts("zsh");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_servers_bash_brings_the_program_back_as_a_command_of_its_own() {
    brings_back("bash");
    stops_and_goes_on("bash");
    interrupts("bash");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_servers_fish_brings_the_program_back_as_a_command_of_its_own() {
    brings_back("fish");
    stops_and_goes_on("fish");
    interrupts("fish");
}

/// What a server's login shell gets when the bootstrap starts the program itself: a plain shell
/// follows it, which no integration draws. `hook` is what the program sees of a hook of the
/// prompt, which no prompt ran for where the startup file only registers it.
fn plain(fixture: &Fixture, shell: &Path, session: &Session, hook: &str) {
    let blocks = RefCell::new(Blocks::default());
    let shows = |text: &str| {
        screen(session, &mut blocks.borrow_mut())
            .iter()
            .any(|row| row.contains(text))
    };
    let name = shell.display();
    wait_until(&format!("{name}: the startup file did not ask"), || {
        shows("ready?")
    });
    assert_eq!(
        fixture.said(),
        "",
        "{name}: it ran before the startup files"
    );
    session.write(b"yes-please\r");
    wait_until(&format!("{name}: the program did not run"), || {
        fixture.said().ends_with("end\n")
    });
    let mut expected = fixture
        .said_of_the_shell()
        .replace("hook=yes", &format!("hook={hook}"));
    for word in WORDS {
        expected.push_str(&format!("arg=[{word}]\n"));
    }
    expected.push_str("end\n");
    assert_eq!(fixture.said(), expected, "{name}");
    assert!(shows("resuming bt-probe"), "{name}: no line says what runs");
    fixture.assert_untouched(&name.to_string());
    // The login shell that follows reads the startup file again, which changes the folder: that
    // the program was not started there is the bootstrap's doing.
    session.write(b"printf 'at-%s\\n' \"${PWD##*/}\"\r");
    wait_until(&format!("{name}: no shell after the program"), || {
        shows("at-elsewhere")
    });
    assert_eq!(fixture.said(), expected, "{name}: it ran again");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_without_the_integration_starts_the_program_behind_its_startup_files() {
    let Some(shell) = which("dash") else {
        println!("SKIPPED: dash is not installed");
        return;
    };
    let fixture = Fixture::new("remote-dash", "dash", &WORDS);
    let session = sshd(&shell, &fixture.home, &fixture.env());
    plain(&fixture, &shell, &session, "yes");
    close(&session);

    // ⌃C is the program's: the shell that follows it is the person's.
    let fixture = Fixture::new("remote-dash-interrupt", "dash", &["sleep"]);
    let session = sshd(&shell, &fixture.home, &fixture.env());
    let blocks = RefCell::new(Blocks::default());
    let shows = |text: &str| {
        screen(&session, &mut blocks.borrow_mut())
            .iter()
            .any(|row| row.contains(text))
    };
    wait_until("dash: the startup file did not ask", || shows("ready?"));
    session.write(b"yes-please\r");
    wait_until("dash: the program did not run", || shows("sleeping"));
    session.write(b"\x03");
    session.write(b"printf 'after-%s\\n' it\r");
    wait_until("dash: no shell after ⌃C", || shows("after-it"));
    assert!(!fixture.said().contains("end\n"));
    close(&session);
}

/// Files a server has from before a program could be brought back: the run file is not left to
/// a script that is not there.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_whose_files_have_no_resume_script_still_starts_the_program() {
    let Some(shell) = which("zsh") else {
        println!("SKIPPED: zsh is not installed");
        return;
    };
    let fixture = Fixture::new("remote-old-files", "zsh", &WORDS);
    let extra = fixture.env();
    super::super::seed_files(&shell, &fixture.home, &extra, None);
    let script = fixture
        .home
        .join(".local/share/bateri/shell/zsh/resume.zsh");
    std::fs::remove_file(&script).expect("the files of before had no resume script");
    let session = sshd_with_seeded(&shell, &fixture.home, &extra, false);
    plain(&fixture, &shell, &session, "unset");
    close(&session);
}
