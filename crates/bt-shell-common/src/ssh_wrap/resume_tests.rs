//! How Claude Code's conversation is brought back after a restart: the hook's script
//! (`agents/claude/resume`) and what `wrap/claude` tells it, run for real with `sh` and
//! stand-in programs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use kablo_bateri::paths;
use kablo_proto::program_status::base64_encode;

use crate::child::tests::write_program;
use crate::digest::sha256_hex;
use crate::program::reply::REPLIERS;
use crate::settings::TempRoot;

use super::{CLAUDE_WRAPPER, CLAUDE_WRAPPER_PATH, RESUME_PATH, RESUME_SCRIPT};

const TOKEN: &str = "Zm9yLXRoZS10ZXN0LW9ubHktbm90LWEtcmVhbC10b2s";
const ID: &str = "0f8b2c1e-1234-4abc-9def-0123456789ab";

/// What Claude Code writes to a hook's standard input, with an escaped look-alike of the key
/// inside a string before it.
fn hook_input() -> String {
    format!(
        r#"{{"last_assistant_message":"say \"session_id\":\"11111111-1111-4111-8111-111111111111\"","session_id":"{ID}","hook_event_name":"Stop"}}"#
    )
}

/// A machine's folder of bateri's files with the resume script and the wrapper in it, and
/// stand-in programs on a `PATH` of its own.
struct Machine {
    _root: TempRoot,
    home: PathBuf,
    shell: PathBuf,
    bin: PathBuf,
}

/// What a run said and how it ended.
struct Ran {
    out: String,
    err: String,
    status: Option<i32>,
}

impl Machine {
    fn new(name: &str) -> Machine {
        let root = TempRoot::new(name);
        let home = std::fs::canonicalize(&root.0).expect("root").join("home");
        let shell = home.join(format!("{}/{}", paths::DIR, paths::SHELL));
        let bin = home.join("fakebin");
        for dir in [&shell.join("wrap"), &shell.join("agents/claude"), &bin] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        std::fs::write(shell.join(RESUME_PATH), RESUME_SCRIPT).expect("the script");
        std::fs::write(shell.join(CLAUDE_WRAPPER_PATH), CLAUDE_WRAPPER).expect("the wrapper");
        Machine {
            _root: root,
            home,
            shell,
            bin,
        }
    }

    fn program(&self, name: &str, body: &str) {
        write_program(&self.bin.join(name), &format!("#!/bin/sh\n{body}"));
    }

    /// The terminal the report is written to: a file, which holds what was written.
    fn tty(&self) -> PathBuf {
        let tty = self.home.join("tty");
        std::fs::write(&tty, b"").expect("a terminal");
        tty
    }

    fn run(&self, words: &[&Path], path: &str, vars: &[(&str, &str)], input: &str) -> Ran {
        let mut child = Command::new("/bin/sh")
            .args(words)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", path)
            .envs(vars.iter().copied())
            .current_dir(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("the input is read whatever the script does");
        let output = child.wait_with_output().expect("the script ended");
        Ran {
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: output.status.code(),
        }
    }

    /// The hook's script with `vars`, the stand-ins first on the `PATH`.
    fn resume(&self, vars: &[(&str, &str)], input: &str) -> Ran {
        let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.bin.display());
        self.run(&[&self.shell.join(RESUME_PATH)], &path, vars, input)
    }
}

/// The report the protocol asks for: the pairs, then the SHA-256 of them and the token.
fn report(body: &str) -> Vec<u8> {
    let mac = sha256_hex(format!("{body}:{TOKEN}").as_bytes());
    format!("\x1b]7577;{body}:mac={mac}\x1b\\").into_bytes()
}

fn encoded(words: &[&str]) -> String {
    let words: Vec<String> = words.iter().map(|w| base64_encode(w.as_bytes())).collect();
    words.join(",")
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_report_brings_the_conversation_back_with_the_flags_the_wrapper_kept() {
    let machine = Machine::new("resume-report");
    machine.program("date", "echo 1700000000\n");
    let tty = machine.tty();
    let tty_text = tty.display().to_string();
    let ran = machine.resume(
        &[
            ("OSC7577_TOKEN", TOKEN),
            ("BATERI_CLAUDE_PID", "4242"),
            ("BATERI_CLAUDE_TTY", &tty_text),
            ("CLAUDE_PROJECT_DIR", "/work/a project"),
            ("BATERI_CLAUDE_FLAGS", "--model\nopus\n--agent=a b\n"),
        ],
        &hook_input(),
    );
    assert_eq!(
        (ran.status, ran.out.as_str(), ran.err.as_str()),
        (Some(0), "", "")
    );
    let wrapper = format!("{}/.local/share/bateri/shell/wrap/claude", {
        machine.home.display()
    });
    let argv = encoded(&[
        "sh",
        &wrapper,
        "claude",
        "--resume",
        ID,
        "--model",
        "opus",
        "--agent=a b",
    ]);
    let cwd = encoded(&["/work/a project"]);
    assert_eq!(
        std::fs::read(&tty).expect("the terminal"),
        report(&format!("pid=4242:time=1700000000:argv={argv}:cwd={cwd}"))
    );

    // Without a project directory the report names the directory the hook runs in.
    let tty = machine.tty();
    let ran = machine.resume(
        &[
            ("OSC7577_TOKEN", TOKEN),
            ("BATERI_CLAUDE_PID", "7"),
            ("BATERI_CLAUDE_TTY", &tty_text),
        ],
        &hook_input(),
    );
    assert_eq!(ran.status, Some(0), "{}", ran.err);
    let argv = encoded(&["sh", &wrapper, "claude", "--resume", ID]);
    let cwd = encoded(&[&machine.home.display().to_string()]);
    assert_eq!(
        std::fs::read(&tty).expect("the terminal"),
        report(&format!("pid=7:time=1700000000:argv={argv}:cwd={cwd}"))
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_session_in_which_nothing_was_said_comes_back_as_a_new_one() {
    let machine = Machine::new("resume-empty");
    machine.program("date", "echo 1700000000\n");
    let transcript = machine.home.join("a conversation.jsonl");
    let input = format!(
        r#"{{"session_id":"{ID}","transcript_path":"{}","hook_event_name":"SessionStart"}}"#,
        transcript.display()
    );
    let wrapper = format!(
        "{}/.local/share/bateri/shell/wrap/claude",
        machine.home.display()
    );
    let cwd = encoded(&[&machine.home.display().to_string()]);
    let said = |words: &[&str]| {
        report(&format!(
            "pid=7:time=1700000000:argv={}:cwd={cwd}",
            encoded(words)
        ))
    };
    let run = || {
        let tty = machine.tty();
        let ran = machine.resume(
            &[
                ("OSC7577_TOKEN", TOKEN),
                ("BATERI_CLAUDE_PID", "7"),
                ("BATERI_CLAUDE_TTY", &tty.display().to_string()),
                ("BATERI_CLAUDE_FLAGS", "--model\nopus\n"),
            ],
            &input,
        );
        assert_eq!((ran.status, ran.err.as_str()), (Some(0), ""), "{}", ran.out);
        std::fs::read(&tty).expect("the terminal")
    };
    // Claude Code has no transcript of it, so `--resume` of it would fail.
    assert_eq!(run(), said(&["sh", &wrapper, "claude", "--model", "opus"]));
    std::fs::write(&transcript, "{}\n").expect("the transcript");
    assert_eq!(
        run(),
        said(&["sh", &wrapper, "claude", "--resume", ID, "--model", "opus"])
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn nothing_is_said_without_a_token_a_terminal_or_a_session() {
    let machine = Machine::new("resume-silent");
    let tty = machine.tty();
    let tty_text = tty.display().to_string();
    let full = [
        ("OSC7577_TOKEN", TOKEN),
        ("BATERI_CLAUDE_PID", "4242"),
        ("BATERI_CLAUDE_TTY", tty_text.as_str()),
    ];
    let with = |name: &'static str, value: Option<&'static str>| {
        let mut vars: Vec<(&str, &str)> = full.to_vec();
        vars.retain(|(known, _)| *known != name);
        if let Some(value) = value {
            vars.push((name, value));
        }
        vars
    };
    let input = hook_input();
    for (vars, input) in [
        (with("OSC7577_TOKEN", None), input.as_str()),
        (with("BATERI_CLAUDE_PID", None), &input),
        (with("BATERI_CLAUDE_PID", Some("1; reboot")), &input),
        (with("BATERI_CLAUDE_TTY", None), &input),
        (with("BATERI_CLAUDE_TTY", Some("/no/such/device")), &input),
        (with("", None), r#"{"session_id":"abc"}"#),
        (with("", None), "not json at all"),
        (with("", None), ""),
    ] {
        let ran = machine.resume(&vars, input);
        assert_eq!(
            (ran.status, ran.out.as_str(), ran.err.as_str()),
            (Some(0), "", ""),
            "{vars:?} {input}"
        );
        assert!(
            std::fs::read(&tty).expect("the terminal").is_empty(),
            "{vars:?} {input}"
        );
    }
}

/// The real program `name`, for a stand-in to hand over to.
fn real(name: &str) -> Option<String> {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .map(|dir| format!("{dir}/{name}"))
        .find(|path| Path::new(path).exists())
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_token_is_on_no_command_line() {
    let machine = Machine::new("resume-ps");
    let log = machine.home.join("argv.log");
    let seen = machine.home.join("ps.log");
    // Every program the script runs is a stand-in that writes down its command line, and the
    // one that is handed the token writes down the process table while the pipeline runs.
    let table = match real("ps") {
        Some(ps) => format!("{ps} -A -ww -o args="),
        None => format!(
            "{} /proc/[0-9]*/cmdline | {} '\\0' ' '",
            real("cat").expect("cat"),
            real("tr").expect("tr")
        ),
    };
    let names = [
        "cat",
        "grep",
        "head",
        "base64",
        "tr",
        "date",
        "shasum",
        "sha256sum",
    ];
    for name in names {
        let Some(real) = real(name) else {
            continue;
        };
        let look = if name.ends_with("sum") || name == "shasum" {
            format!("{{ {table}; }} >> '{}' 2>/dev/null\n", seen.display())
        } else {
            String::new()
        };
        machine.program(
            name,
            &format!(
                "printf '%s\\n' \"{name} $*\" >> '{}'\n{look}exec {real} \"$@\"\n",
                log.display()
            ),
        );
    }
    let tty = machine.tty();
    let ran = machine.run(
        &[&machine.shell.join(RESUME_PATH)],
        &machine.bin.display().to_string(),
        &[
            ("OSC7577_TOKEN", TOKEN),
            ("BATERI_CLAUDE_PID", "4242"),
            ("BATERI_CLAUDE_TTY", &tty.display().to_string()),
        ],
        &hook_input(),
    );
    assert_eq!((ran.status, ran.err.as_str()), (Some(0), ""));
    // The token did reach the hash, or the report's `mac` would not be of it.
    let written = String::from_utf8(std::fs::read(&tty).expect("the terminal")).expect("text");
    let body = written
        .strip_prefix("\x1b]7577;")
        .and_then(|rest| rest.split_once(":mac="))
        .expect("a report")
        .0;
    assert_eq!(written.as_bytes(), report(body));
    let command_lines = std::fs::read_to_string(&log).expect("the command lines");
    assert!(command_lines.contains("base64"), "{command_lines}");
    assert!(!command_lines.contains(TOKEN), "{command_lines}");
    let table = std::fs::read_to_string(&seen).expect("the process table");
    assert!(table.contains("sum"), "the table saw the pipeline: {table}");
    assert!(!table.contains(TOKEN), "{table}");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_conversation_of_another_account_comes_back_to_that_account() {
    let machine = Machine::new("resume-account");
    machine.program("date", "echo 1700000000\n");
    machine.program("claude", "printf '%s' \"${CLAUDE_CONFIG_DIR-unset}|$*\"\n");
    let run = |folder: &str| {
        let tty = machine.tty();
        let ran = machine.resume(
            &[
                ("OSC7577_TOKEN", TOKEN),
                ("BATERI_CLAUDE_PID", "7"),
                ("BATERI_CLAUDE_TTY", &tty.display().to_string()),
                ("CLAUDE_CONFIG_DIR", folder),
            ],
            &hook_input(),
        );
        assert_eq!((ran.status, ran.err.as_str()), (Some(0), ""), "{}", ran.out);
        std::fs::read(&tty).expect("the terminal")
    };
    let wrapper = machine.shell.join(CLAUDE_WRAPPER_PATH);
    let wrapper = wrapper.display().to_string();
    let words = [
        "sh",
        &wrapper,
        "CLAUDE_CONFIG_DIR=/home/me/.claude work",
        "claude",
        "--resume",
        ID,
    ];
    let cwd = encoded(&[&machine.home.display().to_string()]);
    assert_eq!(
        run("/home/me/.claude work"),
        report(&format!(
            "pid=7:time=1700000000:argv={}:cwd={cwd}",
            encoded(&words)
        ))
    );
    // Another folder from another directory: better none than the wrong account's.
    assert_eq!(run("accounts/work"), b"");

    // The wrapper takes the words as they were reported.
    let path = format!("{}:/usr/bin:/bin", machine.bin.display());
    let words: Vec<&Path> = words[1..].iter().map(Path::new).collect();
    let ran = machine.run(&words, &path, &[], "");
    assert_eq!(
        (ran.status, ran.out),
        (Some(0), format!("/home/me/.claude work|--resume {ID}")),
        "{}",
        ran.err
    );
}

/// What a stand-in `claude` says of what the wrapper told it: the process it is, and the three
/// names, or that one is not there.
const SAYS: &str = "printf 'self=%s\\n' \"$$\"\n\
    printf 'pid=%s\\n' \"${BATERI_CLAUDE_PID-unset}\"\n\
    printf 'tty=%s\\n' \"${BATERI_CLAUDE_TTY-unset}\"\n\
    printf 'flags=%s' \"${BATERI_CLAUDE_FLAGS-unset}\"\n";

impl Machine {
    /// `sh wrap/claude claude WORDS...` with the stand-ins first, and `vars` as inherited.
    fn wrapper(&self, words: &[&str], vars: &[(&str, &str)]) -> Ran {
        let wrapper = self.shell.join(CLAUDE_WRAPPER_PATH);
        let claude = self.bin.join("claude");
        let mut args: Vec<&Path> = vec![&wrapper, &claude];
        args.extend(words.iter().map(Path::new));
        let path = format!("{}:/usr/bin:/bin", self.bin.display());
        self.run(&args, &path, vars, "")
    }
}

/// The lines a stand-in `claude` said, without its own pid; its pid and the hook's.
fn said(ran: &Ran) -> (String, String, String) {
    assert_eq!(ran.status, Some(0), "{}", ran.err);
    let mut lines = ran.out.lines();
    let own = lines.next().expect("self").replace("self=", "");
    let pid = lines.next().expect("pid").replace("pid=", "");
    (own, pid, lines.collect::<Vec<_>>().join("\n"))
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_wrapper_tells_the_hook_its_process_its_terminal_and_the_flags_it_keeps() {
    let machine = Machine::new("resume-wrap");
    std::fs::write(machine.shell.join("agents/claude.json"), "{}").expect("the hook");
    machine.program("tty", "echo /dev/ttys999\n");
    machine.program("claude", SAYS);

    let ran = machine.wrapper(
        &[
            "--model",
            "opus",
            "--verbose",
            "--permission-mode=plan",
            "--add-dir",
            "/x",
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
            "--agent",
            "a b",
            "--model=sonnet",
            "--agent=",
            "--permission-mode",
            "",
            "fix it",
            "--",
            "--model",
            "no",
        ],
        &[],
    );
    let (own, pid, rest) = said(&ran);
    assert_eq!(pid, own, "`exec` keeps the pid");
    assert_eq!(
        rest,
        "tty=/dev/ttys999\n\
         flags=--model\nopus\n--permission-mode=plan\n--dangerously-skip-permissions\n\
         --allow-dangerously-skip-permissions\n--agent\na b\n--model=sonnet"
    );

    // Where the tools were narrowed, what widens what Claude may do without asking is not kept
    // either.
    for narrowed in [
        &["--disallowedTools", "Bash"][..],
        &["--disallowed-tools=Bash"],
        &["--tools", "Read"],
        &["--tools="],
    ] {
        let mut words = vec![
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
            "--permission-mode",
            "bypassPermissions",
            "--permission-mode=acceptEdits",
            "--permission-mode",
            "auto",
            "--permission-mode=bypassPermissions",
            "--permission-mode",
            "plan",
            "--model",
            "opus",
        ];
        words.extend_from_slice(narrowed);
        let (_, _, rest) = said(&machine.wrapper(&words, &[]));
        assert_eq!(
            rest, "tty=/dev/ttys999\nflags=--permission-mode\nplan\n--model\nopus",
            "{narrowed:?}"
        );
    }

    // What an outer Claude left in the environment is not passed on to one that reports
    // nothing: a `-p` run, the person's own `--settings`, no terminal, the hook switched off.
    let inherited = [
        ("BATERI_CLAUDE_PID", "1"),
        ("BATERI_CLAUDE_TTY", "/dev/outer"),
        ("BATERI_CLAUDE_FLAGS", "--model"),
    ];
    let nothing = "tty=unset\nflags=unset";
    for words in [
        &["-p", "hi"][..],
        &["--print", "hi"],
        &["--settings", "{}"],
        &["--settings={}"],
    ] {
        let (_, pid, rest) = said(&machine.wrapper(words, &inherited));
        assert_eq!(
            (pid.as_str(), rest.as_str()),
            ("unset", nothing),
            "{words:?}"
        );
    }
    machine.program("tty", "echo 'not a tty'\nexit 1\n");
    let (_, pid, rest) = said(&machine.wrapper(&[], &inherited));
    assert_eq!((pid.as_str(), rest.as_str()), ("unset", nothing), "no tty");
    machine.program("tty", "echo /dev/ttys999\n");
    std::fs::remove_file(machine.shell.join("agents/claude.json")).expect("switched off");
    let (_, pid, rest) = said(&machine.wrapper(&[], &inherited));
    assert_eq!((pid.as_str(), rest.as_str()), ("unset", nothing), "no hook");
}

/// The hook, the report it sends and the file it is read from name the same places.
#[test]
fn the_hook_and_the_report_name_the_files_the_app_writes() {
    let shell = format!("$HOME/{}/{}", paths::DIR, paths::SHELL);
    assert!(
        REPLIERS[0].hook.contains(&format!("{shell}/{RESUME_PATH}")),
        "{}",
        REPLIERS[0].hook
    );
    assert!(
        RESUME_SCRIPT.contains(&format!("{shell}/{CLAUDE_WRAPPER_PATH}")),
        "the report runs the wrapper where it is written"
    );
}
