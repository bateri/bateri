use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;
use crate::settings::TempRoot;

/// A package of four binaries (one per target) that are the same script, and
/// the list of their sums.
fn package(root: &Path, version: &str, body: &str) -> Bundle {
    let dir = root.join("kablo");
    std::fs::create_dir_all(&dir).expect("package dir");
    let mut sums = String::new();
    for target in Target::ALL {
        let name = install::artifact_name(version, target).expect("name");
        std::fs::write(dir.join(&name), body).expect("binary");
        sums.push_str(&format!("{}  {name}\n", sha256_hex(body.as_bytes())));
    }
    sums.push_str(&format!("{}  LICENSE\n", sha256_hex(b"license")));
    std::fs::write(dir.join(install::CHECKSUMS), &sums).expect("sums");
    Bundle::open(&dir).expect("a package")
}

/// The ids of terminals, as the ledger would hand them over.
fn ids(names: &[&str]) -> Vec<SessionId> {
    names
        .iter()
        .map(|name| SessionId::new(name).expect("an id"))
        .collect()
}

/// A kablo that is a script: it says its version the way the real one does.
const KABLO: &str = "#!/bin/sh\necho \"version=0.2.0 wire_min=1 wire_max=2\"\n";

/// A channel that runs the scripts for real with `sh`, in a directory that
/// stands for the server's home, and counts what it was asked.
struct Home {
    dir: PathBuf,
    calls: RefCell<Vec<String>>,
    /// Corrupts the bytes on their way (a bad link).
    damage: bool,
    /// What `uname` says instead of the machine's own.
    uname: Option<&'static str>,
    /// Said before every script: a limit on the size of a file makes the write fail.
    prefix: &'static str,
}

impl Home {
    fn new(dir: &Path) -> Home {
        Home {
            dir: dir.to_owned(),
            calls: RefCell::new(Vec::new()),
            damage: false,
            uname: None,
            prefix: "",
        }
    }

    fn installed(&self, version: &str) -> PathBuf {
        self.dir
            .join(format!(".local/share/bateri/kablo/{version}/kablo"))
    }

    fn uploads(&self) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|script| script.contains("cat >"))
            .count()
    }
}

impl Channel for Home {
    fn run(&self, script: &str, input: &[u8]) -> io::Result<Reply> {
        self.calls.borrow_mut().push(script.to_owned());
        if let Some(words) = self.uname
            && script == install::UNAME_COMMAND
        {
            return Ok(Reply {
                status: Some(0),
                out: format!("{words}\n"),
                err: String::new(),
            });
        }
        let mut bytes = input.to_vec();
        if self.damage
            && let Some(first) = bytes.first_mut()
        {
            *first ^= 1;
        }
        // The server's side: `sh -c <script>` in the home directory, which is the home the script
        // writes the shells' files to (the test machine's own must never be written to).
        let command = format!("sh -c {}", sq(&format!("{}{script}", self.prefix)));
        let dir = sq(&self.dir.to_string_lossy());
        let reply = run_command(
            &[
                "sh".into(),
                "-c".into(),
                format!("cd {dir} && HOME={dir} SHELL=/bin/zsh {command}"),
            ],
            &bytes,
            Duration::from_secs(20),
        )?;
        Ok(reply)
    }
}

#[test]
fn sha256_is_the_standard_one() {
    for (text, sum) in [
        (
            "",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            "abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
    ] {
        assert_eq!(sha256_hex(text.as_bytes()), sum, "{text:?}");
    }
    // Lengths around the padding's edge: 55 and 56 bytes need one and two blocks.
    assert_eq!(
        sha256_hex(&[b'a'; 55]),
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
    );
    assert_eq!(
        sha256_hex(&[b'a'; 56]),
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
    );
    assert_eq!(
        sha256_hex(&vec![b'a'; 1_000_000]),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn the_package_names_its_version_and_hands_out_files_that_are_the_lists() {
    let root = TempRoot::new("kablo-bundle");
    let bundle = package(&root.0, "0.2.0", KABLO);
    assert_eq!(bundle.version(), "0.2.0");
    assert_eq!(
        bundle.remote_path(),
        ".local/share/bateri/kablo/0.2.0/kablo"
    );
    for target in Target::ALL {
        let artifact = bundle.artifact(target).expect("every target");
        assert_eq!(artifact.name, format!("kablo-0.2.0-{}", target.triple()));
        assert_eq!(bundle.read(&artifact).expect("whole"), KABLO.as_bytes());
    }
    // A file that is not what the list says is not handed out.
    let artifact = bundle.artifact(Target::LinuxX86_64).expect("artifact");
    std::fs::write(&artifact.path, "swapped").expect("write");
    let error = bundle.read(&artifact).expect_err("a different file");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn the_version_is_the_names_not_the_one_this_build_links() {
    let sum = sha256_hex(b"x");
    let triples = |version: &str| -> String {
        Target::ALL
            .iter()
            .map(|t| format!("{sum}  kablo-{version}-{}\n", t.triple()))
            .collect()
    };
    let dir = Path::new("/nowhere");
    let bundle = Bundle::from_sums(dir, &triples("9.8.7-rc.1")).expect("a package");
    assert_eq!(bundle.version(), "9.8.7-rc.1");
    // `sha256sum -b` marks binary files with a star.
    let starred = triples("0.3.0").replace("  kablo", " *kablo");
    assert_eq!(
        Bundle::from_sums(dir, &starred).expect("starred").version(),
        "0.3.0"
    );
    // Two versions are not a package.
    let mixed = format!("{}{}", triples("0.2.0"), triples("0.3.0"));
    assert!(Bundle::from_sums(dir, &mixed).is_err());
    // No binary, no package; a line that is not a sum is skipped.
    assert!(Bundle::from_sums(dir, &format!("{sum}  LICENSE\nnot a sum\n")).is_err());
    assert!(Bundle::from_sums(dir, "").is_err());
    // A sum of the wrong length is not one.
    assert!(Bundle::from_sums(dir, "abc  kablo-0.2.0-aarch64-apple-darwin\n").is_err());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_first_connection_writes_kablo_and_the_next_finds_it() {
    let root = TempRoot::new("kablo-install");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");

    let first = ensure(&home, &bundle).expect("installed");
    assert!(first.fresh, "written now");
    assert_eq!(first.version, "0.2.0");
    assert_eq!(first.path, ".local/share/bateri/kablo/0.2.0/kablo");
    let file = home.installed("0.2.0");
    assert_eq!(std::fs::read(&file).expect("the file"), KABLO.as_bytes());
    let mode = std::fs::metadata(&file)
        .expect("metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o755, 0o755, "runnable");
    // Nothing of the temporary name stays.
    let left: Vec<_> = std::fs::read_dir(file.parent().expect("dir"))
        .expect("dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["kablo"]);
    assert_eq!(home.uploads(), 1);

    // The second time the sum is the same: nothing is written.
    let second = ensure(&home, &bundle).expect("found");
    assert!(!second.fresh);
    assert_eq!(home.uploads(), 1, "no second upload");
    assert_eq!(std::fs::read(&file).expect("the file"), KABLO.as_bytes());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_shells_files_go_with_the_look_for_kablo_and_cost_no_call_of_their_own() {
    let root = TempRoot::new("kablo-files");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    let shell = home.dir.join(".local/share/bateri/shell");
    let written = |name: &str| std::fs::read_to_string(shell.join(name)).expect(name);

    // A server that has kablo already: one `uname`, one look — and the files.
    ensure(&home, &bundle).expect("installed");
    let calls = home.calls.borrow().len();
    std::fs::remove_dir_all(&shell).expect("start again");
    ensure(&home, &bundle).expect("found");
    assert_eq!(
        home.calls.borrow().len() - calls,
        2,
        "the same two calls (`uname` and the look) when the files are all that was missing"
    );
    for name in [
        "bash/dock.bash",
        "bash/complete.bash",
        "fish/dock.fish",
        "fish/complete.fish",
        "zsh/dock.zsh",
        "zsh/complete.zsh",
        "boot.sh",
        "zsh/.zshenv",
    ] {
        assert!(!written(name).is_empty(), "{name}");
    }
    // The agent's command knows where kablo is: the place `ensure` found.
    assert!(
        written("bin/bateri").contains(".local/share/bateri/kablo/0.2.0/kablo"),
        "the agent's command lost kablo's place"
    );
    // The command is the one that can be run, the files are the owner's.
    let mode = |name: &str| {
        std::fs::metadata(shell.join(name))
            .expect(name)
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("bin/bateri"), 0o700);
    assert_eq!(mode("bash/dock.bash"), 0o600);
    // The files do not touch the look: kablo is found and not written again.
    assert_eq!(home.uploads(), 1);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_at_level_off_gets_the_window_files_and_no_command() {
    let root = TempRoot::new("kablo-files-off");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    let shell = home.dir.join(".local/share/bateri/shell");

    // The command is there from an earlier call; the level is off now and the next call takes it.
    ensure(&home, &bundle).expect("installed");
    assert!(shell.join("bin/bateri").is_file());
    ensure_for(&home, &bundle, false).expect("found");
    assert!(!shell.join("bin/bateri").exists(), "the command stayed");
    // What the window's own panes read is still there, and kablo is not written again.
    assert!(shell.join("boot.sh").is_file());
    assert_eq!(home.uploads(), 1);
    // Written alone, as the ledger path does, the same.
    let installed = ensure(&home, &bundle).expect("found");
    assert!(shell.join("bin/bateri").is_file());
    put_files(&home, &installed, false);
    assert!(
        !shell.join("bin/bateri").exists(),
        "put_files left the command"
    );
    put_files(&home, &installed, true);
    assert!(shell.join("bin/bateri").is_file());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_binary_that_is_there_and_is_not_the_packages_is_left_alone() {
    let root = TempRoot::new("kablo-differs");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let mut home = Home::new(&root.0.join("home"));
    // A Linux binary is not signed: its sum is its identity.
    home.uname = Some("Linux x86_64");
    let file = home.installed("0.2.0");
    std::fs::create_dir_all(file.parent().expect("dir")).expect("dir");
    std::fs::write(&file, "#!/bin/sh\necho \"version=0.2.0\"\necho other\n").expect("other");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let before = std::fs::read(&file).expect("read");
    assert!(
        matches!(ensure(&home, &bundle), Err(Failure::Transient(_))),
        "a sum that differs is not trusted"
    );
    assert_eq!(std::fs::read(&file).expect("read"), before, "untouched");
    assert_eq!(home.uploads(), 0);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_macos_binary_another_package_signed_is_the_same_kablo() {
    // Two packages of one kablo release sign the macOS binary each its own way,
    // so the sums differ though the file is the same kablo: the version it says
    // is the identity there, or the server would be a plain `ssh` for good.
    let root = TempRoot::new("kablo-resigned");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let mut home = Home::new(&root.0.join("home"));
    home.uname = Some("Darwin arm64");
    let file = home.installed("0.2.0");
    std::fs::create_dir_all(file.parent().expect("dir")).expect("dir");
    std::fs::write(&file, format!("{KABLO}# another signature\n")).expect("other");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let found = ensure(&home, &bundle).expect("the same kablo");
    assert!(!found.fresh);
    assert_eq!(home.uploads(), 0, "left as it is");
    // A file that names another version is not it, signed or not.
    std::fs::write(&file, "#!/bin/sh\necho \"version=0.1.0\"\n").expect("older");
    assert!(matches!(ensure(&home, &bundle), Err(Failure::Transient(_))));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_file_that_cannot_run_is_replaced_and_a_write_that_fails_halfway_is_a_bad_moment() {
    let root = TempRoot::new("kablo-halfway");
    let bundle = package(&root.0, "0.2.0", KABLO);
    // What an earlier, interrupted install left: the file is there and is not
    // runnable, so the probe saw nothing and the upload writes over it.
    let home = Home::new(&root.0.join("home-a"));
    let file = home.installed("0.2.0");
    std::fs::create_dir_all(file.parent().expect("dir")).expect("dir");
    std::fs::write(&file, "half").expect("half");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let installed = ensure(&home, &bundle).expect("written");
    assert!(installed.fresh);
    assert_eq!(std::fs::read(&file).expect("the file"), KABLO.as_bytes());
    assert_eq!(
        std::fs::metadata(&file).expect("meta").permissions().mode() & 0o111,
        0o111
    );
    // A write that fails once the file is made (here: a limit on file size, as
    // a full disk would) is not a server kablo cannot be kept on, and nothing
    // is left of it.
    let mut home = Home::new(&root.0.join("home-b"));
    home.prefix = "ulimit -f 0; ";
    std::fs::create_dir_all(&home.dir).expect("home");
    assert!(matches!(ensure(&home, &bundle), Err(Failure::Transient(_))));
    let left: Vec<_> = std::fs::read_dir(home.installed("0.2.0").parent().expect("dir"))
        .expect("dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_kablo_cannot_be_kept_on_is_told_apart_from_a_bad_moment() {
    let root = TempRoot::new("kablo-impossible");
    let bundle = package(&root.0, "0.2.0", KABLO);

    // A platform it is not built for.
    let mut home = Home::new(&root.0.join("home-a"));
    std::fs::create_dir_all(&home.dir).expect("home");
    home.uname = Some("FreeBSD amd64");
    assert_eq!(
        ensure(&home, &bundle),
        Err(Failure::Impossible(Why::Platform("FreeBSD amd64".into())))
    );
    // A 32-bit userland on a 64-bit kernel is not a target either.
    home.uname = Some("Linux armv7l");
    assert!(matches!(
        ensure(&home, &bundle),
        Err(Failure::Impossible(Why::Platform(_)))
    ));

    // A home that cannot be written to: `.local` is a file.
    let home = Home::new(&root.0.join("home-b"));
    std::fs::create_dir_all(&home.dir).expect("home");
    std::fs::write(home.dir.join(".local"), "in the way").expect("file");
    assert_eq!(
        ensure(&home, &bundle),
        Err(Failure::Impossible(Why::Unwritable))
    );

    // A file that will not run there.
    let broken = package(&root.0.join("broken"), "0.2.0", "not a program");
    let home = Home::new(&root.0.join("home-c"));
    std::fs::create_dir_all(&home.dir).expect("home");
    assert_eq!(
        ensure(&home, &broken),
        Err(Failure::Impossible(Why::WontRun))
    );
    assert!(
        !home.installed("0.2.0").exists(),
        "what will not run is not left at the place"
    );

    // A file that arrives damaged is a bad moment, and is not kept either.
    let mut home = Home::new(&root.0.join("home-d"));
    std::fs::create_dir_all(&home.dir).expect("home");
    home.damage = true;
    assert!(matches!(ensure(&home, &bundle), Err(Failure::Transient(_))));
    assert!(!home.installed("0.2.0").exists());
    let dir = home.installed("0.2.0");
    let left = std::fs::read_dir(dir.parent().expect("dir"))
        .expect("dir")
        .count();
    assert_eq!(left, 0, "no temporary file stays");
}

#[test]
fn a_channel_that_cannot_be_used_is_a_bad_moment() {
    struct Down;
    impl Channel for Down {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the connection went",
            ))
        }
    }
    let root = TempRoot::new("kablo-down");
    let bundle = package(&root.0, "0.2.0", KABLO);
    assert!(matches!(ensure(&Down, &bundle), Err(Failure::Transient(_))));
    // `uname` that fails (ssh's own 255) is no verdict on the platform.
    struct Failing;
    impl Channel for Failing {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Ok(Reply {
                status: Some(255),
                out: String::new(),
                err: "Connection closed".into(),
            })
        }
    }
    assert!(matches!(
        ensure(&Failing, &bundle),
        Err(Failure::Transient(_))
    ));
}

/// A kablo that writes down what `upgrade` was asked and where it was run from,
/// beside itself, and says what the real one says when there is nothing to renew.
const KABLO_RENEWING: &str = "#!/bin/sh\ncase $1 in version) echo \"version=0.2.0 wire_min=1 wire_max=2\";; \
     upgrade) echo \"$* from $(pwd)\" >>\"$(dirname \"$0\")/upgrades\"; [ -e \"$(dirname \"$0\")/none\" ] && exit 1; exit 0;; esac\n";

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_terminals_of_the_server_are_renewed_with_the_binary_that_was_written() {
    let root = TempRoot::new("kablo-renew");
    let bundle = package(&root.0, "0.2.0", KABLO_RENEWING);
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    let installed = ensure(&home, &bundle).expect("installed");
    assert!(installed.fresh);

    // The script is the version's own, run from the home directory the commands
    // of an ssh start in: kablo makes the relative path absolute from there. It names the
    // terminals it is given and no others.
    let ledger = ids(&["t1", "b-0123456789abcdef"]);
    assert!(upgrade_sessions(&home, &installed, &ledger));
    let log = home
        .installed("0.2.0")
        .parent()
        .expect("dir")
        .join("upgrades");
    let said = std::fs::read_to_string(&log).expect("asked");
    assert_eq!(
        said.lines().collect::<Vec<_>>(),
        [
            format!(
                "upgrade t1 .local/share/bateri/kablo/0.2.0/kablo from {}",
                home.dir.display()
            ),
            format!(
                "upgrade b-0123456789abcdef .local/share/bateri/kablo/0.2.0/kablo from {}",
                home.dir.display()
            ),
        ]
    );
    // Nothing else of the server is touched by it.
    assert_eq!(home.uploads(), 1);
    assert_eq!(
        std::fs::read(home.installed("0.2.0")).expect("the file"),
        KABLO_RENEWING.as_bytes()
    );

    // A terminal that ended meanwhile is not renewed, and that is not a reason to do anything:
    // the answer is only that not every one was, and the others were still asked.
    std::fs::write(log.with_file_name("none"), "").expect("ended");
    assert!(!upgrade_sessions(&home, &installed, &ledger));
    assert_eq!(
        std::fs::read_to_string(&log)
            .expect("asked")
            .lines()
            .count(),
        4
    );

    // No terminal of bateri's, nothing asked of the server at all (not even `--all`).
    let calls = home.calls.borrow().len();
    assert!(upgrade_sessions(&home, &installed, &[]));
    assert_eq!(home.calls.borrow().len(), calls);
    assert_eq!(upgrade_script("0.2.0", &[]), None);
    // An id that could be read as an option is not handed to kablo.
    assert_eq!(upgrade_script("0.2.0", &ids(&["-x"])), None);
}

#[test]
fn a_renewal_that_cannot_be_asked_is_nothing_more_than_a_no() {
    struct Failing;
    impl Channel for Failing {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Err(io::Error::new(io::ErrorKind::TimedOut, "slow"))
        }
    }
    let installed = Installed {
        target: Target::LinuxX86_64,
        version: "0.2.0".into(),
        path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
        fresh: true,
        census: None,
    };
    assert!(!upgrade_sessions(&Failing, &installed, &ids(&["t1"])));
}

#[test]
fn the_scripts_are_one_line_of_plain_sh_a_login_shell_hands_on_as_it_is() {
    for script in [
        probe_script("0.2.0"),
        probe_and_files_script("0.2.0"),
        upload_script("0.2.0", &sha256_hex(b"x")),
        upgrade_script("0.2.0", &ids(&["t1", "b-1"])).expect("a script"),
        census_script("0.2.0"),
        prune_script(&[
            current("0.1.0"),
            former("0.1.0"),
            current("0.2.0-dev+0123456789ab"),
        ])
        .expect("a script"),
        pipe_script(
            "/home/me/.cache/pencere-stage/c148d55a",
            "0b5d7c1e9a3f4682d0e1c7a95b3f8d24",
            Cross::ToProgram,
        )
        .expect("a script"),
    ] {
        // `is_inline`'s alphabet: what fish and csh read inside single quotes
        // as the characters they are.
        assert!(
            script
                .bytes()
                .all(|b| (b' '..=b'~').contains(&b) && !matches!(b, b'\'' | b'\\' | b'!')),
            "{script}"
        );
    }
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_ssh_channel_sends_the_script_as_one_word_for_sh_and_ends_a_step_that_takes_too_long() {
    let root = TempRoot::new("kablo-channel");
    let log = root.0.join("argv");
    let fake = root.0.join("ssh");
    crate::child::tests::write_program(
        &fake,
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\" >> {log}; done\ncat >> {log}.in\necho ok\n",
            log = log.display()
        ),
    );
    let channel = SshChannel {
        argv: vec![
            fake.to_string_lossy().into_owned(),
            "-T".into(),
            "rasp".into(),
        ],
        limit: Duration::from_secs(20),
    };
    let reply = channel.run("echo 'hi'; exit 3", b"bytes").expect("ran");
    assert_eq!(reply.out, "ok\n");
    assert_eq!(
        std::fs::read_to_string(&log).expect("log"),
        "[-T][rasp][sh -c 'echo '\"'\"'hi'\"'\"'; exit 3']",
        "the script is quoted as one word"
    );
    assert_eq!(
        std::fs::read(format!("{}.in", log.display())).expect("in"),
        b"bytes"
    );

    let slow = root.0.join("slow");
    crate::child::tests::write_program(&slow, "#!/bin/sh\nsleep 5\n");
    let started = Instant::now();
    let error = run_command(
        &[slow.to_string_lossy().into_owned()],
        &[],
        Duration::from_millis(150),
    )
    .expect_err("too long");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// A [`Watch`] that remembers what it was told and says stop once it has been told `stop_at`
/// bytes.
struct Told {
    sent: std::sync::Mutex<Vec<(u64, u64)>>,
    stop_at: Option<u64>,
}

impl Told {
    fn new(stop_at: Option<u64>) -> Told {
        Told {
            sent: std::sync::Mutex::new(Vec::new()),
            stop_at,
        }
    }

    fn last(&self) -> Option<(u64, u64)> {
        self.sent.lock().expect("told").last().copied()
    }
}

impl Watch for Told {
    fn sent(&self, done: u64, total: u64) {
        self.sent.lock().expect("told").push((done, total));
    }

    fn stopped(&self) -> bool {
        self.stop_at
            .is_some_and(|at| self.last().is_some_and(|(done, _)| done >= at))
    }
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_long_input_is_told_as_it_crosses_and_arrives_whole() {
    let root = TempRoot::new("kablo-put");
    let kept = root.0.join("in");
    let input = vec![7u8; PUT_CHUNK * 3 + 5];
    let told = Told::new(None);
    let reply = run_command_watched(
        &[
            "sh".into(),
            "-c".into(),
            format!("cat > {}", kept.display()),
        ],
        &input,
        Duration::from_secs(20),
        &told,
    )
    .expect("ran");
    assert_eq!(reply.status, Some(0));
    assert_eq!(std::fs::read(&kept).expect("kept"), input);
    let sent = told.sent.lock().expect("told").clone();
    let total = input.len() as u64;
    assert!(!sent.is_empty(), "told how far it was");
    assert!(sent.iter().all(|&(_, of)| of == total));
    assert!(
        sent.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "{sent:?}"
    );
    assert_eq!(
        told.last(),
        Some((total, total)),
        "the last call is the whole"
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_stopped_input_ends_the_process_at_once_and_says_it_was_stopped() {
    // A server that never reads: the writer is stuck on a full pipe, and only the watch can end
    // the step — long before its own limit.
    let started = Instant::now();
    let told = Told::new(Some(1));
    let error = run_command_watched(
        &["sh".into(), "-c".into(), "sleep 30".into()],
        &vec![0u8; 8 * 1024 * 1024],
        Duration::from_secs(60),
        &told,
    )
    .expect_err("stopped");
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_upload_that_stops_half_way_leaves_no_binary_and_nothing_of_its_temporary_name() {
    // What the server's shell sees of a stopped upload is a stream that ends early: the script
    // writes the file under a name of its own, finds the sum wrong and takes it away. The
    // binary of the version is never there, so no terminal could be started from half of one.
    let root = TempRoot::new("kablo-half");
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    let whole = KABLO.as_bytes();
    let reply = home
        .run(
            &upload_script("0.2.0", &sha256_hex(whole)),
            &whole[..whole.len() / 2],
        )
        .expect("ran");
    assert_eq!(reply.status, Some(EXIT_DAMAGED));
    assert!(!home.installed("0.2.0").exists(), "no binary");
    let left: Vec<_> = std::fs::read_dir(home.installed("0.2.0").parent().expect("dir"))
        .expect("the directory is made first")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.is_empty(),
        "nothing of the temporary name stays: {left:?}"
    );
    // And the whole of it, sent next, is installed as before.
    let reply = home
        .run(&upload_script("0.2.0", &sha256_hex(whole)), whole)
        .expect("ran");
    assert_eq!(reply.status, Some(0));
    assert_eq!(std::fs::read(home.installed("0.2.0")).expect("file"), whole);
}

/// Where kablo is in the home of [`counting_home`].
const COUNTING_KABLO: &str = ".local/share/bateri/kablo/0.2.0/kablo";

/// A kablo that keeps the counter's contract and nothing else (kablo's own counter, its lock and
/// what it does with a damaged state are kablo's tests): `bateri --next-number` prints the number
/// in `~/.local/share/bateri/next` and writes the next one before it does, a state that is not a
/// number is not counted from, and any other word is a mistake in the command (64).
const COUNTING_STAND_IN: &str = r#"#!/bin/sh
[ "$1 $2" = "bateri --next-number" ] || exit 64
state=$HOME/.local/share/bateri
n=1
[ -f "$state/next" ] && n=$(cat "$state/next")
case $n in '' | *[!0-9]* | 0*) exit 1 ;; esac
mkdir -p "$state" && echo $((n + 1)) > "$state/next" || exit 1
echo "$n"
"#;

/// A server for the counter: a directory that is the home, with [`COUNTING_STAND_IN`] where
/// kablo is, and `HOME` said before the script as the ssh connection's shell has it.
fn counting_home(root: &TempRoot, name: &str) -> (Home, PathBuf) {
    let dir = root.0.join(name);
    std::fs::create_dir_all(dir.join(COUNTING_KABLO).parent().expect("a directory"))
        .expect("a home");
    let dir = std::fs::canonicalize(dir).expect("a path");
    crate::child::tests::write_program(&dir.join(COUNTING_KABLO), COUNTING_STAND_IN);
    let mut home = Home::new(&dir);
    home.prefix =
        Box::leak(format!("HOME={}; export HOME; ", sq(&dir.to_string_lossy())).into_boxed_str());
    (home, dir)
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_servers_counter_gives_each_terminal_the_next_number_and_never_the_same_twice() {
    let root = TempRoot::new("counter");
    let (home, dir) = counting_home(&root, "home");
    // The agent's command as the files' script writes it, with kablo's place filled in.
    assert!(crate::ssh_wrap::seed_files_here(&dir, Some(COUNTING_KABLO), true).success());
    for expected in 1..=5 {
        assert_eq!(next_number(&home, COUNTING_KABLO), Some(expected));
    }
    assert_eq!(
        std::fs::read_to_string(dir.join(".local/share/bateri/next")).expect("the counter"),
        "6\n"
    );
    // The same counter file as the agent's command draws from (`bin/bateri` starts `kablo bateri`,
    // whose `--next-number` this is): a number the one took is not the other's.
    let outside = Command::new(dir.join(".local/share/bateri/shell/bin/bateri"))
        .env("HOME", &dir)
        .arg("--next-number")
        .output()
        .expect("the command");
    assert_eq!(String::from_utf8_lossy(&outside.stdout), "6\n");
    assert_eq!(next_number(&home, COUNTING_KABLO), Some(7));
}

#[test]
fn a_counter_that_cannot_count_gives_no_number_and_a_made_up_one_is_not_taken() {
    let root = TempRoot::new("counter-broken");
    // A home with no kablo in it is no number.
    let (home, dir) = counting_home(&root, "no-kablo");
    std::fs::remove_file(dir.join(COUNTING_KABLO)).expect("no kablo");
    assert_eq!(next_number(&home, COUNTING_KABLO), None);
    // A counter that is not a number is not guessed at.
    let (home, dir) = counting_home(&root, "bad-counter");
    std::fs::create_dir_all(dir.join(".local/share/bateri")).expect("state");
    std::fs::write(dir.join(".local/share/bateri/next"), "banana\n").expect("a counter");
    assert_eq!(next_number(&home, COUNTING_KABLO), None);
    // A place that is not one kablo's is never put in a script.
    for place in [
        "",
        "/bin/kablo",
        "../kablo",
        "a b/kablo",
        "kablo; rm -rf /",
        "a//b",
    ] {
        assert_eq!(next_number(&home, place), None, "{place:?}");
    }
    // What a channel says that is no number: a failure, nothing, a zero, a leading zero, words.
    struct Says(Option<i32>, &'static str);
    impl Channel for Says {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Ok(Reply {
                status: self.0,
                out: self.1.to_owned(),
                err: String::new(),
            })
        }
    }
    for (status, out) in [
        (Some(1), "7\n"),
        (None, "7\n"),
        (Some(0), ""),
        (Some(0), "0\n"),
        (Some(0), "07\n"),
        (Some(0), "seven\n"),
        (Some(0), "-7\n"),
        (Some(0), "7 8\n"),
        (Some(0), "99999999999999999999999\n"),
    ] {
        assert_eq!(
            next_number(&Says(status, out), COUNTING_KABLO),
            None,
            "{status:?} {out:?}"
        );
    }
    // A login shell that says something of its own first does not hide the number.
    assert_eq!(
        next_number(&Says(Some(0), "Welcome!\n\n12\n"), COUNTING_KABLO),
        Some(12)
    );
    // A channel that fails (the connection broke) is no number.
    struct Down;
    impl Channel for Down {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    assert_eq!(next_number(&Down, COUNTING_KABLO), None);
}

// ─── the versions nobody runs ────────────────────────────────────────────

/// What `kablo list --json` says of terminals whose relays and wardens run from these versions
/// (the other keys of the real listing are left out; none of them names a version).
fn listing(runs: &[(&str, &str)]) -> String {
    let objects: Vec<String> = runs
        .iter()
        .map(|(relay, warden)| {
            format!("{{\"id\":\"t1\",\"version\":\"{relay}\",\"warden_version\":\"{warden}\"}}")
        })
        .collect();
    format!("[\n{}\n]\n", objects.join(",\n"))
}

/// The directory of a version in the current root, as the census says it and as the versions
/// nobody runs are named.
fn current(name: &str) -> String {
    format!(".local/share/bateri/kablo/{name}")
}

/// The same under the former root.
fn former(name: &str) -> String {
    format!(".local/share/kablo/{name}")
}

fn census(status: Option<i32>, dirs: &[&str], json: &str) -> Reply {
    census_of(status, dirs, &[], json)
}

/// A census of a machine with `dirs` in the current root and `old` in the former one.
fn census_of(status: Option<i32>, dirs: &[&str], old: &[&str], json: &str) -> Reply {
    let dirs: String = dirs
        .iter()
        .map(|name| format!("{}\n", current(name)))
        .chain(old.iter().map(|name| format!("{}\n", former(name))))
        .collect();
    Reply {
        status,
        out: format!("{dirs}---\n{json}"),
        err: String::new(),
    }
}

#[test]
fn a_version_is_unused_when_no_terminal_of_the_machine_runs_a_relay_or_a_warden_from_it() {
    let dirs = [
        "0.1.0",
        "0.1.5",
        "0.1.6",
        "0.2.0",
        "0.3.0-dev+0123456789ab",
        "not a version",
    ];
    // 0.1.5 is a warden's, 0.1.6 a relay's: the two halves of a terminal are separate processes
    // and either keeps its file.
    let json = listing(&[("0.2.0", "0.1.5"), ("0.1.6", "0.2.0")]);
    assert_eq!(
        unused_versions(&census(Some(0), &dirs, &json), "0.2.0"),
        [current("0.1.0"), current("0.3.0-dev+0123456789ab")]
    );
    // No terminal at all: the machine's listing is an empty array, which is an answer.
    assert_eq!(
        unused_versions(&census(Some(0), &dirs, "[]\n"), "0.2.0"),
        [
            current("0.1.0"),
            current("0.1.5"),
            current("0.1.6"),
            current("0.3.0-dev+0123456789ab")
        ]
    );
}

#[test]
fn a_version_in_the_former_root_goes_when_no_terminal_says_it_and_the_two_roots_are_told_apart() {
    let json = listing(&[("0.2.0", "0.1.5")]);
    let reply = census_of(
        Some(0),
        &["0.2.0", "0.1.0"],
        &["0.1.0", "0.1.5", "0.2.0", "not a version"],
        &json,
    );
    // 0.1.0 is in both and nobody says it: both go, each as its own directory. 0.1.5 is a
    // warden's and 0.2.0 is said by a terminal: the copies in the former root stay while a
    // terminal says their version (the file a terminal runs from is not told apart from
    // its version).
    assert_eq!(
        unused_versions(&reply, "0.2.0"),
        [current("0.1.0"), former("0.1.0")]
    );
    // The version that stays is only the current root's: its copy in the former root goes when no
    // terminal says it.
    let reply = census_of(Some(0), &["0.2.0"], &["0.2.0"], "[]\n");
    assert_eq!(unused_versions(&reply, "0.2.0"), [former("0.2.0")]);
    // A directory of neither root, or one not made of a version's name, is nobody's to remove.
    let stray = Reply {
        status: Some(0),
        out:
            ".local/share/other/0.1.0\n.local/share/kablo/a/b\n.local/share/bateri/0.1.0\n---\n[]\n"
                .to_owned(),
        err: String::new(),
    };
    assert!(unused_versions(&stray, "0.2.0").is_empty());
}

#[test]
fn nothing_is_unused_by_an_answer_that_is_not_a_whole_one() {
    let dirs = ["0.1.0", "0.2.0"];
    let json = listing(&[("0.2.0", "0.2.0")]);
    let whole = census(Some(0), &dirs, &json);
    assert_eq!(
        unused_versions(&whole, "0.2.0"),
        [current("0.1.0")],
        "the control"
    );
    // The listing failed: not an empty one.
    assert!(unused_versions(&census(Some(1), &dirs, &json), "0.2.0").is_empty());
    assert!(unused_versions(&census(None, &dirs, &json), "0.2.0").is_empty());
    // A listing that is not an array of terminals, or was cut short.
    for text in ["", "kablo: cannot connect\n", "[\n{\"id\":\"t1\"", "{}"] {
        assert!(unused_versions(&census(Some(0), &dirs, text), "0.2.0").is_empty());
    }
    // Not even the marker between the halves.
    let unmarked = Reply {
        status: Some(0),
        out: format!(".local/share/bateri/kablo/0.1.0\n{json}"),
        err: String::new(),
    };
    assert!(unused_versions(&unmarked, "0.2.0").is_empty());
}

// ─── what every connection does ──────────────────────────────────────────

/// A terminal as `kablo list --json` writes it (the keys [`Census`] reads, in their order).
fn terminal(name: &str, state: &str, clients: u32, relay: &str, warden: &str) -> String {
    format!(
        "{{\"id\":\"{name}\",\"state\":\"{state}\",\"clients\":{clients},\
         \"version\":\"{relay}\",\"warden_version\":\"{warden}\"}}"
    )
}

fn machine_says(dirs: &[&str], terminals: &[String]) -> String {
    let listing = if terminals.is_empty() {
        "[]\n".to_owned()
    } else {
        format!("[\n{}\n]\n", terminals.join(",\n"))
    };
    census(Some(0), dirs, &listing).out
}

/// A machine that answers from a table, and says what it was asked: `now` is what a look at it
/// says (`after` once an `upgrade` was asked, for terminals that are renewed by it).
struct Machine {
    now: RefCell<String>,
    after: Option<String>,
    calls: RefCell<Vec<String>>,
    /// The look fails.
    down: bool,
}

impl Machine {
    fn new(now: String) -> Machine {
        Machine {
            now: RefCell::new(now),
            after: None,
            calls: RefCell::new(Vec::new()),
            down: false,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    fn upgrades(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|script| script.contains(" upgrade "))
            .collect()
    }

    fn removals(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|script| script.contains("rm -rf"))
            .collect()
    }
}

impl Channel for Machine {
    fn run(&self, script: &str, _: &[u8]) -> io::Result<Reply> {
        self.calls.borrow_mut().push(script.to_owned());
        if script.contains(" upgrade ")
            && let Some(after) = &self.after
        {
            *self.now.borrow_mut() = after.clone();
        }
        let out = if script.starts_with("for r in") {
            if self.down {
                return Ok(Reply {
                    status: Some(1),
                    out: String::new(),
                    err: "kablo: cannot connect".into(),
                });
            }
            self.now.borrow().clone()
        } else {
            String::new()
        };
        Ok(Reply {
            status: Some(0),
            out,
            err: String::new(),
        })
    }
}

/// What a look that found kablo says: the package's `0.2.0`, in `ROOT`.
fn found(dirs: &[&str], terminals: &[String]) -> Installed {
    Installed {
        target: Target::LinuxX86_64,
        version: "0.2.0".into(),
        path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
        fresh: false,
        census: Census::parse(&machine_says(dirs, terminals)),
    }
}

#[test]
fn a_connection_that_has_nothing_to_do_asks_the_machine_for_nothing() {
    let terminals = [
        terminal("mine", "running", 1, "0.2.0", "0.2.0"),
        // Somebody else has it open: it renews itself.
        terminal("theirs", "running", 2, "0.1.0", "0.1.0"),
        // A newer release and a build for development are never moved back or over.
        terminal("newer", "running", 0, "0.3.0", "0.3.0"),
        terminal(
            "dev",
            "running",
            0,
            "0.1.0-dev+0123456789ab",
            "0.1.0-dev+0123456789ab",
        ),
    ];
    let installed = found(&["0.1.0", "0.2.0"], &terminals);
    assert!(installed.census.is_some(), "the control");
    let machine = Machine::new(String::new());
    let tidied = tidy(&machine, &installed, &ids(&["mine"]));
    assert!(machine.calls().is_empty(), "{:?}", machine.calls());
    assert!(tidied.renewed.is_empty() && tidied.pruned.is_empty());
    assert_eq!(tidied.census, installed.census);
}

#[test]
fn an_idle_terminal_of_an_earlier_release_is_renewed_and_its_version_goes_with_the_next_look() {
    let before = [
        terminal("idle", "running", 0, "0.1.0", "0.1.0"),
        terminal("theirs", "running", 2, "0.1.5", "0.1.5"),
    ];
    let after = [
        terminal("idle", "running", 0, "0.2.0", "0.2.0"),
        terminal("theirs", "running", 2, "0.1.5", "0.1.5"),
    ];
    let dirs = ["0.1.0", "0.1.5", "0.2.0"];
    let installed = found(&dirs, &before);
    let mut machine = Machine::new(machine_says(&dirs, &before));
    machine.after = Some(machine_says(&dirs, &after));
    let tidied = tidy(&machine, &installed, &[]);
    assert_eq!(tidied.renewed, ids(&["idle"]));
    assert_eq!(
        machine.upgrades(),
        [
            "f=.local/share/bateri/kablo/0.2.0/kablo; s=0; for i in idle; do $f upgrade $i $f || s=1; done; exit $s"
        ],
        "the one that nobody has open, and no other"
    );
    // The look after the renewal is what the removal goes by: 0.1.0 is nobody's now, 0.1.5 is
    // the terminal somebody has open.
    assert_eq!(tidied.pruned, [current("0.1.0")]);
    assert_eq!(machine.removals().len(), 1);
    assert!(machine.removals()[0].contains(".local/share/bateri/kablo/0.1.0"));
    assert!(!machine.removals()[0].contains("0.1.5"));
    // upgrade, the look again, the removal: nothing else crossed to the server.
    assert_eq!(machine.calls().len(), 3);
}

#[test]
fn the_ledgers_terminals_are_renewed_whoever_has_them_open_and_a_development_build_moves_only_them()
{
    let terminals = [
        terminal("ours", "running", 3, "0.1.0", "0.1.0"),
        terminal("idle", "running", 0, "0.1.0", "0.1.0"),
    ];
    let installed = found(&["0.1.0", "0.2.0"], &terminals);
    let machine = Machine::new(machine_says(&["0.1.0", "0.2.0"], &terminals));
    tidy(&machine, &installed, &ids(&["ours"]));
    let asked = machine.upgrades();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].contains("for i in ours idle;"),
        "the ledger's, though somebody has it open, and the idle one: {asked:?}"
    );

    // A package that is a build for development: the ledger's alone, and the ones that are
    // behind it.
    let dev = Installed {
        version: "0.2.0-dev+0123456789ab".into(),
        ..found(&["0.1.0"], &terminals)
    };
    let machine = Machine::new(machine_says(&["0.1.0"], &terminals));
    tidy(&machine, &dev, &ids(&["ours"]));
    let asked = machine.upgrades();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("for i in ours;"), "{asked:?}");
}

#[test]
fn a_look_that_is_not_a_whole_one_renews_and_removes_nothing_and_a_missing_one_is_made_once() {
    // The look that found kablo was not whole: tidy asks for it, once, and the machine's answer
    // is not one either.
    let mut installed = found(&["0.1.0", "0.2.0"], &[]);
    installed.census = None;
    let mut machine = Machine::new("garbage".into());
    machine.down = true;
    let tidied = tidy(&machine, &installed, &ids(&["t1"]));
    assert_eq!(machine.calls().len(), 1, "one look, nothing after it");
    assert_eq!(tidied, Tidy::default());

    // It answers the second time: the same rules, on what it says.
    let terminals = [terminal("idle", "running", 0, "0.1.0", "0.1.0")];
    let machine = Machine::new(machine_says(&["0.2.0"], &terminals));
    let tidied = tidy(&machine, &installed, &[]);
    assert_eq!(tidied.renewed, ids(&["idle"]));
    assert_eq!(machine.upgrades().len(), 1);
}

/// A kablo that lists what is in `listing` beside it, or fails when `broken` is there.
const KABLO_LISTING: &str = "#!/bin/sh\ncase $1 in version) echo \"version=0.2.0 wire_min=1 wire_max=2\";; \
     list) [ -e \"$(dirname \"$0\")/broken\" ] && exit 1; cat \"$(dirname \"$0\")/listing\";; esac\n";

/// A home whose kablo of the package's version is installed and which holds `others` as versions
/// of kablo in the current root, each a directory with a binary in it, written long ago (`aged`)
/// or just now, and `old` in the former root.
fn home_with(root: &Path, others: &[(&str, bool)], old: &[(&str, bool)]) -> (Home, Installed) {
    let bundle = package(root, "0.2.0", KABLO_LISTING);
    let home = Home::new(&root.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    let installed = ensure(&home, &bundle).expect("installed");
    let places = others
        .iter()
        .map(|(version, aged)| (current(version), *aged))
        .chain(old.iter().map(|(version, aged)| (former(version), *aged)));
    for (place, aged) in places {
        let dir = home.dir.join(place);
        std::fs::create_dir_all(&dir).expect("a version");
        std::fs::write(dir.join("kablo"), "#!/bin/sh\n").expect("its binary");
        std::fs::set_permissions(dir.join("kablo"), std::fs::Permissions::from_mode(0o755))
            .expect("runnable");
        if aged {
            // A directory is as old as the last entry made in it: this is the last thing done.
            let status = Command::new("touch")
                .args(["-t", "202001010000"])
                .arg(&dir)
                .status()
                .expect("touch");
            assert!(status.success());
        }
    }
    (home, installed)
}

fn kept(home: &Home, version: &str) -> bool {
    home.dir.join(current(version)).exists()
}

fn kept_in_the_former_root(home: &Home, version: &str) -> bool {
    home.dir.join(former(version)).exists()
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_call_that_finds_kablo_also_lists_the_machine_and_a_look_that_finds_nothing_to_do_costs_no_call()
 {
    let root = TempRoot::new("kablo-census-call");
    let (home, installed) = home_with(&root.0, &[("0.1.0", true)], &[]);
    // The binary was written by this call: the machine was not looked at.
    assert!(installed.fresh && installed.census.is_none());
    let dir = home.installed("0.2.0").parent().expect("dir").to_owned();
    std::fs::write(
        dir.join("listing"),
        format!(
            "[\n{}\n]\n",
            terminal("idle", "running", 0, "0.1.0", "0.1.0")
        ),
    )
    .expect("a listing");

    let bundle = package(&root.0, "0.2.0", KABLO_LISTING);
    let before = home.calls.borrow().len();
    let again = ensure(&home, &bundle).expect("found");
    assert!(!again.fresh);
    assert_eq!(
        home.calls.borrow().len(),
        before + 2,
        "what the server is, and the one look that finds kablo and says what the machine has"
    );
    let census = again.census.clone().expect("the machine, in the same call");
    assert_eq!(census.terminals.len(), 1);
    assert!(census.has(&ids(&["idle"])[0]));
    assert!(census.dirs.contains(&current("0.1.0")));

    // Tidying on it asks for the renewal and the look after it, and nothing for the versions: the
    // terminal still runs 0.1.0 (this kablo's `upgrade` does nothing).
    let calls = home.calls.borrow().len();
    let tidied = tidy(&home, &again, &[]);
    assert_eq!(tidied.renewed, ids(&["idle"]));
    assert_eq!(home.calls.borrow().len(), calls + 2);
    assert!(kept(&home, "0.1.0"));

    // A kablo that cannot list: the look is not a whole one and the call still found kablo.
    std::fs::write(dir.join("broken"), "").expect("broken");
    let again = ensure(&home, &bundle).expect("found");
    assert!(!again.fresh && again.census.is_none());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_versions_nothing_runs_are_removed_and_the_ones_something_runs_stay() {
    let root = TempRoot::new("kablo-prune");
    let (home, installed) = home_with(
        &root.0,
        &[
            ("0.1.0", true),
            ("0.1.5", true),
            ("0.1.6", true),
            // Written a moment ago: another build may be about to start a terminal from it.
            ("0.3.0", false),
        ],
        &[],
    );
    // A directory that holds no kablo is not a version of it and is not touched.
    let stray = home.dir.join(".local/share/bateri/kablo/notes");
    std::fs::create_dir_all(&stray).expect("stray");
    std::fs::write(
        home.installed("0.2.0").with_file_name("listing"),
        listing(&[("0.2.0", "0.1.5"), ("0.1.6", "0.1.6")]),
    )
    .expect("the machine's terminals");

    let asked = prune_versions(&home, &installed);
    // Asked to go: what nothing runs from, however young; gone: only what was old enough too.
    assert_eq!(asked, [current("0.1.0"), current("0.3.0")]);
    assert!(!kept(&home, "0.1.0"), "nothing runs from it");
    assert!(kept(&home, "0.1.5"), "a warden runs from it");
    assert!(kept(&home, "0.1.6"), "a relay and a warden run from it");
    assert!(kept(&home, "0.2.0"), "it is the version that stays");
    assert!(kept(&home, "0.3.0"), "it was written a moment ago");
    assert!(stray.exists());
    // Nothing of the version that stays is touched.
    assert_eq!(
        std::fs::read(home.installed("0.2.0")).expect("the file"),
        KABLO_LISTING.as_bytes()
    );
}

/// A process that runs from a version's `kablo` until it is let go of: the stand-in is the
/// `kablo` of the directory, so that the machine's process table shows its path as it shows a
/// relay's or a warden's.
struct Standing(Option<std::process::Child>);

impl Standing {
    fn from(home: &Home, place: &str) -> Standing {
        let dir = home.dir.join(place);
        crate::child::tests::write_program(&dir.join("kablo"), "#!/bin/sh\nread line\n");
        // The directory is as old as the last entry made in it: the stand-in's source was one.
        let status = Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&dir)
            .status()
            .expect("touch");
        assert!(status.success());
        let child = Command::new(dir.join("kablo"))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("a process that runs from the version");
        Standing(Some(child))
    }

    /// Lets it go and waits until it is gone.
    fn end(&mut self) {
        if let Some(mut child) = self.0.take() {
            drop(child.stdin.take());
            let _ = child.wait();
        }
    }
}

impl Drop for Standing {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
        }
        self.end();
    }
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_version_a_process_runs_from_stays_whatever_the_census_says() {
    // Versions of their own: the check goes by the path of the `kablo` in the process table of
    // the whole machine, and the other tests that run in parallel remove `0.1.0`.
    let root = TempRoot::new("kablo-prune-running");
    let (mut home, installed) = home_with(
        &root.0,
        &[("0.7.7", true), ("0.7.8", true)],
        &[("0.7.7", true)],
    );
    // A listing that names nothing but the version that stays: the terminals of another socket
    // directory are not in it, and that is the case the check is for.
    std::fs::write(
        home.installed("0.2.0").with_file_name("listing"),
        listing(&[("0.2.0", "0.2.0")]),
    )
    .expect("terminals");
    let mut current_run = Standing::from(&home, &current("0.7.7"));
    let mut former_run = Standing::from(&home, &former("0.7.7"));
    // The path is deep and the machine's `ps` is told a narrow screen: a path that is cut short
    // is no path.
    home.prefix = "COLUMNS=40; export COLUMNS; ";

    let asked = prune_versions(&home, &installed);
    assert_eq!(
        asked,
        [current("0.7.7"), current("0.7.8"), former("0.7.7")],
        "nothing is in the listing: all three are asked to go"
    );
    assert!(kept(&home, "0.7.7"), "a process runs from it");
    assert!(
        kept_in_the_former_root(&home, "0.7.7"),
        "a process runs from the copy in the former root"
    );
    assert!(!kept(&home, "0.7.8"), "nothing runs from it");

    // Let go of, they are nobody's, and they go.
    current_run.end();
    former_run.end();
    assert_eq!(prune_versions(&home, &installed).len(), 2);
    assert!(!kept(&home, "0.7.7"));
    assert!(!kept_in_the_former_root(&home, "0.7.7"));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn nothing_is_removed_when_the_machines_processes_could_not_be_listed() {
    let root = TempRoot::new("kablo-prune-no-ps");
    let (mut home, installed) = home_with(&root.0, &[("0.7.9", true)], &[("0.7.9", true)]);
    std::fs::write(
        home.installed("0.2.0").with_file_name("listing"),
        listing(&[("0.2.0", "0.2.0")]),
    )
    .expect("terminals");
    // A `ps` that fails: what runs is not known, so nothing is taken away.
    home.prefix = "ps() { return 1; }; ";
    assert_eq!(prune_versions(&home, &installed).len(), 2, "asked to go");
    assert!(kept(&home, "0.7.9"));
    assert!(kept_in_the_former_root(&home, "0.7.9"));
    // And a `ps` that works lets them go.
    home.prefix = "";
    prune_versions(&home, &installed);
    assert!(!kept(&home, "0.7.9"));
    assert!(!kept_in_the_former_root(&home, "0.7.9"));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn nothing_is_removed_when_the_machines_terminals_could_not_be_listed() {
    let root = TempRoot::new("kablo-prune-broken");
    let (home, installed) = home_with(&root.0, &[("0.1.0", true)], &[("0.1.0", true)]);
    let listed = home.installed("0.2.0").with_file_name("listing");
    std::fs::write(&listed, listing(&[("0.2.0", "0.2.0")])).expect("terminals");
    std::fs::write(listed.with_file_name("broken"), "").expect("a kablo that cannot list");
    assert!(prune_versions(&home, &installed).is_empty());
    assert!(kept(&home, "0.1.0"), "a failed listing is not an empty one");
    assert!(kept_in_the_former_root(&home, "0.1.0"));

    // And a channel that fails does not remove anything either.
    struct Failing;
    impl Channel for Failing {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Err(io::Error::new(io::ErrorKind::TimedOut, "slow"))
        }
    }
    assert!(prune_versions(&Failing, &installed).is_empty());
    assert!(kept(&home, "0.1.0"));
    assert!(kept_in_the_former_root(&home, "0.1.0"));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_former_root_is_swept_and_goes_when_nothing_is_left_in_it() {
    let root = TempRoot::new("kablo-prune-former");
    let (home, installed) = home_with(
        &root.0,
        &[],
        &[
            ("0.1.0", true),
            ("0.1.5", true),
            // Written a moment ago: asked to go, and not gone.
            ("0.1.6", false),
        ],
    );
    let listed = home.installed("0.2.0").with_file_name("listing");
    // A terminal started before the move still runs from a copy there: 0.1.5.
    std::fs::write(&listed, listing(&[("0.2.0", "0.1.5")])).expect("terminals");

    let asked = prune_versions(&home, &installed);
    assert_eq!(asked, [former("0.1.0"), former("0.1.6")]);
    assert!(
        !kept_in_the_former_root(&home, "0.1.0"),
        "nothing runs from it"
    );
    assert!(
        kept_in_the_former_root(&home, "0.1.5"),
        "a warden runs from it"
    );
    assert!(
        kept_in_the_former_root(&home, "0.1.6"),
        "it is a moment old"
    );
    assert!(home.dir.join(".local/share/kablo").exists(), "not empty");
    assert!(
        kept(&home, "0.2.0"),
        "the version that stays is in the current root"
    );

    // The terminal moved to the current root: its old copy goes, and the folder with it. What
    // was a moment old is old enough by now (the age is the file's, so it is made old here).
    std::fs::write(&listed, listing(&[("0.2.0", "0.2.0")])).expect("terminals");
    for version in ["0.1.5", "0.1.6"] {
        let status = Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(home.dir.join(former(version)))
            .status()
            .expect("touch");
        assert!(status.success());
    }
    let asked = prune_versions(&home, &installed);
    assert_eq!(asked, [former("0.1.5"), former("0.1.6")]);
    assert!(
        !home.dir.join(".local/share/kablo").exists(),
        "an empty former root goes"
    );
    assert!(kept(&home, "0.2.0"));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_former_root_that_holds_something_else_stays() {
    let root = TempRoot::new("kablo-prune-former-stray");
    let (home, installed) = home_with(&root.0, &[], &[("0.1.0", true)]);
    let note = home.dir.join(".local/share/kablo/notes");
    std::fs::create_dir_all(&note).expect("a directory that is not a version");
    std::fs::write(
        home.installed("0.2.0").with_file_name("listing"),
        listing(&[("0.2.0", "0.2.0")]),
    )
    .expect("terminals");
    assert_eq!(prune_versions(&home, &installed), [former("0.1.0")]);
    assert!(!kept_in_the_former_root(&home, "0.1.0"));
    assert!(note.exists(), "rmdir leaves a folder that holds anything");
}

#[test]
fn a_name_that_is_not_a_version_is_never_handed_to_rm() {
    assert_eq!(prune_script(&[]), None);
    assert_eq!(
        prune_script(&[
            "../..".to_owned(),
            "a b".to_owned(),
            "x;y".to_owned(),
            // A bare name is not a directory of either root, and neither is another root's.
            "0.1.0".to_owned(),
            ".local/share/other/0.1.0".to_owned(),
            ".local/share/bateri/kablo/../../0.1.0".to_owned(),
            ".local/share/bateri/kablo/a/b".to_owned(),
        ]),
        None
    );
    let script = prune_script(&["../..".to_owned(), current("0.1.0")]).expect("a script");
    assert!(
        script.contains(" .local/share/bateri/kablo/0.1.0;"),
        "{script}"
    );
    assert!(!script.contains(".."), "{script}");
    // The former root is only taken away with a version that was in it.
    assert!(!script.contains("rmdir"), "{script}");
    let script = prune_script(&[former("0.1.0")]).expect("a script");
    assert!(script.contains("rm -rf $v"), "{script}");
    assert!(
        script.contains("rmdir .local/share/kablo 2>/dev/null"),
        "{script}"
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn this_mac_gets_kablo_by_the_same_steps_and_of_the_shells_files_only_the_agents_own() {
    let root = TempRoot::new("kablo-here");
    let bundle = package(&root.0, "0.2.0", KABLO);
    let home = root.0.join("mac");
    std::fs::create_dir_all(&home).expect("home");
    let channel = super::super::local::LocalChannel::new(home.clone());

    let first = ensure_here(&channel, &bundle, true).expect("installed");
    assert!(first.fresh, "written now");
    assert_eq!(first.path, ".local/share/bateri/kablo/0.2.0/kablo");
    let file = home.join(&first.path);
    assert_eq!(std::fs::read(&file).expect("the file"), KABLO.as_bytes());
    assert_eq!(
        std::fs::metadata(&file)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o755,
        0o755,
        "runnable"
    );
    // The Mac's home holds kablo's place, and of a server's files only the agent's command, the two
    // files a program that was asked for is started through (`start`, `wrap/claude`) and the one
    // Claude Code's hook runs: not the bootstrap and not the shells' own.
    let names = |dir: &std::path::Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("a directory")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&home), [".local"]);
    // kablo is inside bateri's own directory: one folder is all bateri leaves of its own.
    assert_eq!(names(&home.join(".local/share")), ["bateri"]);
    assert_eq!(names(&home.join(".local/share/bateri/kablo")), ["0.2.0"]);
    assert_eq!(
        names(&home.join(".local/share/bateri/shell")),
        ["agents", "bin", "start", "wrap"]
    );
    assert_eq!(
        names(&home.join(".local/share/bateri/shell/agents/claude")),
        ["resume"]
    );
    assert_eq!(
        names(&home.join(".local/share/bateri/shell/bin")),
        ["bateri"]
    );
    assert_eq!(
        names(&home.join(".local/share/bateri/shell/wrap")),
        ["claude"]
    );
    // Its level `off`: they are taken away.
    ensure_here(&channel, &bundle, false).expect("found");
    assert!(names(&home.join(".local/share/bateri/shell/bin")).is_empty());
    assert!(names(&home.join(".local/share/bateri/shell/wrap")).is_empty());
    assert_eq!(
        names(&home.join(".local/share/bateri/shell")),
        ["bin", "wrap"]
    );
    ensure_here(&channel, &bundle, true).expect("found");

    // The second time finds it.
    assert!(!ensure_here(&channel, &bundle, true).expect("found").fresh);

    // A file at the version's place that is not the package's is left alone: terminals may run
    // from it. (One that does not say the package's version is not "the same kablo, signed by
    // another package" on a Mac either.)
    std::fs::write(&file, "#!/bin/sh\necho version=9.9.9\n").expect("another kablo");
    assert_eq!(
        ensure_here(&channel, &bundle, true),
        Err(Failure::Transient(
            "the bateri on the server is not the package's".to_owned()
        ))
    );
    assert_eq!(
        std::fs::read(&file).expect("the file"),
        b"#!/bin/sh\necho version=9.9.9\n"
    );
}

// ─── the folder for a program's files ────────────────────────────────────

/// A home of its own for the scripts that make a program's folder, and the channel that runs them
/// there for real.
fn staging_home(name: &str) -> (TempRoot, Home) {
    let root = TempRoot::new(name);
    let home = Home::new(&root.0.join("home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    (root, home)
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_folder_of_a_server_is_the_users_own_with_a_marker_and_is_said_where_it_really_is() {
    let (_root, home) = staging_home("kablo-stage");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    let real = std::fs::canonicalize(home.dir.join(".cache/pencere-stage/c148d55a")).expect("dir");
    assert_eq!(folder.dir(), real);
    let meta = std::fs::metadata(folder.dir()).expect("the folder");
    assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    let root_meta = std::fs::metadata(real.parent().expect("root")).expect("the root");
    assert_eq!(root_meta.permissions().mode() & 0o777, 0o700);
    let marker = std::fs::read_to_string(folder.dir().join("marker")).expect("a marker");
    assert_eq!(marker, folder.token());
    assert_eq!(marker.len(), 32);
    assert!(
        std::fs::read_dir(folder.dir())
            .expect("a listing")
            .flatten()
            .all(|entry| entry.file_name() == "marker"),
        "nothing but the marker"
    );
    // The program offers what the script said, and it is a folder a welcome can name.
    assert!(folder.offer().is_some());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_folder_is_made_anew_each_run_and_its_old_pipes_go() {
    let (_root, home) = staging_home("kablo-stage-anew");
    let first = prepare_stage(&home, "c148d55a").expect("a folder");
    std::fs::write(
        first.dir().join("0b5d7c1e9a3f4682d0e1c7a95b3f8d24"),
        b"left",
    )
    .expect("left");
    std::fs::create_dir(first.dir().join("deep")).expect("a directory");
    let second = prepare_stage(&home, "c148d55a").expect("a folder");
    assert_eq!(first.dir(), second.dir());
    assert_ne!(first.token(), second.token(), "a token of each run");
    let names: Vec<_> = std::fs::read_dir(second.dir())
        .expect("a listing")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(names, ["marker"]);
    let marker = std::fs::read_to_string(second.dir().join("marker")).expect("a marker");
    assert_eq!(marker, second.token());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_folders_of_instances_nobody_has_touched_for_a_month_go_and_the_others_stay() {
    let (_root, home) = staging_home("kablo-stage-stale");
    let root = home.dir.join(".cache/pencere-stage");
    for name in ["aaaaaaaa", "bbbbbbbb"] {
        std::fs::create_dir_all(root.join(name).join("inside")).expect("an instance");
    }
    let stamp = |name: &str, when: &str| {
        let status = Command::new("touch")
            .args(["-t", when])
            .arg(root.join(name))
            .status()
            .expect("touch");
        assert!(status.success());
    };
    stamp("aaaaaaaa", "202001010000");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    assert!(!root.join("aaaaaaaa").exists(), "a month gone: removed");
    assert!(root.join("bbbbbbbb").exists(), "touched today: left");
    assert!(folder.dir().exists());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_folder_above_that_is_a_link_or_a_home_that_is_not_plain_gets_no_folder() {
    // The folder of all the instances is a link: nothing is made in what it points to.
    let (_root, home) = staging_home("kablo-stage-link");
    let elsewhere = home.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("a directory");
    std::fs::create_dir_all(home.dir.join(".cache")).expect("a cache");
    std::os::unix::fs::symlink(&elsewhere, home.dir.join(".cache/pencere-stage")).expect("link");
    assert!(prepare_stage(&home, "c148d55a").is_none());
    assert_eq!(std::fs::read_dir(&elsewhere).expect("a listing").count(), 0);

    // A home whose path has a space in it cannot be offered: the path is part of a command.
    let root = TempRoot::new("kablo-stage-space");
    let home = Home::new(&root.0.join("a home"));
    std::fs::create_dir_all(&home.dir).expect("home");
    assert!(prepare_stage(&home, "c148d55a").is_none());
}

#[test]
fn the_scripts_of_the_folder_take_nothing_a_shell_could_read_differently() {
    assert!(stage_folder_script("c148d55a", &"0".repeat(32)).is_some());
    for bad in ["", "C148D55A", "c148d55a; id", "../x", "c148d55a\n"] {
        assert!(
            stage_folder_script(bad, &"0".repeat(32)).is_none(),
            "{bad:?}"
        );
        assert!(stage_folder_script("c148d55a", bad).is_none(), "{bad:?}");
    }
    let name = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";
    let dir = "/home/me/.cache/pencere-stage/c148d55a";
    for cross in [Cross::ToProgram, Cross::FromProgram] {
        assert!(pipe_script(dir, name, cross).is_some());
        for bad in [
            "relative/path",
            "/a b",
            "/a;id",
            "/a'b",
            "/a\"b",
            "/a$b",
            "/a`b",
            "/a\\b",
            "/a!b",
            "/a\nb",
            "//a",
        ] {
            assert!(pipe_script(bad, name, cross).is_none(), "{bad:?}");
        }
        for bad in [
            "",
            "short",
            "../../etc/passwd",
            &name.to_uppercase(),
            "0b5d7c1e9a3f4682d0e1c7a95b3f8d2/",
        ] {
            assert!(pipe_script(dir, bad, cross).is_none(), "{bad:?}");
        }
        // A login shell reads it inside single quotes, the way it reads the other scripts.
        let script = pipe_script(dir, name, cross).expect("a script");
        assert!(
            script
                .bytes()
                .all(|b| (b' '..=b'~').contains(&b) && !matches!(b, b'\'' | b'\\' | b'!')),
            "{script}"
        );
    }
}

/// Runs a pipe's script the way the server does (`sh -c`), with `input` piped to it.
fn run_pipe(script: &str) -> std::process::Child {
    Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sh")
}

/// A line of what the script says.
fn said(out: &mut std::io::BufReader<std::process::ChildStdout>) -> String {
    use std::io::BufRead as _;
    let mut line = String::new();
    out.read_line(&mut line).expect("a line");
    line.trim().to_owned()
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pipe_to_the_program_says_ready_then_open_and_carries_what_it_is_given_and_is_gone() {
    let (_root, home) = staging_home("kablo-pipe-in");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    let name = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";
    let dir = folder.dir().to_str().expect("a path");
    let script = pipe_script(dir, name, Cross::ToProgram).expect("a script");
    let mut child = run_pipe(&script);
    let mut out = std::io::BufReader::new(child.stdout.take().expect("stdout"));
    assert_eq!(said(&mut out), PIPE_READY);
    let path = folder.dir().join(name);
    assert!(path.exists(), "the pipe is there when it is said");
    // The program opens its end to read, and only then is the second word said.
    let reader = std::thread::spawn({
        let path = path.clone();
        move || {
            let mut got = Vec::new();
            std::fs::File::open(path)
                .expect("open")
                .read_to_end(&mut got)
                .expect("read");
            got
        }
    });
    assert_eq!(said(&mut out), PIPE_OPEN);
    let mut input = child.stdin.take().expect("stdin");
    let data: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
    input.write_all(&data).expect("written");
    drop(input);
    assert_eq!(reader.join().expect("the reader"), data);
    assert_eq!(child.wait().expect("ended").code(), Some(0));
    assert!(!path.exists(), "the pipe goes with the script");
    assert!(!folder.dir().join(format!("{name}.a")).exists());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pipe_from_the_program_says_ready_then_open_and_then_only_the_bytes() {
    let (_root, home) = staging_home("kablo-pipe-out");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    let name = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";
    let dir = folder.dir().to_str().expect("a path");
    let script = pipe_script(dir, name, Cross::FromProgram).expect("a script");
    let mut child = run_pipe(&script);
    let mut out = std::io::BufReader::new(child.stdout.take().expect("stdout"));
    assert_eq!(said(&mut out), PIPE_READY);
    let path = folder.dir().join(name);
    let data: Vec<u8> = (0..200_000u32).map(|n| (n % 241) as u8).collect();
    let writer = std::thread::spawn({
        let (path, data) = (path.clone(), data.clone());
        move || {
            let mut pipe = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("open");
            pipe.write_all(&data).expect("write");
        }
    });
    assert_eq!(said(&mut out), PIPE_OPEN);
    let mut got = Vec::new();
    out.read_to_end(&mut got).expect("the bytes");
    writer.join().expect("the writer");
    assert_eq!(got, data);
    assert_eq!(child.wait().expect("ended").code(), Some(0));
    assert!(!path.exists());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pipe_whose_program_never_comes_ends_itself_and_takes_the_pipe_with_it() {
    let (_root, home) = staging_home("kablo-pipe-late");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    let name = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";
    let dir = folder.dir().to_str().expect("a path");
    for cross in [Cross::ToProgram, Cross::FromProgram] {
        let script = pipe_script_waiting(dir, name, cross, 1).expect("a script");
        let mut child = run_pipe(&script);
        let mut out = std::io::BufReader::new(child.stdout.take().expect("stdout"));
        assert_eq!(said(&mut out), PIPE_READY);
        // Nobody opens it. The script is gone within the wait, and nothing of it is left.
        let status = child.wait().expect("ended");
        assert_ne!(status.code(), Some(0), "{cross:?}");
        let left: Vec<_> = std::fs::read_dir(folder.dir())
            .expect("a listing")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(left, ["marker"], "{cross:?}");
    }
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pipe_that_cannot_be_made_says_nothing_and_ends_with_its_own_status() {
    let (_root, home) = staging_home("kablo-pipe-not");
    let folder = prepare_stage(&home, "c148d55a").expect("a folder");
    let name = "0b5d7c1e9a3f4682d0e1c7a95b3f8d24";
    let dir = folder.dir().to_str().expect("a path");
    // A pipe of that name is there already: nothing is taken over.
    std::fs::write(folder.dir().join(name), b"not yours").expect("a file");
    let script = pipe_script(dir, name, Cross::ToProgram).expect("a script");
    let mut child = run_pipe(&script);
    let mut out = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut out)
        .expect("out");
    assert_eq!(out, "");
    assert_eq!(child.wait().expect("ended").code(), Some(PIPE_NOT_MADE));
    assert_eq!(
        std::fs::read(folder.dir().join(name)).expect("still there"),
        b"not yours"
    );
}

/// `sh -c script`, piped and in a group of its own, as a program the server runs.
fn far_program(script: &str) -> RemoteCommand {
    use std::os::unix::process::CommandExt as _;
    let child = Command::new("/bin/sh")
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("a program");
    RemoteCommand::local(child)
}

/// A program the server ran over the kept connection is a step like one an `ssh` carried: what
/// it was given to read, what it said (as much of it as was asked for) and how it ended.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_run_over_the_kept_connection_is_a_step_with_its_input_its_words_and_its_status() {
    let reply = reply_of(
        far_program("cat; echo said >&2; exit 3"),
        b"given",
        u64::MAX,
        Some(Duration::from_secs(10)),
    )
    .expect("a step");
    assert_eq!(
        reply,
        Reply {
            status: Some(3),
            out: "given".to_owned(),
            err: "said\n".to_owned(),
        }
    );
    // No more is kept than was asked for, and the program is not held back by the rest.
    let reply = reply_of(far_program("head -c 100000 /dev/zero"), &[], 16, None).expect("a step");
    assert_eq!((reply.status, reply.out.len()), (Some(0), 16));
}

/// A step somebody waits on has a limit: a program that has not ended by then is ended, and the
/// step is an error, so a server that stopped answering does not hold a pane for as long as it
/// likes.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_step_over_the_kept_connection_that_takes_too_long_is_ended() {
    let marker = std::env::temp_dir().join(format!("bt-step-limit-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let asked = Instant::now();
    let error = reply_of(
        far_program(&format!("sleep 5; : > {}", marker.display())),
        &[],
        u64::MAX,
        Some(Duration::from_millis(200)),
    )
    .expect_err("too long");
    assert!(asked.elapsed() < Duration::from_secs(3), "the step waited");
    assert_eq!(error.to_string(), "the server did not answer in time");
    // Ended, not left to run on: what it would have done next is not done.
    std::thread::sleep(Duration::from_secs(6).saturating_sub(asked.elapsed()));
    assert!(!marker.exists(), "the program ran on after its step");
}

// ─── taking bateri off a server ──────────────────────────────────────────

/// A kablo that says its version (the removal asks, to know a binary runs; not logged), lists what
/// is in `$HOME/listing`, says what else it was asked in `$HOME/calls`, and cannot end the
/// terminal `p3` without being made to.
const REMOVAL_KABLO: &str = "#!/bin/sh\n\
    [ \"$1\" = version ] && { echo \"version=0.2.0 wire_min=1 wire_max=2\"; exit 0; }\n\
    echo \"$*\" >> \"$HOME/calls\"\n\
    case \"$1\" in list) cat \"$HOME/listing\";; end) [ \"$*\" = \"end p3\" ] && exit 1;; esac\nexit 0\n";

/// A home with bateri's folders, the folder kablo had before it, and things that are not bateri's
/// (one of them named like its folder).
fn removal_home(name: &str, listing: &str) -> (TempRoot, Home) {
    let (root, home) = staging_home(name);
    for (path, body) in [
        (current("0.2.0") + "/kablo", REMOVAL_KABLO),
        (".local/share/bateri/shell/boot.sh".to_owned(), "boot"),
        (
            ".local/share/bateri/apps/textpen/1.0.0/textpen".to_owned(),
            "app",
        ),
        (former("0.1.0") + "/kablo", REMOVAL_KABLO),
        (".local/share/other/keep".to_owned(), "keep"),
        (".local/share/bateri-notes/keep".to_owned(), "keep"),
        (".config/keep".to_owned(), "keep"),
        ("listing".to_owned(), listing),
    ] {
        let file = home.dir.join(path);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
        std::fs::write(&file, body).expect("file");
        if body == REMOVAL_KABLO {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                .expect("runnable");
        }
    }
    (root, home)
}

fn calls_of(home: &Home) -> Vec<String> {
    let mut calls: Vec<String> = std::fs::read_to_string(home.dir.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    calls.sort();
    calls
}

fn only_what_is_not_bateris_is_left(home: &Home) {
    assert!(!home.dir.join(".local/share/bateri").exists());
    assert!(!home.dir.join(".local/share/kablo").exists());
    for keep in [
        ".local/share/other/keep",
        ".local/share/bateri-notes/keep",
        ".config/keep",
    ] {
        assert!(home.dir.join(keep).exists(), "{keep} was not bateri's");
    }
}

/// Whether bateri was taken off a machine is asked of its folders, the ones a removal deletes: a
/// machine says it has nothing only when none of them is there, and an answer that is not the
/// script's is no answer.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_machine_says_bateri_is_gone_only_when_none_of_its_folders_is_left() {
    let script = remove::left_script();
    assert!(!script.contains('\n') && !script.contains('\''), "{script}");
    assert!(script.contains(kablo_bateri::paths::DIR), "{script}");
    assert!(script.contains(install::FORMER_ROOT), "{script}");

    let (_root, mut home) = removal_home("kablo-left", "[]\n");
    assert_eq!(remove::gone(&home), Some(false));
    // A folder with no kablo in it is still bateri's: an update half way, another computer's.
    std::fs::remove_file(home.dir.join(current("0.2.0")).join("kablo")).expect("no binary");
    std::fs::remove_file(home.dir.join(former("0.1.0")).join("kablo")).expect("no binary");
    assert_eq!(remove::gone(&home), Some(false));
    // The folder kablo had before, alone, and the one under `XDG_DATA_HOME`, alone.
    std::fs::remove_dir_all(home.dir.join(".local/share/bateri")).expect("gone");
    assert_eq!(remove::gone(&home), Some(false));
    std::fs::remove_dir_all(home.dir.join(".local/share/kablo")).expect("gone");
    assert_eq!(remove::gone(&home), Some(true));
    std::fs::create_dir_all(home.dir.join("xdg/bateri")).expect("folder");
    assert_eq!(remove::gone(&home), Some(true), "not where bateri looks");
    home.prefix = "XDG_DATA_HOME=$HOME/xdg; export XDG_DATA_HOME; ";
    assert_eq!(remove::gone(&home), Some(false));
    std::fs::remove_dir_all(home.dir.join("xdg/bateri")).expect("gone");
    // What a login file prints before the answer is not the answer, and no answer is none.
    home.prefix = "echo welcome; ";
    assert_eq!(remove::gone(&home), Some(true));
    home.prefix = "exit 0; ";
    assert_eq!(remove::gone(&home), None);
    home.prefix = "exit 3; ";
    assert_eq!(remove::gone(&home), None);
    // Nothing was written by asking.
    only_what_is_not_bateris_is_left(&home);
}

#[test]
fn the_removal_is_one_line_of_plain_sh_that_names_the_folders_from_the_two_constants() {
    let script = remove::script("0.2.0", &ids(&["p1", "p2"]));
    assert!(!script.contains('\n'), "{script}");
    assert!(script.contains(kablo_bateri::paths::DIR), "{script}");
    assert!(script.contains(install::FORMER_ROOT), "{script}");
    // The script is the shell's one word: nothing in it needs the login shell to read it a
    // particular way.
    assert!(!script.contains('\''), "{script}");
    // With no terminal there is no kablo to find.
    assert!(!remove::script("0.2.0", &[]).contains("end"));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_removal_ends_the_terminals_it_is_given_and_a_stuck_one_is_killed_then_the_folders_go() {
    let (_root, home) = removal_home("kablo-remove", "[]\n");
    remove::remove(&home, "0.2.0", &ids(&["p1", "p3"])).expect("removed");
    assert_eq!(
        calls_of(&home),
        ["end --force p3", "end p1", "end p3"],
        "every terminal is asked to end and p3, which cannot, is killed"
    );
    only_what_is_not_bateris_is_left(&home);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_machine_with_no_kablo_and_no_terminal_is_cleaned_all_the_same() {
    let (_root, home) = removal_home("kablo-remove-none", "[]\n");
    std::fs::remove_file(home.dir.join(current("0.2.0")).join("kablo")).expect("no binary");
    std::fs::remove_file(home.dir.join(former("0.1.0")).join("kablo")).expect("no binary");
    remove::remove(&home, "0.2.0", &[]).expect("removed");
    assert!(calls_of(&home).is_empty());
    only_what_is_not_bateris_is_left(&home);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_folder_under_xdg_data_home_goes_with_the_others_and_only_that_one() {
    let (_root, mut home) = removal_home("kablo-remove-xdg", "[]\n");
    home.prefix = "XDG_DATA_HOME=$HOME/xdg; export XDG_DATA_HOME; ";
    for path in ["xdg/bateri/shell/boot.sh", "xdg/other/keep"] {
        let file = home.dir.join(path);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
        std::fs::write(file, "x").expect("file");
    }
    remove::remove(&home, "0.2.0", &[]).expect("removed");
    assert!(!home.dir.join("xdg/bateri").exists());
    assert!(home.dir.join("xdg/other/keep").exists());
    only_what_is_not_bateris_is_left(&home);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_home_that_is_empty_or_the_root_has_nothing_removed_even_from_the_folder_the_script_runs_in() {
    for (prefix, name) in [
        ("HOME=; ", "kablo-remove-empty"),
        ("HOME=/; ", "kablo-remove-root"),
    ] {
        let (_root, mut home) = removal_home(name, "[]\n");
        home.prefix = prefix;
        let error = remove::remove(&home, "0.2.0", &ids(&["p1"])).expect_err("refused");
        assert!(error.contains("home directory"), "{error}");
        assert!(home.dir.join(".local/share/bateri/shell/boot.sh").exists());
        assert!(home.dir.join(former("0.1.0")).exists());
        assert!(calls_of(&home).is_empty(), "nothing was ended either");
    }
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_look_lists_the_machine_with_the_kablo_that_is_there_whichever_root_it_is_in() {
    let listing = format!(
        "[\n{},\n{}\n]\n",
        terminal("p1", "running", 1, "0.2.0", "0.2.0"),
        terminal("p2", "ended", 0, "0.2.0", "0.2.0"),
    );
    let (_root, home) = removal_home("kablo-remove-look", &listing);
    let census = remove::look(&home, "0.2.0").expect("a whole look");
    assert_eq!(
        remove::running(&census),
        ids(&["p1"]),
        "p2 is kept to be read"
    );
    assert!(census.dirs.contains(&current("0.2.0")));
    assert!(census.dirs.contains(&former("0.1.0")));
    // The kablo of the version this bateri brings is not there: the one that is, is asked.
    std::fs::remove_dir_all(home.dir.join(current("0.2.0"))).expect("gone");
    let census = remove::look(&home, "0.3.0").expect("a whole look");
    assert_eq!(remove::running(&census), ids(&["p1"]));
    // No kablo at all: no terminal, and the look is whole.
    std::fs::remove_dir_all(home.dir.join(".local/share/kablo")).expect("gone");
    let census = remove::look(&home, "0.3.0").expect("a whole look");
    assert!(census.terminals.is_empty());
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_kablo_that_will_not_run_is_no_kablo_and_does_not_stop_the_removal() {
    let (_root, home) = removal_home("kablo-remove-broken", "[]\n");
    // Every binary on the machine is there and will not run (an install that fell over, a
    // platform it was not built for): nothing is listed, and what bateri keeps still goes.
    for path in [current("0.2.0") + "/kablo", former("0.1.0") + "/kablo"] {
        std::fs::write(home.dir.join(path), "#!/nonexistent/interpreter\n").expect("broken");
    }
    let census = remove::look(&home, "0.2.0").expect("a whole look");
    assert!(census.terminals.is_empty());
    remove::remove(&home, "0.2.0", &ids(&["p1"])).expect("removed");
    assert!(
        calls_of(&home).is_empty(),
        "no binary that runs, nothing to ask"
    );
    only_what_is_not_bateris_is_left(&home);
}

#[test]
fn a_look_that_is_not_a_whole_answer_is_none_and_a_removal_that_failed_says_what_the_machine_said()
{
    struct Said(Reply);
    impl Channel for Said {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Ok(self.0.clone())
        }
    }
    struct Broken;
    impl Channel for Broken {
        fn run(&self, _: &str, _: &[u8]) -> io::Result<Reply> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the connection went",
            ))
        }
    }
    let said = |status: Option<i32>, out: &str, err: &str| {
        Said(Reply {
            status,
            out: out.to_owned(),
            err: err.to_owned(),
        })
    };
    assert!(remove::look(&said(Some(1), "---\n[]\n", ""), "0.2.0").is_none());
    assert!(remove::look(&said(Some(0), "no mark", ""), "0.2.0").is_none());
    assert!(remove::look(&said(Some(0), "---\n[{\"id\":", ""), "0.2.0").is_none());
    assert!(remove::look(&Broken, "0.2.0").is_none());
    assert_eq!(
        remove::remove(
            &said(Some(1), "", "rm: cannot remove: busy\n"),
            "0.2.0",
            &[]
        ),
        Err("rm: cannot remove: busy".to_owned())
    );
    assert!(
        remove::remove(&said(Some(1), "", ""), "0.2.0", &[])
            .expect_err("the folders are still there")
            .contains("still there")
    );
    assert!(
        remove::remove(&Broken, "0.2.0", &[])
            .expect_err("broken")
            .contains("connection")
    );
}
