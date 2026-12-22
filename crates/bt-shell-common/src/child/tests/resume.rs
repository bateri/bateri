//! What bateri's shells do with a program the terminal is to come back with: kablo names it in a
//! file (`KABLO_RUN_FILE`, one argument a line), and the integrated shell starts it as its own
//! job at the first prompt. The scenarios are written once and run on this Mac's shells here and
//! on a server's ([`crate::ssh_wrap`]).

use std::cell::RefCell;

use bt_core::RecordState;

use super::*;

/// Words a run file hands to the program, none of which may be read as shell text.
pub(crate) const WORDS: [&str; 12] = [
    "$(touch pwned-a)",
    "; touch pwned-b",
    "`touch pwned-c`",
    "\"q\" 'r'",
    "",
    "a b  c",
    "*",
    "~",
    "-n",
    "a\\b",
    "$HOME",
    "last",
];

/// The program a run file names: it writes what it was given to `PROBE_OUT`, then ends with 7.
/// `wait` reads a line first and `sleep` only sleeps, for job control.
const PROBE: &str = r#"#!/bin/sh
out=$PROBE_OUT
{
    printf 'run\ncwd=%s\nrunfile=%s\nrc=%s\nhook=%s\nanswer=%s\n' "$PWD" \
        "${KABLO_RUN_FILE-unset}" "${PROBE_RC-unset}" "${PROBE_HOOK-unset}" \
        "${PROBE_ANSWER-unset}"
    case ${1-} in
    wait | sleep) ;;
    *) for word in "$@"; do printf 'arg=[%s]\n' "$word"; done ;;
    esac
} >>"$out"
case ${1-} in
wait)
    echo waiting
    IFS= read -r line
    printf 'read=%s\n' "$line" >>"$out"
    ;;
sleep)
    echo sleeping
    exec sleep 30
    ;;
esac
echo end >>"$out"
exit 7
"#;

/// A home whose startup file asks a question before it goes on, sets a variable there and in a
/// hook of the prompt, shadows the program's name and changes the folder, and the run file that
/// names the program.
pub(crate) struct Fixture {
    pub(crate) root: TempRoot,
    pub(crate) home: PathBuf,
    elsewhere: PathBuf,
    bin: PathBuf,
    out: PathBuf,
    seen: PathBuf,
    run_file: PathBuf,
}

/// The startup file of `shell`: its name in the home and its text. The program is on `PATH`
/// only as this file puts it there, the way a person's startup files do (and `/etc/profile`
/// sets `PATH` anew on some systems).
fn startup(shell: &str) -> (&'static str, &'static str) {
    match shell {
        "zsh" => (
            ".zshrc",
            r#"[ -n "${PROBE_ANSWER-}" ] || read -r "PROBE_ANSWER?ready? "
export PATH="$PROBE_BIN:$PATH"
export PROBE_ANSWER PROBE_RC=yes
[ -e "$PROBE_SEEN" ] || print -r -- "${KABLO_RUN_FILE-unset}" >"$PROBE_SEEN"
bt-probe() { echo function-probe }
alias bt-probe='echo alias-probe'
__probe_hook() { export PROBE_HOOK=yes }
precmd_functions+=(__probe_hook)
cd "$PROBE_ELSEWHERE"
"#,
        ),
        "bash" => (
            ".bash_profile",
            r#"[ -n "${PROBE_ANSWER-}" ] || read -r -p 'ready? ' PROBE_ANSWER
export PATH="$PROBE_BIN:$PATH"
export PROBE_ANSWER PROBE_RC=yes
[ -e "$PROBE_SEEN" ] || printf '%s\n' "${KABLO_RUN_FILE-unset}" >"$PROBE_SEEN"
bt-probe() { echo function-probe; }
alias bt-probe='echo alias-probe'
PROMPT_COMMAND='export PROBE_HOOK=yes'
cd "$PROBE_ELSEWHERE"
"#,
        ),
        "fish" => (
            ".config/fish/config.fish",
            r#"if status is-interactive
    set -q PROBE_ANSWER; or read -P 'ready? ' -g PROBE_ANSWER
    set -gx PROBE_ANSWER $PROBE_ANSWER
    set -gx PROBE_RC yes
    set -gx PATH $PROBE_BIN $PATH
    if not test -e $PROBE_SEEN
        if set -q KABLO_RUN_FILE
            echo $KABLO_RUN_FILE >$PROBE_SEEN
        else
            echo unset >$PROBE_SEEN
        end
    end
    function bt-probe
        echo function-probe
    end
    function __probe_hook --on-event fish_prompt
        set -gx PROBE_HOOK yes
    end
    cd $PROBE_ELSEWHERE
end
"#,
        ),
        // A shell without the integration (`sh`, `dash`).
        _ => (
            ".profile",
            r#"[ -n "${PROBE_ANSWER-}" ] || { printf 'ready? '; read -r PROBE_ANSWER; }
PATH="$PROBE_BIN:$PATH"
export PATH
export PROBE_ANSWER PROBE_RC=yes PROBE_HOOK=yes
[ -e "$PROBE_SEEN" ] || printf '%s\n' "${KABLO_RUN_FILE-unset}" >"$PROBE_SEEN"
alias bt-probe='echo alias-probe'
cd "$PROBE_ELSEWHERE"
"#,
        ),
    }
}

impl Fixture {
    /// The fixture for `shell`, whose run file names `bt-probe` with `words`; `name` tells its
    /// files apart from those of the other tests.
    pub(crate) fn new(name: &str, shell: &str, words: &[&str]) -> Fixture {
        let root = TempRoot::new(&format!("resume-{name}"));
        for dir in ["home", "elsewhere", "bin"] {
            std::fs::create_dir_all(root.0.join(dir)).expect("the fixture's folders");
        }
        let at = |dir: &str| std::fs::canonicalize(root.0.join(dir)).expect("a folder");
        let (home, elsewhere, bin) = (at("home"), at("elsewhere"), at("bin"));
        let probe = bin.join("bt-probe");
        std::fs::write(&probe, PROBE).expect("the program");
        std::fs::set_permissions(&probe, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("executable");
        let (file, text) = startup(shell);
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        std::fs::write(path, text).expect("the startup file");
        let run_file = root.0.join("run");
        let mut run = String::from("bt-probe\n");
        for word in words {
            run.push_str(word);
            run.push('\n');
        }
        std::fs::write(&run_file, run).expect("the run file");
        let out = root.0.join("out");
        let seen = root.0.join("seen");
        Fixture {
            root,
            home,
            elsewhere,
            bin,
            out,
            seen,
            run_file,
        }
    }

    /// What the shell's environment gets beside its own.
    pub(crate) fn env(&self) -> Vec<(&'static str, String)> {
        let text = |path: &Path| path.display().to_string();
        vec![
            ("KABLO_RUN_FILE", text(&self.run_file)),
            ("PROBE_OUT", text(&self.out)),
            ("PROBE_SEEN", text(&self.seen)),
            ("PROBE_ELSEWHERE", text(&self.elsewhere)),
            ("PROBE_BIN", text(&self.bin)),
        ]
    }

    /// What the program wrote, or nothing where it has not run.
    pub(crate) fn said(&self) -> String {
        std::fs::read_to_string(&self.out).unwrap_or_default()
    }

    /// The startup files did not see the run file's name, the file is gone and no word was run.
    pub(crate) fn assert_untouched(&self, name: &str) {
        assert_eq!(
            std::fs::read_to_string(&self.seen).expect("what the startup file saw"),
            "unset\n",
            "{name}: the startup files saw the run file's name"
        );
        assert!(
            !self.run_file.exists(),
            "{name}: the run file is left behind"
        );
        for dir in [&self.home, &self.elsewhere] {
            let made: Vec<_> = std::fs::read_dir(dir)
                .expect("a folder")
                .map(|entry| entry.expect("an entry").file_name())
                .filter(|file| file.to_string_lossy().starts_with("pwned"))
                .collect();
            assert!(made.is_empty(), "{name}: a word was run: {made:?}");
        }
    }

    /// What the program writes of the shell it was started by, up to its arguments.
    pub(crate) fn said_of_the_shell(&self) -> String {
        format!(
            "run\ncwd={}\nrunfile=unset\nrc=yes\nhook=yes\nanswer=yes-please\n",
            self.home.display()
        )
    }
}

fn shows(session: &Session, blocks: &RefCell<Blocks>, text: &str) -> bool {
    screen(session, &mut blocks.borrow_mut())
        .iter()
        .any(|row| row.contains(text))
}

/// The startup file's question is answered, which nothing may have run before.
fn answer_the_startup_file(name: &str, fixture: &Fixture, session: &Session) {
    let blocks = RefCell::new(Blocks::default());
    wait_until(&format!("{name}: the startup file did not ask"), || {
        shows(session, &blocks, "ready?")
    });
    assert_eq!(
        fixture.said(),
        "",
        "{name}: it ran before the startup files were through"
    );
    session.write(b"yes-please\r");
}

fn ended_with(session: &Session, exit: i32) -> bool {
    session.command_records().iter().any(|record| {
        record.text.contains("resum")
            && matches!(record.state, RecordState::Finished { exit: Some(code), .. } if code == exit)
    })
}

/// The scenario of the program's run file: the words reach it as they are, in the folder the
/// shell was started in and with what the startup files set, as a command of its own that the
/// history does not hold, and no later shell runs it again. `shell` is the shell's path, for the
/// one started inside it. `session` shows the dock.
pub(crate) fn brings_the_program_back(
    name: &str,
    shell: &Path,
    fixture: &Fixture,
    session: &Session,
) {
    let blocks = RefCell::new(Blocks::default());
    answer_the_startup_file(name, fixture, session);
    wait_until(&format!("{name}: the program did not run"), || {
        fixture.said().ends_with("end\n")
    });
    let mut expected = fixture.said_of_the_shell();
    for word in WORDS {
        expected.push_str(&format!("arg=[{word}]\n"));
    }
    expected.push_str("end\n");
    assert_eq!(fixture.said(), expected, "{name}");
    fixture.assert_untouched(name);
    assert!(
        shows(session, &blocks, "resuming bt-probe"),
        "{name}: no line says what runs"
    );
    wait_until(
        &format!(
            "{name}: the program is no command that ended with 7: {:?}",
            session.command_records()
        ),
        || ended_with(session, 7),
    );

    // The shell is the person's again. ↑ has nothing to bring back: the program's start is in
    // no history.
    wait_until(&format!("{name}: no prompt after the program"), || {
        let dock = read_dock(session, &blocks);
        dock.status == DockStatus::Live && dock.buffer.is_empty()
    });
    session.write(b"\x1b[AX");
    wait_until(&format!("{name}: the letter is not there"), || {
        read_dock(session, &blocks).buffer.ends_with('X')
    });
    assert_eq!(
        read_dock(session, &blocks).buffer,
        "X",
        "{name}: ↑ brings the resume back"
    );
    session.write(b"\x15");
    // Then ↑ goes to what they typed and nothing before it.
    session.write(b"printf 'after-%s\\n' it\r");
    wait_until(&format!("{name}: no shell after the program"), || {
        shows(session, &blocks, "after-it")
    });
    wait_until(&format!("{name}: no dock after the command"), || {
        read_dock(session, &blocks).buffer.is_empty()
    });
    session.write(b"\x1b[A");
    wait_until(&format!("{name}: ↑ did not bring a command"), || {
        !read_dock(session, &blocks).buffer.is_empty()
    });
    session.write(b"\x1b[AX");
    wait_until(&format!("{name}: the typed letter is not there"), || {
        read_dock(session, &blocks).buffer.ends_with('X')
    });
    assert_eq!(
        read_dock(session, &blocks).buffer,
        "printf 'after-%s\\n' itX",
        "{name}: the history holds the resume"
    );
    session.write(b"\x15");

    // A shell started inside it has nothing to bring back.
    session.write(format!("{} -i\r", shell.display()).as_bytes());
    session.write(b"printf 'in-%s\\n' nested\r");
    wait_until(&format!("{name}: no shell inside"), || {
        shows(session, &blocks, "in-nested")
    });
    session.write(b"exit\r");
    // What is typed while the inner shell is still reading may be lost with it.
    std::thread::sleep(std::time::Duration::from_millis(500));
    session.write(b"printf 'out-%s\\n' again\r");
    wait_until(
        &format!("{name}: the outer shell did not come back"),
        || shows(session, &blocks, "out-again"),
    );
    assert_eq!(fixture.said(), expected, "{name}: it ran again");
}

/// ⌃Z stops the program and `fg` brings it back to the terminal. The run file is `wait`'s.
pub(crate) fn stops_the_program_and_brings_it_back(
    name: &str,
    fixture: &Fixture,
    session: &Session,
) {
    let blocks = RefCell::new(Blocks::default());
    answer_the_startup_file(name, fixture, session);
    wait_until(&format!("{name}: the program did not run"), || {
        shows(session, &blocks, "waiting")
    });
    session.write(b"\x1a");
    // The terminal drops what is typed while it is taking the signal.
    std::thread::sleep(std::time::Duration::from_millis(500));
    // Only a shell answers this: a program that was not stopped would read it as its line.
    session.write(b"printf 'at-%s\\n' prompt\r");
    wait_until(&format!("{name}: no prompt while it is stopped"), || {
        shows(session, &blocks, "at-prompt")
    });
    session.write(b"fg\r");
    // Time for the shell to hand the terminal over, so that what is typed next is the program's.
    std::thread::sleep(std::time::Duration::from_millis(500));
    session.write(b"line-1\r");
    wait_until(
        &format!("{name}: fg did not bring it back: {}", fixture.said()),
        || fixture.said().ends_with("read=line-1\nend\n"),
    );
}

/// ⌃C ends the program and not the shell. The run file is `sleep`'s.
pub(crate) fn interrupts_the_program_and_keeps_the_shell(
    name: &str,
    fixture: &Fixture,
    session: &Session,
) {
    let blocks = RefCell::new(Blocks::default());
    answer_the_startup_file(name, fixture, session);
    wait_until(&format!("{name}: the program did not run"), || {
        shows(session, &blocks, "sleeping")
    });
    session.write(b"\x03");
    session.write(b"printf 'after-%s\\n' it\r");
    wait_until(&format!("{name}: no shell after ⌃C"), || {
        shows(session, &blocks, "after-it")
    });
    assert!(!fixture.said().contains("end\n"), "{name}");
    wait_until(
        &format!(
            "{name}: the interrupted program is no command that ended with 130: {:?}",
            session.command_records()
        ),
        || ended_with(session, 130),
    );
}

/// This Mac's zsh with bateri's wrapper and the dock, its home the fixture's.
fn zsh(fixture: &Fixture) -> Session {
    let wrapper = copy_wrapper(&fixture.root.0);
    let mut env = HashMap::from([
        ("HOME".to_owned(), fixture.home.display().to_string()),
        ("ZDOTDIR".to_owned(), wrapper.display().to_string()),
    ]);
    for (name, value) in fixture.env() {
        env.insert(name.to_owned(), value);
    }
    Session::spawn(
        shell_options(
            (
                "/bin/zsh".to_owned(),
                vec!["-l".to_owned(), "-i".to_owned()],
            ),
            &fixture.home,
            env,
            true,
        ),
        Arc::new(SilentWake),
    )
    .expect("could not open the session")
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_zsh_brings_the_program_back_as_a_command_of_its_own() {
    let fixture = Fixture::new("zsh", "zsh", &WORDS);
    let session = zsh(&fixture);
    brings_the_program_back("zsh", Path::new("/bin/zsh"), &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_zsh_stops_and_resumes_the_program_it_brought_back() {
    let fixture = Fixture::new("zsh-stop", "zsh", &["wait"]);
    let session = zsh(&fixture);
    stops_the_program_and_brings_it_back("zsh", &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_zsh_interrupts_the_program_it_brought_back() {
    let fixture = Fixture::new("zsh-interrupt", "zsh", &["sleep"]);
    let session = zsh(&fixture);
    interrupts_the_program_and_keeps_the_shell("zsh", &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bash_brings_the_program_back_as_a_command_of_its_own() {
    let Some(bash) = bash() else { return };
    let fixture = Fixture::new("bash", "bash", &WORDS);
    let session = spawn_bash_dock(&bash, &fixture.home, &fixture.env());
    brings_the_program_back("bash", &bash.path, &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bash_stops_and_resumes_the_program_it_brought_back() {
    let Some(bash) = bash() else { return };
    let fixture = Fixture::new("bash-stop", "bash", &["wait"]);
    let session = spawn_bash_dock(&bash, &fixture.home, &fixture.env());
    stops_the_program_and_brings_it_back("bash", &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bash_interrupts_the_program_it_brought_back() {
    let Some(bash) = bash() else { return };
    let fixture = Fixture::new("bash-interrupt", "bash", &["sleep"]);
    let session = spawn_bash_dock(&bash, &fixture.home, &fixture.env());
    interrupts_the_program_and_keeps_the_shell("bash", &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_fish_brings_the_program_back_as_a_command_of_its_own() {
    let Some(fish) = fish() else { return };
    let fixture = Fixture::new("fish", "fish", &WORDS);
    let session = spawn_fish(&fish, &fixture.home, Some("/a"), &fixture.env());
    brings_the_program_back("fish", &fish.path, &fixture, &session);
    session.shutdown();
}

/// fish runs the program as its init command, whose status is what the first prompt sees.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_fish_prompt_after_the_program_has_its_status() {
    let Some(fish) = fish() else { return };
    let fixture = Fixture::new("fish-status", "fish", &WORDS);
    let session = spawn_fish(&fish, &fixture.home, Some("/a"), &fixture.env());
    let blocks = RefCell::new(Blocks::default());
    answer_the_startup_file("fish", &fixture, &session);
    wait_until("the program is no command that ended with 7", || {
        ended_with(&session, 7)
    });
    session.write(b"echo status-after=$status\r");
    wait_until("the prompt forgot the program's status", || {
        shows(&session, &blocks, "status-after=7")
    });
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_fish_stops_and_resumes_the_program_it_brought_back() {
    let Some(fish) = fish() else { return };
    let fixture = Fixture::new("fish-stop", "fish", &["wait"]);
    let session = spawn_fish(&fish, &fixture.home, Some("/a"), &fixture.env());
    stops_the_program_and_brings_it_back("fish", &fixture, &session);
    session.shutdown();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_fish_interrupts_the_program_it_brought_back() {
    let Some(fish) = fish() else { return };
    let fixture = Fixture::new("fish-interrupt", "fish", &["sleep"]);
    let session = spawn_fish(&fish, &fixture.home, Some("/a"), &fixture.env());
    interrupts_the_program_and_keeps_the_shell("fish", &fixture, &session);
    session.shutdown();
}
