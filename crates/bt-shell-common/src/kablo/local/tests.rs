//! This Mac's account against a real kablo: the release the sibling repository builds
//! (`../kablo/dist`, or `KABLO_DIST`), installed below a home directory of the test's, its
//! sessions in a socket directory of the test's. Without that release the real tests say
//! `SKIPPED` and pass: a checkout of bateri alone has no kablo to run.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kablo_proto::SessionId;

use super::*;
use crate::hold::Outcome;
use crate::hold::wire::Target;
use crate::kablo::install::{
    self, Bundle, Failure, Root, ensure_here, prune_versions, tidy, unused_versions,
    upgrade_sessions,
};
use crate::kablo::ledger::Ledger;
use crate::kablo::service::tests::Holder;
use crate::kablo::service::{Backend, PaneFound, PaneInfo, Peer, Refusal, Service};
use crate::kablo::{Attach, Client, Event, Exit, NewSession, Size};
use crate::settings::TempRoot;

#[test]
fn this_macs_account_is_its_own_and_is_no_servers() {
    assert!(is_account(ACCOUNT));
    // A server's key is `user@host:port`, or the digits of a hash: never this.
    for server in [
        "ada@rasp:22",
        "ada@rasp:22 via bastion:22",
        "00ff00ff00ff00ff",
        "",
    ] {
        assert!(!is_account(server), "{server:?}");
    }
    let host = host();
    assert_eq!(host.key, ACCOUNT);
    assert!(host.argv.is_empty() && host.host.is_empty() && host.port.is_none());
    assert!(!ACCOUNT.contains('@') && !ACCOUNT.chars().all(|c| c.is_ascii_hexdigit()));
}

/// A pane's terminal on this Mac keeps its first questions for the pane: the shell asks the moment
/// it starts, before the pane can have attached
/// ([`a_program_that_asks_before_its_pane_attached_is_answered_by_the_pane`] over a real kablo).
#[test]
fn a_panes_terminal_here_keeps_its_first_questions_for_the_pane() {
    let options = plain_options("true", Path::new("/"));
    let (spec, _) = new_session(&options.child_launch(), 100);
    assert_eq!(spec.wait_for_client, Some(crate::open_with::CLIENT_WAIT_MS));
}

#[test]
fn a_step_here_is_sh_in_the_home_directory() {
    let root = TempRoot::new("local-channel");
    let home = root.0.join("mac");
    std::fs::create_dir_all(&home).expect("home");
    let channel = LocalChannel::new(home.clone());

    let said = channel.run("pwd", &[]).expect("pwd");
    assert_eq!(said.status, Some(0));
    assert_eq!(
        std::fs::canonicalize(said.out.trim()).expect("a directory"),
        std::fs::canonicalize(&home).expect("home")
    );
    // What the step is given on its standard input, it reads; its status is the script's.
    let echoed = channel.run("cat; exit 3", b"bytes").expect("cat");
    assert_eq!((echoed.status, echoed.out.as_str()), (Some(3), "bytes"));
    // A step that takes too long is ended, not waited for.
    let slow = LocalChannel {
        home,
        limit: Duration::from_millis(100),
    };
    let error = slow.run("sleep 20", &[]).expect_err("too slow");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

/// A kablo whose file is not there cannot be started, and says so as a program that is not
/// found: the service reads that as a kablo to write again ([`crate::kablo::Cause::Missing`]),
/// not as a network to wait out.
#[test]
fn a_bridge_here_whose_kablo_is_not_there_is_a_program_not_found() {
    let ground = Ground::new("no-file");
    let installed = Installed {
        target: kablo_proto::install::Target::LinuxX86_64,
        version: "0.2.0".into(),
        path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
        fresh: false,
        census: None,
    };
    let error = carry(&ground.home, &installed)
        .err()
        .expect("nothing to start");
    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bridge_here_is_the_installed_kablo_run_as_attach_and_ending_it_ends_only_it() {
    let root = TempRoot::new("local-bridge");
    let home = root.0.join("mac");
    let dir = home.join(".local/share/bateri/kablo/0.2.0");
    std::fs::create_dir_all(&dir).expect("version");
    // A kablo that is a script, whose `attach` echoes what it is given.
    std::fs::write(
        dir.join("kablo"),
        "#!/bin/sh\ncase $1 in attach) exec cat;; esac\n",
    )
    .expect("kablo");
    std::fs::set_permissions(dir.join("kablo"), std::fs::Permissions::from_mode(0o755))
        .expect("runnable");
    let installed = Installed {
        target: kablo_proto::install::Target::MacosAarch64,
        version: "0.2.0".into(),
        path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
        fresh: false,
        census: None,
    };

    let Carried {
        mut reader,
        mut writer,
        close,
        ended,
    } = carry(&home, &installed).expect("a bridge");
    writer.write_all(b"ping\n").expect("written");
    let mut back = [0u8; 5];
    reader.read_exact(&mut back).expect("read");
    assert_eq!(&back, b"ping\n");
    drop(writer);
    // Its stdin closed, `cat` ends: the stream ends, and nothing says more than "dropped".
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).expect("end");
    assert!(rest.is_empty());
    assert_eq!(ended(), Cause::Dropped);
    close();

    // A home that is not an absolute path names no bridge.
    assert!(carry(Path::new("relative"), &installed).is_err());
    // And a kablo that is not installed is a bridge that cannot be started.
    assert!(carry(&root.0.join("nowhere"), &installed).is_err());
}

// ─── a real kablo ────────────────────────────────────────────────────────

/// kablo's release, if there is one to run.
fn release() -> Option<Bundle> {
    let dist = std::env::var_os("KABLO_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../kablo/dist"));
    Bundle::open(&dist).ok()
}

/// A private directory with a path short enough for a socket, and what has to be ended when a
/// test that made terminals ends: its own, by name, never anybody else's. Dropping it — at the
/// end of a test, or when the test panics — ends every process of it ([`Ground::reap`]); a test
/// that is killed drops nothing, and its processes are ended when its process is gone
/// ([`lifeline`]).
struct Ground {
    root: PathBuf,
    sockets: PathBuf,
    home: PathBuf,
    /// The kablo that was installed, and the terminals made from it.
    kept: Option<PathBuf>,
    made: Vec<SessionId>,
}

/// The start of the path of every ground of the process `pid`: what a program run from one of them
/// has at the start of its command line.
fn grounds_of(pid: u32) -> String {
    format!("/tmp/bt-lk-{pid}-")
}

/// What the grounds of this process leave running is ended when the process is gone, however it
/// went: a test that panics drops its ground ([`Ground::reap`]), but one that is killed (the gate
/// kills a test binary that says nothing for minutes) drops nothing, and kablo's daemons and what
/// they run are no children of the test's process, to be killed with it. Started once, by the
/// first ground: a shell apart from this process (the one that starts it ends at once, so it is no
/// child of this process and a kill of the process's family does not reach it) waits for the
/// process to be gone, then ends by their process ids the processes that run a program from one of
/// its grounds, and ends itself.
fn lifeline() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = Command::new("/bin/sh")
            .args(["-c", &lifeline_script(std::process::id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// The script of [`lifeline`] for the process `pid`.
fn lifeline_script(pid: u32) -> String {
    format!(
        "( while kill -0 {pid} 2>/dev/null; do sleep 1; done; \
           ps -A -o pid=,args= | awk -v from='{}' 'index($2, from) == 1 {{ print $1 }}' | \
           while read -r leftover; do kill -9 \"$leftover\" 2>/dev/null; done \
         ) </dev/null >/dev/null 2>&1 &",
        grounds_of(pid)
    )
}

impl Ground {
    fn new(name: &str) -> Ground {
        lifeline();
        let root = PathBuf::from(format!("{}{name}", grounds_of(std::process::id())));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("a private directory");
        let sockets = root.join("s");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&sockets)
            .expect("the socket directory");
        let home = root.join("h");
        std::fs::create_dir(&home).expect("home");
        Ground {
            root,
            sockets,
            home,
            kept: None,
            made: Vec::new(),
        }
    }

    /// The bridge, with the environment that keeps every file of it in this ground.
    fn bridge(&self, installed: &Installed, version: Option<&str>) -> Command {
        let mut command = bridge_command(&self.home, installed).expect("a command");
        command
            .env(sockdir_variable(), &self.sockets)
            // An ended terminal is kept for a client that asks for ten minutes: not here.
            .env("KABLO_TEST_END_KEEP_MS", "200");
        if let Some(version) = version {
            command.env("KABLO_TEST_VERSION", version);
        }
        command
    }

    /// kablo's own command line, for what a test asks of it by hand.
    fn run(&self, installed: &Installed, args: &[&str]) -> (Option<i32>, String) {
        let output = Command::new(self.home.join(&installed.path))
            .args(args)
            .env(sockdir_variable(), &self.sockets)
            .stdin(Stdio::null())
            .output()
            .expect("kablo");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }
}

impl Ground {
    /// The command lines of this ground's relays and wardens, by its socket directory (`--dir`),
    /// which no other ground has.
    fn processes(&self) -> Vec<String> {
        let Ok(listing) = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        else {
            return Vec::new();
        };
        let sockets = self.sockets.to_string_lossy().into_owned();
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter(|line| {
                line.contains(&sockets)
                    && (line.contains("kablo warden ") || line.contains("kablo relay "))
            })
            .map(str::to_owned)
            .collect()
    }
}

fn sockdir_variable() -> &'static str {
    "KABLO_DIR"
}

impl Drop for Ground {
    fn drop(&mut self) {
        if let Some(binary) = &self.kept {
            for id in &self.made {
                let _ = Command::new(binary)
                    .args(["end", "--force", id.as_str()])
                    .env(sockdir_variable(), &self.sockets)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        self.reap();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Ground {
    /// Kablo's processes of the ground die at once under whoever is attached, as in a crash: the
    /// keeper of a terminal and the process that serves it. The server one is named by the
    /// ground's own kablo (it is given no socket directory in its words).
    fn crash(&self) {
        let Ok(listing) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
            return;
        };
        let home = self.home.to_string_lossy().into_owned();
        for line in String::from_utf8_lossy(&listing.stdout).lines() {
            let of_the_ground = line.contains(&home)
                && (line.contains("kablo warden ") || line.contains("kablo relay "));
            if of_the_ground
                && let Some(pid) = line.split_whitespace().next().and_then(|w| w.parse().ok())
            {
                // SAFETY: a signal to a warden or a relay of this ground's own kablo.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    /// The machine is switched off: every relay is told to stop as a shutdown tells it, then
    /// every warden, what they ran is gone with them, and no socket is left. What was kept below
    /// the ground's home stays.
    fn switch_off(&self) {
        for role in ["kablo relay ", "kablo warden "] {
            let of_the_role = || -> Vec<i32> {
                self.processes()
                    .iter()
                    .filter(|line| line.contains(role))
                    .filter_map(|line| line.split_whitespace().next()?.parse().ok())
                    .collect()
            };
            for pid in of_the_role() {
                // SAFETY: a signal to a relay or a warden of this ground's socket directory.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            waits_for("the processes of the ground to stop", || {
                of_the_role().is_empty()
            });
        }
        self.reap();
        let _ = std::fs::remove_dir_all(&self.sockets);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&self.sockets)
            .expect("the socket directory, empty");
    }

    /// What is left of this ground's processes. An ended session is kept for a client that has
    /// been told how it ended, so the warden of a terminal a test ended stays; it is this
    /// ground's by its socket directory (`--dir`), which no other ground has. A program of the
    /// ground (its kablo, put below its home) that runs on is this ground's by its own path: the
    /// command a test ran over the connection (`kablo bateri … package watch`) is no child of a
    /// warden, and outlived the ground before (one for every run of the tests). Whatever any of
    /// them started goes with it.
    fn reap(&self) {
        let Ok(listing) = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        else {
            return;
        };
        let listing = String::from_utf8_lossy(&listing.stdout);
        let rows: Vec<(u32, u32, &str)> = listing
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let pid = words.next()?.parse().ok()?;
                let ppid = words.next()?.parse().ok()?;
                Some((pid, ppid, line))
            })
            .collect();
        let dir = self.sockets.to_string_lossy();
        let root = format!("{}/", self.root.to_string_lossy());
        let mut ours: std::collections::BTreeSet<u32> = rows
            .iter()
            .filter(|(_, _, line)| {
                let mut words = line.split_whitespace().skip(2);
                let program = words.next().unwrap_or_default();
                program.starts_with(&root)
                    || line.contains(" warden --id ")
                        && words.skip_while(|word| *word != "--dir").nth(1) == Some(dir.as_ref())
            })
            .map(|(pid, _, _)| *pid)
            .collect();
        loop {
            let started: Vec<u32> = rows
                .iter()
                .filter(|(pid, ppid, _)| !ours.contains(pid) && ours.contains(ppid))
                .map(|(pid, _, _)| *pid)
                .collect();
            if started.is_empty() {
                break;
            }
            ours.extend(started);
        }
        for pid in ours {
            if pid > 1 && pid != std::process::id() {
                // SAFETY: a signal to a process of this ground: one that runs a program from its
                // directory or is a warden of its socket directory, or one any of them started.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
    }
}

/// A [`Client`] over a bridge it started, driven by the test: the bytes between them, what
/// happened, and what the terminals wrote.
struct Wire {
    client: Client,
    to: Box<dyn Write + Send>,
    from: mpsc::Receiver<Vec<u8>>,
    close: Option<Box<dyn FnOnce() + Send>>,
    seen: Vec<Event>,
    text: Vec<u8>,
}

impl Wire {
    fn open(command: Command) -> Wire {
        let Carried {
            mut reader,
            writer,
            close,
            ..
        } = start(command).expect("a bridge");
        let (tx, from) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut client = Client::new(Some("a test"), Instant::now());
        client.connected(Instant::now());
        Wire {
            client,
            to: writer,
            from,
            close: Some(close),
            seen: Vec::new(),
            text: Vec::new(),
        }
    }

    /// Carries what the client has to say to the bridge and what the bridge said to the client,
    /// waiting at most `wait` for something to come.
    fn pump(&mut self, wait: Duration) {
        let out = self.client.take_outgoing();
        if !out.is_empty() {
            self.to.write_all(&out).expect("written to the bridge");
            self.to.flush().expect("flushed");
        }
        if let Ok(bytes) = self.from.recv_timeout(wait) {
            self.client.push(&bytes, Instant::now());
            while let Ok(more) = self.from.try_recv() {
                self.client.push(&more, Instant::now());
            }
        }
        self.client.tick(Instant::now());
        while let Some(event) = self.client.next_event() {
            if let Event::Output { data, .. } | Event::Picture { data, .. } = &event {
                self.text.extend_from_slice(data);
            }
            self.seen.push(event);
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Wire) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if done(self) {
                return;
            }
            self.pump(Duration::from_millis(20));
        }
        panic!(
            "{what}: {:?} / {:?}",
            self.seen,
            String::from_utf8_lossy(&self.text)
        );
    }

    fn says(&self, word: &str) -> bool {
        String::from_utf8_lossy(&self.text).contains(word)
    }

    fn has(&self, wanted: impl Fn(&Event) -> bool) -> bool {
        self.seen.iter().any(wanted)
    }

    /// The bridge goes; the terminals it served are not its.
    fn hang_up(mut self) {
        if let Some(close) = self.close.take() {
            close();
        }
    }
}

const SIZE: Size = Size {
    cols: 80,
    rows: 24,
    xpixel: 0,
    ypixel: 0,
};

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_real_kablo_is_installed_here_keeps_a_terminal_past_its_bridge_and_is_read_by_the_census() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("real");
    let channel = LocalChannel::new(ground.home.clone());
    let installed = match ensure_here(&channel, &bundle, true) {
        Ok(installed) => installed,
        Err(Failure::Impossible(why)) => {
            eprintln!("SKIPPED: this machine is not one kablo is built for: {why:?}");
            return;
        }
        Err(other) => panic!("kablo was not installed: {other:?}"),
    };
    assert!(installed.fresh);
    ground.kept = Some(ground.home.join(&installed.path));
    // The file is the release's own, under the version's name, in the test's home.
    assert!(ground.home.join(&installed.path).is_file());
    let (status, said) = ground.run(&installed, &["version"]);
    assert_eq!(status, Some(0));
    assert!(
        said.contains(&format!("version={}", installed.version)),
        "{said}"
    );
    assert!(!ensure_here(&channel, &bundle, true).expect("found").fresh);

    // A terminal through the bridge: made, written to, read from.
    let id = SessionId::new("t1").expect("an id");
    ground.made.push(id.clone());
    // The relay and the warden of this terminal call themselves another release, as an older
    // one's would: the census must find the version it names in the listing's own words.
    let mut wire = Wire::open(ground.bridge(&installed, Some("0.0.9-old")));
    wire.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    let mut spec = NewSession::default();
    spec.argv = vec![b"/bin/cat".to_vec()];
    wire.client
        .new_terminal(id.clone(), spec, Attach::new(SIZE))
        .expect("a request");
    wire.until("the terminal", |w| {
        w.has(|e| matches!(e, Event::Attached { terminal, .. } if *terminal == id))
    });
    assert!(wire.client.input(&id, b"hello\n"));
    wire.until("the echo", |w| w.says("hello"));

    // The census reads what the real listing says: the version a relay and a warden run from.
    for old in ["0.0.9-old", "0.0.1"] {
        let dir = ground.home.join(format!(".local/share/bateri/kablo/{old}"));
        std::fs::create_dir_all(&dir).expect("an old version");
        std::fs::write(dir.join("kablo"), "#!/bin/sh\n").expect("its binary");
        std::fs::set_permissions(dir.join("kablo"), std::fs::Permissions::from_mode(0o755))
            .expect("runnable");
        let status = Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&dir)
            .status()
            .expect("touch");
        assert!(status.success());
    }
    let channel = LocalChannel {
        limit: install::UPGRADE_LIMIT,
        ..LocalChannel::new(ground.home.clone())
    };
    // The listing is of the test's own socket directory, never the user's.
    let channel = EnvChannel {
        inner: channel,
        sockets: ground.sockets.clone(),
    };
    let census = channel
        .run(&install::census_script(&installed.version), &[])
        .expect("the census");
    assert_eq!(census.status, Some(0), "{}", census.err);
    assert!(
        census.out.contains("\"warden_version\":\"0.0.9-old\""),
        "{}",
        census.out
    );
    assert_eq!(
        unused_versions(&census, &installed.version),
        [".local/share/bateri/kablo/0.0.1"],
        "the version a terminal runs from stays, the one nothing runs from goes"
    );
    assert_eq!(
        prune_versions(&channel, &installed),
        [".local/share/bateri/kablo/0.0.1"]
    );
    assert!(!ground.home.join(".local/share/bateri/kablo/0.0.1").exists());
    assert!(
        ground
            .home
            .join(".local/share/bateri/kablo/0.0.9-old")
            .exists()
    );
    assert!(ground.home.join(&installed.path).exists());

    // The bridge goes, and the terminal is still there: a bridge made after it finds it, with
    // what it wrote, and the program ends the way a program ends.
    wire.hang_up();
    let (status, listed) = ground.run(&installed, &["list", "--json"]);
    assert_eq!(status, Some(0));
    assert!(listed.contains("\"id\":\"t1\""), "{listed}");
    let mut again = Wire::open(ground.bridge(&installed, None));
    again.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    again.client.attach(id.clone(), Attach::new(SIZE).from(0));
    again.until("the screen it kept", |w| w.says("hello"));
    assert!(again.client.input(&id, &[4]));
    again.until("the end", |w| {
        w.has(|e| {
            matches!(
                e,
                Event::Ended {
                    exit: Exit::Code(0),
                    ..
                }
            )
        })
    });
    again.hang_up();
}

/// A terminal that was started before kablo moved runs from the former root. It comes back
/// through a bridge made with that root's binary when its account says so (nothing renewed it),
/// and once the machine's kablo renews it the terminal is the current root's and the former
/// root's copy, with the root itself, is gone. There is one kablo release to run, so the former
/// root's copy is the release's own file under another version's name.
///
/// A release that cannot be found is a failure here, not a skip: it is the one test that would
/// say the move left a terminal behind.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_started_in_the_former_root_comes_back_from_it_and_is_renewed_into_the_current_one() {
    let bundle = release().expect(
        "a kablo release to run: the one the pinned revision made (../kablo/dist or KABLO_DIST; `make kablo-bump` makes it)",
    );
    let mut ground = Ground::new("former-root");
    let channel = LocalChannel::new(ground.home.clone());
    let current = match ensure_here(&channel, &bundle, true) {
        Ok(installed) => installed,
        Err(Failure::Impossible(why)) => {
            eprintln!("SKIPPED: this machine is not one kablo is built for: {why:?}");
            return;
        }
        Err(other) => panic!("kablo was not installed: {other:?}"),
    };
    assert_eq!(current.root(), Root::Current);
    assert_eq!(
        current.path,
        format!(".local/share/bateri/kablo/{}/kablo", current.version)
    );

    // The release's file again under the former root, as a version that is older than it says.
    let former_dir = ground.home.join(".local/share/kablo/0.0.9-old");
    std::fs::create_dir_all(&former_dir).expect("the former root");
    std::fs::copy(ground.home.join(&current.path), former_dir.join("kablo")).expect("a copy");
    std::fs::set_permissions(
        former_dir.join("kablo"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("runnable");
    let former = Installed {
        version: "0.0.9-old".into(),
        path: Root::Former.path("0.0.9-old").expect("a path"),
        ..current.clone()
    };
    assert_eq!(former.root(), Root::Former);
    ground.kept = Some(ground.home.join(&former.path));

    // A terminal made from the former root's file, by a relay and a warden that call themselves
    // that version.
    let id = SessionId::new("t1").expect("an id");
    ground.made.push(id.clone());
    let mut wire = Wire::open(ground.bridge(&former, Some("0.0.9-old")));
    wire.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    let mut spec = NewSession::default();
    spec.argv = vec![b"/bin/cat".to_vec()];
    wire.client
        .new_terminal(id.clone(), spec, Attach::new(SIZE))
        .expect("a request");
    wire.until("the terminal", |w| {
        w.has(|e| matches!(e, Event::Attached { terminal, .. } if *terminal == id))
    });
    assert!(wire.client.input(&id, b"hello\n"));
    wire.until("the echo", |w| w.says("hello"));
    wire.hang_up();

    // No renewal: the account says the former root, and the bridge made with it finds the terminal.
    let mut again = Wire::open(ground.bridge(&former, None));
    again.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    again.client.attach(id.clone(), Attach::new(SIZE).from(0));
    again.until("the screen it kept", |w| w.says("hello"));
    again.hang_up();

    // The renewal, as the machine's kablo does it: the terminal's relay and warden are replaced by
    // the current root's file.
    let sockets = EnvChannel {
        inner: LocalChannel {
            limit: install::UPGRADE_LIMIT,
            ..LocalChannel::new(ground.home.clone())
        },
        sockets: ground.sockets.clone(),
    };
    let before = ground.processes();
    assert!(
        !before.is_empty()
            && before
                .iter()
                .all(|line| line.contains(&former_dir.to_string_lossy().into_owned())),
        "the terminal started in the former root: {before:?}"
    );
    assert!(upgrade_sessions(
        &sockets,
        &current,
        std::slice::from_ref(&id)
    ));
    // What runs for the terminal is the current root's file, relay and warden both (a warden is
    // replaced when it is quiet, so it takes a moment).
    let running = |from: &Path| {
        let from = from.to_string_lossy().into_owned();
        move |ground: &Ground| {
            let lines = ground.processes();
            !lines.is_empty() && lines.iter().all(|line| line.contains(&from))
        }
    };
    let in_former = ground.home.join(".local/share/kablo");
    let mut moved = false;
    for _ in 0..100 {
        if running(&ground.home.join(".local/share/bateri/kablo"))(&ground) {
            moved = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        moved,
        "the terminal runs from the current root: {:?}",
        ground.processes()
    );
    assert!(
        ground
            .processes()
            .iter()
            .all(|line| !line.contains(&in_former.to_string_lossy().into_owned())),
        "and nothing runs from the former one: {:?}",
        ground.processes()
    );

    // And the terminal is where the account says now.
    let mut last = Wire::open(ground.bridge(&current, None));
    last.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    last.client.attach(id.clone(), Attach::new(SIZE).from(0));
    last.until("the screen it kept", |w| w.says("hello"));
    assert!(last.client.input(&id, &[4]));
    last.until("the end", |w| {
        w.has(|e| {
            matches!(
                e,
                Event::Ended {
                    exit: Exit::Code(0),
                    ..
                }
            )
        })
    });
    last.hang_up();
}

/// Every look at this Mac's account tidies its kablo, not only the one that wrote the binary: a
/// terminal the ledger has no row of, that nobody has open and that runs an earlier release is
/// renewed by the look the next connection makes.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_look_at_this_mac_renews_a_terminal_nobody_keeps_though_the_binary_was_there_already() {
    let real = release().expect(
        "a kablo release to run: the one the pinned revision made (../kablo/dist or KABLO_DIST; `make kablo-bump` makes it)",
    );
    let mut ground = Ground::new("tidy-each-look");
    // The package is a release (a build for development moves only what the ledger has): the
    // release's own file under a release's name.
    let bundle = as_release(&real, "99.0.0", &ground.root.join("pkg"));
    let sockets = EnvChannel {
        inner: LocalChannel::new(ground.home.clone()),
        sockets: ground.sockets.clone(),
    };
    let current = match ensure_here(&sockets, &bundle, true) {
        Ok(installed) => installed,
        Err(Failure::Impossible(why)) => {
            eprintln!("SKIPPED: this machine is not one kablo is built for: {why:?}");
            return;
        }
        Err(other) => panic!("kablo was not installed: {other:?}"),
    };
    assert!(current.fresh && current.census.is_none());

    // The release's file again, as an earlier release's, in the current root.
    let old_dir = ground.home.join(".local/share/bateri/kablo/0.0.9");
    std::fs::create_dir_all(&old_dir).expect("an earlier release");
    std::fs::copy(ground.home.join(&current.path), old_dir.join("kablo")).expect("a copy");
    std::fs::set_permissions(
        old_dir.join("kablo"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("runnable");
    let old = Installed {
        version: "0.0.9".into(),
        path: Root::Current.path("0.0.9").expect("a path"),
        ..current.clone()
    };
    ground.kept = Some(ground.home.join(&old.path));

    // A terminal that the earlier release made, and nobody has open.
    let id = SessionId::new("t1").expect("an id");
    ground.made.push(id.clone());
    let mut wire = Wire::open(ground.bridge(&old, Some("0.0.9")));
    wire.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    let mut spec = NewSession::default();
    spec.argv = vec![b"/bin/cat".to_vec()];
    wire.client
        .new_terminal(id.clone(), spec, Attach::new(SIZE))
        .expect("a request");
    wire.until("the terminal", |w| {
        w.has(|e| matches!(e, Event::Attached { terminal, .. } if *terminal == id))
    });
    wire.hang_up();
    // The relay has seen the bridge go.
    let mut idle = false;
    for _ in 0..100 {
        let (_, listed) = ground.run(&current, &["list", "--json"]);
        if listed.contains("\"clients\":0") {
            idle = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(idle, "nobody has the terminal open");

    // The next connection: kablo is found, the machine is listed by the same call, and what runs
    // the earlier release is renewed.
    let found = ensure_here(&sockets, &bundle, true).expect("found");
    assert!(!found.fresh);
    let seen = found
        .census
        .clone()
        .expect("the machine, in the call that found kablo");
    assert!(seen.runs("0.0.9") && seen.has(&id));
    let tidied = tidy(&sockets, &found, &[]);
    assert_eq!(
        tidied.renewed,
        std::slice::from_ref(&id),
        "no row of the ledger's, and renewed: {seen:?}"
    );

    // What runs for the terminal is the package's file now, relay and warden both (a warden is
    // replaced when it is quiet, so it takes a moment). The terminal says the name it was given
    // when it was started (the test's variable) whatever file it runs from, so the directory of
    // the earlier release stays here; that it goes when nothing says its name is the machine
    // tests' (`prune_versions`).
    let from = ground.home.join(".local/share/bateri/kablo/99.0.0");
    let mut moved = false;
    for _ in 0..100 {
        let lines = ground.processes();
        if !lines.is_empty()
            && lines
                .iter()
                .all(|line| line.contains(&from.to_string_lossy().into_owned()))
        {
            moved = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        moved,
        "the terminal runs from the package's file: {:?}",
        ground.processes()
    );
    // The terminal is where it was.
    let (status, listed) = ground.run(&current, &["list", "--json"]);
    assert_eq!(status, Some(0));
    assert!(listed.contains("\"id\":\"t1\""), "{listed}");
}

/// The binary this machine runs, from `real`, under every target's name of a package of
/// `version`.
fn as_release(real: &Bundle, version: &str, dir: &Path) -> Bundle {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => kablo_proto::install::Target::MacosAarch64,
        ("macos", _) => kablo_proto::install::Target::MacosX86_64,
        (_, "aarch64") => kablo_proto::install::Target::LinuxAarch64,
        _ => kablo_proto::install::Target::LinuxX86_64,
    };
    let bytes = real
        .read(
            &real
                .artifact(target)
                .expect("the release has this machine's"),
        )
        .expect("its binary");
    std::fs::create_dir_all(dir).expect("package dir");
    let mut sums = String::new();
    for target in kablo_proto::install::Target::ALL {
        let name = kablo_proto::install::artifact_name(version, target).expect("name");
        std::fs::write(dir.join(&name), &bytes).expect("binary");
        sums.push_str(&format!("{}  {name}\n", install::sha256_hex(&bytes)));
    }
    sums.push_str(&format!("{}  LICENSE\n", install::sha256_hex(b"license")));
    std::fs::write(dir.join(kablo_proto::install::CHECKSUMS), sums).expect("sums");
    Bundle::open(dir).expect("a package")
}

/// A [`Channel`] that points the machine's kablo at the test's socket directory.
struct EnvChannel {
    inner: LocalChannel,
    sockets: PathBuf,
}

impl Channel for EnvChannel {
    fn run(&self, script: &str, input: &[u8]) -> io::Result<Reply> {
        let script = format!(
            "{}={}; export {}; {script}",
            sockdir_variable(),
            crate::upload::sq(&self.sockets.to_string_lossy()),
            sockdir_variable()
        );
        self.inner.run(&script, input)
    }
}

// ─── a pane over a real kablo ────────────────────────────────────────────

/// This Mac for the service, with the release the test has, below the test's own home and with
/// the test's own socket directory for everything kablo makes.
struct RealMac {
    bundle: Bundle,
    home: PathBuf,
    sockets: PathBuf,
    streams: std::sync::OnceLock<crate::kablo::service::Streams>,
    stand_in: StandIn,
}

/// What a test makes of this Mac to stand in for what it is not: the login shell of the machine,
/// and the server `prod`, which is this Mac under another name.
#[derive(Default)]
struct StandIn {
    /// The shell the programs the server runs are told to be logged in with (`SHELL`).
    shell: Option<PathBuf>,
    /// What the commands of `prod` may do; unset, `prod` is not a server.
    level: Mutex<Option<bt_core::CommandLevel>>,
    /// Whether each call to reach `prod` could ask for a password.
    asked: Mutex<Vec<bool>>,
    /// What the app does with what a program says to it (`kablo bateri …`): `Some` takes mail.
    mailer: Option<Arc<dyn Fn(crate::kablo::service::Letter) + Send + Sync>>,
    /// How late what the app says reaches kablo ([`Late`]): the line of a server that is this
    /// far away.
    late: Option<Duration>,
    /// What the app says after the request that holds these bytes reaches kablo this much later
    /// ([`Gap`]): a pane that attaches a moment after its terminal was made.
    gap: Option<(Vec<u8>, Duration)>,
    /// A holder that connects is in a pane of the app's, and so may be shown a terminal.
    panes: bool,
    /// How long kablo keeps an ended terminal for a client that asks: ten minutes for a person,
    /// a moment here ([`Ground::bridge`]), so that a test does not wait for one to go. Set by a
    /// test whose pane comes back for what an ended terminal wrote.
    end_keep: Option<Duration>,
    /// A second machine that is a server: every `ssh` is a call to it, and the pipe that asks
    /// for its terminal is in this pane.
    server: Option<FarMachine>,
}

/// The stand-in server's kablo, below a home and a socket directory of its own.
struct FarMachine {
    home: PathBuf,
    sockets: PathBuf,
    pane: bt_core::PaneUuid,
}

/// The name of the account of the stand-in server.
fn far_host() -> KabloHost {
    KabloHost {
        host: "rasp".to_owned(),
        port: None,
        argv: Vec::new(),
        config: String::new(),
        key: "u@rasp:22".to_owned(),
    }
}

/// A line to kablo that is as long as a network's: what is written reaches `to` after `late`,
/// in the order it was written. Dropped, it lets go of `to` once what was written has arrived.
struct Late {
    line: mpsc::Sender<(Instant, Vec<u8>)>,
}

impl Late {
    fn new(mut to: Box<dyn Write + Send>, late: Duration) -> Late {
        let (line, arrives) = mpsc::channel::<(Instant, Vec<u8>)>();
        thread::spawn(move || {
            while let Ok((written, bytes)) = arrives.recv() {
                thread::sleep((written + late).saturating_duration_since(Instant::now()));
                if to.write_all(&bytes).and_then(|()| to.flush()).is_err() {
                    break;
                }
            }
        });
        Late { line }
    }
}

impl Write for Late {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.line
            .send((Instant::now(), bytes.to_vec()))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A line to kablo that holds back what follows one request: what is written after the write that
/// holds `after` reaches `to` `gap` later, once, and in the order it was written. The request that
/// makes a terminal carries its program's words, so what it holds back is the pane's attach: the
/// pane comes a moment after its terminal was made, as one does at a launch that brings back many
/// tabs, and the program has started and asked by then.
struct Gap {
    line: mpsc::Sender<Vec<u8>>,
}

impl Gap {
    fn new(mut to: Box<dyn Write + Send>, after: Vec<u8>, gap: Duration) -> Gap {
        let (line, arrives) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            let (mut seen, mut waited) = (false, false);
            while let Ok(bytes) = arrives.recv() {
                if seen && !waited {
                    thread::sleep(gap);
                    waited = true;
                }
                if to.write_all(&bytes).and_then(|()| to.flush()).is_err() {
                    break;
                }
                seen |= bytes.windows(after.len()).any(|window| window == after);
            }
        });
        Gap { line }
    }
}

impl Write for Gap {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.line
            .send(bytes.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RealMac {
    /// The home and the socket directory of the machine of `host`.
    fn machine(&self, host: &KabloHost) -> (&Path, &Path) {
        match &self.stand_in.server {
            Some(far) if host.key == far_host().key => (&far.home, &far.sockets),
            _ => (&self.home, &self.sockets),
        }
    }

    /// kablo put where the machine of `host` keeps it, unless it is there. The channel is
    /// pointed at the test's socket directory: the look at the machine lists the test's
    /// terminals, never the user's.
    fn installed_on(&self, host: &KabloHost) -> Result<Installed, Failure> {
        let (home, sockets) = self.machine(host);
        let channel = EnvChannel {
            inner: LocalChannel::new(home.to_owned()),
            sockets: sockets.to_owned(),
        };
        ensure_here(&channel, &self.bundle, true)
    }
}

impl Backend for RealMac {
    fn pane(&self, _: &Peer) -> PaneFound {
        if let Some(far) = &self.stand_in.server {
            PaneFound::In(PaneInfo {
                tab: Some(far.pane.clone()),
                ..PaneInfo::default()
            })
        } else if self.stand_in.panes {
            PaneFound::In(PaneInfo::default())
        } else {
            PaneFound::Nowhere
        }
    }

    fn route(&self, _: &[String]) -> Option<KabloHost> {
        self.stand_in.server.is_some().then(far_host)
    }

    fn master(&self, _: &KabloHost) -> Result<Option<Vec<Vec<u8>>>, Refusal> {
        Ok(None)
    }

    fn master_made(&self, _: &KabloHost, _: u8) -> Result<(), Refusal> {
        Ok(())
    }

    fn install(&self, server: &KabloHost, _: &[SessionId]) -> Result<Installed, Refusal> {
        self.installed_on(server).map_err(|_| Refusal::plain())
    }

    fn version(&self) -> Option<String> {
        Some(self.bundle.version().to_owned())
    }

    /// The same look as the first one: kablo is written where it is not.
    fn refresh(&self, server: &KabloHost, _: &[SessionId]) -> Option<Installed> {
        self.installed_on(server).ok()
    }

    fn carry(&self, server: &KabloHost, installed: &Installed) -> io::Result<Carried> {
        let (home, sockets) = self.machine(server);
        let mut command = bridge_command(home, installed)?;
        command.env(sockdir_variable(), sockets).env(
            "KABLO_TEST_END_KEEP_MS",
            self.stand_in
                .end_keep
                .unwrap_or(Duration::from_millis(200))
                .as_millis()
                .to_string(),
        );
        // The programs the server runs find the files of this machine in the test's home.
        command.env("HOME", home);
        if let Some(shell) = &self.stand_in.shell {
            command.env("SHELL", shell);
        }
        let mut carried = start(command)?;
        if let Some(late) = self.stand_in.late {
            carried.writer = Box::new(Late::new(carried.writer, late));
        }
        if let Some((after, gap)) = &self.stand_in.gap {
            carried.writer = Box::new(Gap::new(carried.writer, after.clone(), *gap));
        }
        Ok(carried)
    }

    fn reach(
        &self,
        args: &[String],
        ask: crate::ssh_route::Ask,
        _: &dyn Fn(&str) -> Vec<SessionId>,
    ) -> Result<crate::kablo::service::Reached, String> {
        self.stand_in
            .asked
            .lock()
            .expect("lock")
            .push(matches!(ask, crate::ssh_route::Ask::Sheet(_)));
        let level = *self.stand_in.level.lock().expect("lock");
        match (args.first().map(String::as_str), level) {
            (Some("prod"), Some(level)) => Ok(crate::kablo::service::Reached {
                server: super::host(),
                level,
            }),
            (name, _) => Err(format!(
                "{} is not a server bateri keeps terminals on",
                name.unwrap_or("the server")
            )),
        }
    }

    fn serving(&self, streams: crate::kablo::service::Streams) {
        let _ = self.streams.set(streams);
    }

    fn takes_mail(&self) -> bool {
        self.stand_in.mailer.is_some()
    }

    fn mail(&self, letter: crate::kablo::service::Letter) {
        if let Some(mailer) = &self.stand_in.mailer {
            mailer(letter);
        }
    }

    // This Mac's connection needs no ssh to be there: the account's key is all the service asks.
    fn command(
        &self,
        server: &KabloHost,
        command: kablo_proto::v1::stream::Command,
        _: crate::ssh_route::Ask,
        wait: Duration,
    ) -> Result<crate::kablo::remote::RemoteCommand, String> {
        self.streams
            .get()
            .ok_or_else(|| "the service is not running".to_owned())?
            .command(&server.key, command, wait)
    }

    fn connection(
        &self,
        server: &KabloHost,
        host: &str,
        port: u16,
        _: crate::ssh_route::Ask,
        wait: Duration,
    ) -> Result<crate::kablo::remote::RemoteStream, String> {
        self.streams
            .get()
            .ok_or_else(|| "the service is not running".to_owned())?
            .connection(&server.key, host, port, wait)
    }
}

/// What a pane's session says to its owner: only the end of the program is kept.
#[derive(Default)]
struct Ends {
    exit: Mutex<Option<Option<i32>>>,
    changed: std::sync::Condvar,
}

impl Ends {
    fn waits(&self) -> Option<Option<i32>> {
        let exit = self.exit.lock().expect("lock");
        let (exit, _) = self
            .changed
            .wait_timeout_while(exit, Duration::from_secs(20), |exit| exit.is_none())
            .expect("lock");
        *exit
    }
}

impl bt_core::Wake for Ends {
    fn wake(&self) {}
    fn child_exit(&self, code: Option<i32>) {
        *self.exit.lock().expect("lock") = Some(code);
        self.changed.notify_all();
    }
    fn copy_to_clipboard(&self, _: String) {}
    fn title_changed(&self) {}
    fn search_changed(&self) {}
    fn command_started(&self) {}
    fn phase_edge(&self) {}
    fn remote_command_edge(&self) {}
    fn mirror_changed(&self) {}
    fn environment_changed(&self) {}
    fn remote_up(&self) {}
    fn remote_typed(&self) {}
    fn link_hover_lost(&self) {}
    fn pointer_changed(&self) {}
    fn blocks_changed(&self) {}
    fn unseen_changed(&self) {}
    fn program_status_changed(&self) {}
    fn screen_changed(&self) {}
    fn notification(&self) {}
}

/// The grid's text, one row to a line.
fn screen(session: &bt_core::Session) -> String {
    let mut rows: Vec<Vec<char>> = Vec::new();
    session.frame(
        |cell| {
            let (row, col) = (usize::from(cell.row), usize::from(cell.col));
            if rows.len() <= row {
                rows.resize(row + 1, Vec::new());
            }
            if rows[row].len() <= col {
                rows[row].resize(col + 1, ' ');
            }
            rows[row][col] = cell.ch.unwrap_or(' ');
        },
        |_| (),
        &mut bt_core::Blocks::default(),
        &mut bt_core::SelectionRuns::default(),
        &mut bt_core::SearchRuns::default(),
        &mut bt_core::TrackMarks::default(),
        &mut bt_core::Clusters::default(),
        &mut bt_core::Pictures::default(),
        &mut bt_core::Leads::default(),
        bt_core::ScrollGlide::default(),
        bt_core::DockBudget {
            share: 0.5,
            cols: 80,
        },
    );
    rows.iter()
        .map(|row| row.iter().collect::<String>().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn shows(session: &bt_core::Session, needle: &str) -> bool {
    screen(session).contains(needle)
}

fn waits_for(what: &str, ready: impl FnMut() -> bool) {
    waits_for_within(20, what, ready);
}

/// [`waits_for`] up to `seconds`: for megabytes, which a busy machine is slow about.
fn waits_for_within(seconds: u64, what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("{what}");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_over_a_real_kablo_shows_what_the_program_writes_types_into_it_is_sized_by_it_and_hears_its_end()
 {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("pane");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // The program: says the identity it was given, then its size, waits for a line, says it
    // again and the line, and ends with 3.
    let script = r#"env | grep -E '^(TERM_PROGRAM|TERM_SESSION_ID|BATERI_TAB_URL|LC_BATERI_TAB_URL|LC_TERMINAL|TERM|COLORTERM|PWD)=' | sort | sed 's/^/ENV:/'
pixels() { command -v python3 >/dev/null && python3 -c "import fcntl,termios,struct;print('PIX:%d,%d'%struct.unpack('HHHH',fcntl.ioctl(0,termios.TIOCGWINSZ,bytes(8)))[2:])" || echo PIX:none; }
printf 'READY\n'; stty size; pixels; read line; printf 'GOT:%s\n' "$line"; stty size; pixels; exit 3"#;
    let options = bt_core::SessionOptions {
        command: Some((
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), script.to_owned()],
        )),
        working_directory: Some(ground.home.clone()),
        home: None,
        env: std::collections::HashMap::new(),
        cols: 80,
        rows: 24,
        cell_px: (9, 18),
        terminal: bt_core::TerminalOptions {
            scrollback: 100,
            osc52: bt_core::Osc52::Off,
            cursor: bt_core::CaretShape::default(),
            blink: bt_core::CursorBlink::default(),
        },
        theme: bt_core::Theme::BATERI,
        dock: false,
        cluster: true,
        initial_input: None,
        shell_marks: false,
        pane_uuid: bt_core::PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0"),
        hostname: None,
        replay: None,
        views: None,
    };
    let (spec, size) = new_session(&options.child_launch(), 1000);
    assert_eq!(
        (size.cols, size.rows, size.xpixel, size.ypixel),
        (80, 24, 720, 432),
        "the cells and the pixels the program is told"
    );
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    // The terminal is the Mac's, in the ledger with the pane, and the program's id is known.
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.push(id.clone());
    assert!(stream.pid.get().is_some_and(|pid| pid > 1));

    let ends = Arc::new(Ends::default());
    let session =
        bt_core::Session::streamed(options, Arc::clone(&ends) as Arc<dyn bt_core::Wake>, stream)
            .expect("a session over the stream");
    assert!(session.is_streamed());

    // What the program writes is on the grid, and the size it has is the grid's.
    waits_for("the program's first words", || shows(&session, "READY"));
    waits_for("its size", || shows(&session, "24 80"));
    // The pixels of the cells the session has are the terminal's (the program reads them with
    // `TIOCGWINSZ`); a machine without python3 says so and the claim is not made.
    waits_for("its pixels", || shows(&session, "PIX:"));
    let has_python = !shows(&session, "PIX:none");
    if has_python {
        assert!(shows(&session, "PIX:720,432"), "{}", screen(&session));
    }
    // The identity the pane gave the program is what it got: the outward contract's variables
    // are the session's, kablo carries them as they are.
    let screen_now = screen(&session);
    for line in [
        "ENV:BATERI_TAB_URL=bateri://tab/5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0",
        "ENV:LC_BATERI_TAB_URL=bateri://tab/5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0",
        "ENV:LC_TERMINAL=bateri",
        "ENV:TERM=xterm-256color",
        "ENV:COLORTERM=truecolor",
        "ENV:TERM_PROGRAM=bateri",
        "ENV:TERM_SESSION_ID=5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0",
    ] {
        assert!(screen_now.contains(line), "{line}\n{screen_now}");
    }

    // A new size reaches the program: the terminal is sized through the service.
    assert!(session.resize(50, 12, (7, 15)));
    // What the pane types reaches the program.
    session.write(b"typed\r");
    waits_for("the typed line", || shows(&session, "GOT:typed"));
    waits_for("the new size", || shows(&session, "12 50"));
    if has_python {
        waits_for("the new pixels", || shows(&session, "PIX:350,180"));
    }
    // The program ends with 3: the session is told, after the last of its bytes.
    assert_eq!(ends.waits(), Some(Some(3)));
    assert!(shows(&session, "GOT:typed"));
    drop(session);
    service.stop();
}

/// A ⌘-click that opens a path in a program, over a real kablo, the two ways the words reach it:
/// as this Mac's own command (the link of the program, then the line and the path) and as a
/// server's (the one constant line of shell, the program's name as its `$0`, then the same
/// words). Either way the program is the machine's link of the program that is followed under
/// that name, the path is one word whatever is in it and nothing of it is run, the program starts
/// in the folder, it is told what terminal it is in, and the terminal ends with it.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_opened_for_a_path_runs_in_a_real_kablo_in_its_folder_and_ends_the_terminal_with_it() {
    use crate::open_with;

    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("open");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // The program the machine follows under the name `demo`: it writes the words it was given,
    // the terminal it is in and the folder it is in, and ends with 7.
    let bin = ground.home.join(".local/share/bateri/apps/bin");
    std::fs::create_dir_all(&bin).expect("the programs' links");
    let program = bin.join("demo");
    std::fs::write(
        &program,
        r#"#!/bin/sh
{
  printf 'ARGS:%s\n' "$#"
  for word in "$@"; do printf 'ARG:%s\n' "$word"; done
  printf 'TERM:%s\n' "$TERM"
  printf 'PWD:%s\n' "$(pwd -P)"
  printf 'NOTE:%s\n' "$BT_NOTE"
  printf 'LARGE:%s\n' "$(printf %s "$BT_LARGE_0$BT_LARGE_1$BT_LARGE_2$BT_LARGE_3" | wc -c | tr -d ' ')"
  printf 'SEEN:%s\n' "$(ps -axww -o args= 2>/dev/null | grep -c "$BT_SEEK")"
} > "$BT_RECORD"
exit 7
"#,
    )
    .expect("the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");

    // A folder with a space in it and a file whose name is shell text: it is one word, and
    // nothing of it is run.
    let folder = ground.root.join("a b");
    std::fs::create_dir(&folder).expect("the folder");
    let file = folder.join("it's $(touch pwned) \"q\";x.txt");
    std::fs::write(&file, "text").expect("the file");
    let path = file.to_str().expect("a path of text").to_owned();
    let folder_text = folder.to_str().expect("text").to_owned();
    let physical = std::fs::canonicalize(&folder).expect("the folder");

    let here = open_with::argv_here(&bin, "demo", Some(12), &path).expect("words");
    let server = open_with::argv_server("demo", Some(12), &path).expect("words");
    let directory = open_with::directory(open_with::Thing::File, &path);
    assert_eq!(directory, folder_text);

    // A value that is carried, of this run alone: no other process of the machine has it in
    // its words by chance (a command line that names this test would).
    let mark = format!(
        "carried-{}-{}-7",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos())
    );
    let ways = [
        ("here", here, "7C3A4F5E-6D7C-4B9A-AFB1-C7D6E5F40312"),
        ("server", server, "8D4B5A6F-7E8D-4CAB-B0C2-D8E7F6A51423"),
    ];
    for (way, argv, pane) in ways {
        let record = ground.root.join(format!("record-{way}"));
        let mut options = bt_core::SessionOptions {
            command: Some((argv[0].clone(), argv[1..].to_vec())),
            working_directory: Some(PathBuf::from(&directory)),
            pane_uuid: bt_core::PaneUuid::parse(pane),
            ..plain_options("", &folder)
        };
        // Where the program writes: the environment the pane gives its program. On a server the
        // link is found by `$HOME`, which here is the test's home.
        options.env.insert(
            "BT_RECORD".to_owned(),
            record.to_str().expect("text").to_owned(),
        );
        // What the person's shell has, given to a program that reads no startup file: a value
        // a shell would take apart or run is one value, and nothing of it is run. And what is
        // said of the pane itself is not the shell's to say.
        options.env.insert(
            "BT_NOTE".to_owned(),
            format!("a b $(touch pwned) 'q' \"d\" {mark}"),
        );
        // What the program looks for among the words of every process: the mark, written so
        // that the search's own words do not hold it.
        options.env.insert(
            "BT_SEEK".to_owned(),
            format!("{}[7]", &mark[..mark.len() - 1]),
        );
        options.env.insert("TERM".to_owned(), "dumb".to_owned());
        // As much as is ever carried (256 KiB, no variable over 64 KiB): the request holds it
        // and the program starts with it.
        for at in 0..4 {
            options
                .env
                .insert(format!("BT_LARGE_{at}"), "x".repeat(60 * 1024));
        }
        let (mut spec, size) = new_session(&options.child_launch(), 100);
        if way == "server" {
            // What the service asks of kablo for a pane that was opened for a program.
            let mut asked = crate::kablo::service::program_session(&argv, Some(&directory));
            asked.history = spec.history;
            asked.env = spec.env;
            asked.env.push((
                b"HOME".to_vec(),
                ground.home.as_os_str().as_encoded_bytes().to_vec(),
            ));
            spec = asked;
        }
        // The words of the request are the words that were made, and nothing else.
        assert_eq!(
            spec.argv,
            argv.iter()
                .map(|word| word.as_bytes().to_vec())
                .collect::<Vec<_>>(),
            "{way}"
        );
        assert_eq!(
            spec.cwd.as_deref(),
            Some(directory.as_bytes()),
            "{way}: the folder"
        );

        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service
            .open_local_wait(&pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        for id in ledger.terminals_of(ACCOUNT) {
            if !ground.made.contains(&id) {
                ground.made.push(id);
            }
        }
        ground.kept = Some(PathBuf::from(&kablo));
        assert!(stream.pid.get().is_some_and(|pid| pid > 1), "{way}");
        let ends = Arc::new(Ends::default());
        let session = bt_core::Session::streamed(
            options,
            Arc::clone(&ends) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream");

        // The terminal ends with the program, and says how it ended.
        assert_eq!(ends.waits(), Some(Some(7)), "{way}");
        drop(session);
        let said = std::fs::read_to_string(&record).unwrap_or_default();
        assert_eq!(
            said.lines().collect::<Vec<_>>(),
            [
                "ARGS:2".to_owned(),
                "ARG:+12".to_owned(),
                format!("ARG:{path}"),
                "TERM:xterm-256color".to_owned(),
                format!("PWD:{}", physical.display()),
                format!("NOTE:a b $(touch pwned) 'q' \"d\" {mark}"),
                format!("LARGE:{}", 4 * 60 * 1024),
                // What was carried is the program's environment and no process's words: the
                // values are the person's, and a process's words are for every account to read.
                "SEEN:0".to_owned(),
            ],
            "{way}"
        );
    }
    // And kablo keeps nothing of it in a file: not in its sockets' folder, not under the home.
    let mut folders = vec![ground.root.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() && !name.to_string_lossy().starts_with("record-") {
                let bytes = std::fs::read(&path).unwrap_or_default();
                assert!(
                    !bytes
                        .windows(mark.len())
                        .any(|window| window == mark.as_bytes()),
                    "{} holds a value that was carried",
                    path.display()
                );
            }
        }
    }
    // Nothing of the file's name was run, here or on a server.
    assert!(!folder.join("pwned").exists());
    assert!(!ground.root.join("pwned").exists());
    service.stop();
}

/// A program that was asked for ([`crate::open_with::ask_for_program`]) is started through the
/// `start` bateri writes, over a real kablo: a `claude` of Claude Code's own shell loses what
/// marks it and is given the hook, its process is the one `start` was (nothing is left between),
/// and a program that is not there is told the way it was before `start` (nothing is started).
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_that_was_asked_for_is_started_by_start_in_a_real_kablo() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("start");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // The files of the machine are the ones the files script writes when the account is made (the
    // hook is the setting's, which this backend does not turn on: it is written after).
    let shell = ground.home.join(".local/share/bateri/shell");
    let hook = r#"{"hooks":{}}"#;
    let bin = ground.home.join("fakebin");
    std::fs::create_dir_all(&bin).expect("bin");
    let program = bin.join("claude");
    std::fs::write(
        &program,
        r#"#!/bin/sh
{
  printf 'N:%s\n' "$#"
  for word in "$@"; do printf 'ARG:%s\n' "$word"; done
  printf 'CLAUDECODE:%s\n' "${CLAUDECODE-unset}"
  printf 'SESSION:%s\n' "${CLAUDE_CODE_SESSION_ID-unset}"
  printf 'MINE:%s\n' "${CLAUDE_MINE-unset}"
  printf 'PARENT:%s\n' "$(ps -o comm= -p "$PPID" | tr -d ' ' | sed 's|.*/||')"
} > "$BT_RECORD"
exit 5
"#,
    )
    .expect("the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let folder = ground.root.join("work");
    std::fs::create_dir(&folder).expect("the folder");
    let directory = folder.to_str().expect("text").to_owned();

    let open = |ground: &mut Ground, words: &[&str], pane: &str, record: &Path| {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let mut options = bt_core::SessionOptions {
            command: Some((words[0].clone(), words[1..].to_vec())),
            working_directory: Some(PathBuf::from(&directory)),
            pane_uuid: bt_core::PaneUuid::parse(pane),
            ..plain_options("", &folder)
        };
        options.env.insert(
            "BT_RECORD".to_owned(),
            record.to_str().expect("text").to_owned(),
        );
        let (spec, size) = new_session(&options.child_launch(), 100);
        let mut asked = crate::kablo::service::program_session(&words, Some(&directory));
        asked.history = spec.history;
        asked.env = spec.env;
        let path = format!("{}:/usr/bin:/bin", bin.display());
        for (name, value) in [
            ("HOME", ground.home.to_str().expect("text")),
            ("PATH", path.as_str()),
            // What Claude Code's own shell has, and what is the person's.
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "abc"),
            ("CLAUDE_MINE", "kept"),
        ] {
            asked
                .env
                .push((name.as_bytes().to_vec(), value.as_bytes().to_vec()));
        }
        assert_eq!(
            asked.program,
            Some(kablo_proto::v1::ProgramEnd::Closes),
            "a program that was asked for says so"
        );
        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service.open_local_wait(&pane, asked, size, Duration::from_secs(30));
        for id in ledger.terminals_of(ACCOUNT) {
            if !ground.made.contains(&id) {
                ground.made.push(id);
            }
        }
        ground.kept = Some(PathBuf::from(&kablo));
        stream.map(|stream| (options, stream))
    };

    // The first terminal makes the account, which writes the files; nothing of it is looked at.
    let warm = ground.root.join("record-warm");
    let (options, stream) = open(
        &mut ground,
        &["true"],
        "6B2A3E4D-5C6B-4A89-9EA0-B6C5D4E30288",
        &warm,
    )
    .expect("a terminal of this Mac");
    let ends = Arc::new(Ends::default());
    let session =
        bt_core::Session::streamed(options, Arc::clone(&ends) as Arc<dyn bt_core::Wake>, stream)
            .expect("a session over the stream");
    assert_eq!(ends.waits(), Some(Some(0)));
    drop(session);
    for file in ["start", "wrap/claude"] {
        assert!(
            shell.join(file).is_file(),
            "{file} is written with the account"
        );
    }
    std::fs::create_dir_all(shell.join("agents")).expect("agents");
    std::fs::write(shell.join("agents/claude.json"), hook).expect("the hook");

    // The words are one each, a space in one of them too.
    let record = ground.root.join("record-claude");
    let (options, stream) = open(
        &mut ground,
        &["claude", "one", "two words"],
        "7C3A4F5E-6D7C-4B9A-AFB1-C7D6E5F40399",
        &record,
    )
    .expect("a terminal of this Mac");
    let ends = Arc::new(Ends::default());
    let session =
        bt_core::Session::streamed(options, Arc::clone(&ends) as Arc<dyn bt_core::Wake>, stream)
            .expect("a session over the stream");
    assert_eq!(ends.waits(), Some(Some(5)));
    drop(session);
    let said = std::fs::read_to_string(&record).unwrap_or_default();
    assert_eq!(
        said.lines().collect::<Vec<_>>(),
        [
            "N:4".to_owned(),
            "ARG:--settings".to_owned(),
            format!("ARG:{hook}"),
            "ARG:one".to_owned(),
            "ARG:two words".to_owned(),
            // What marks Claude Code's own shell is not in what it started; the person's own
            // names are.
            "CLAUDECODE:unset".to_owned(),
            "SESSION:unset".to_owned(),
            "MINE:kept".to_owned(),
            // `start` and the wrapper ended in the program: its parent is kablo's, not a shell.
            "PARENT:kablo".to_owned(),
        ]
    );

    // No `start` on the machine: the program as it was asked for, with what it was given.
    std::fs::remove_file(shell.join("start")).expect("removed");
    let record = ground.root.join("record-plain");
    let (options, stream) = open(
        &mut ground,
        &["claude", "one"],
        "8D4B5A6F-7E8D-4CAB-B0C2-D8E7F6A51499",
        &record,
    )
    .expect("a terminal of this Mac");
    let ends = Arc::new(Ends::default());
    let session =
        bt_core::Session::streamed(options, Arc::clone(&ends) as Arc<dyn bt_core::Wake>, stream)
            .expect("a session over the stream");
    assert_eq!(ends.waits(), Some(Some(5)));
    drop(session);
    let said = std::fs::read_to_string(&record).unwrap_or_default();
    assert_eq!(
        said.lines().take(2).collect::<Vec<_>>(),
        ["N:1", "ARG:one"],
        "no `start`, no hook"
    );

    // A program that is not there is refused, and nothing is started.
    let record = ground.root.join("record-none");
    let refused = open(
        &mut ground,
        &["no-such-program-here", "x"],
        "9E5C6B70-8F9E-4DBC-81D3-E9F8A7B62500",
        &record,
    );
    assert!(
        refused.is_err(),
        "a program that is not there is not started"
    );
    assert!(!record.exists());
    service.stop();
}

/// The options of a session whose program is `script` run by `/bin/sh`, the way a pane's shell is
/// started on this machine: behind `login(1)` on macOS (the program is its child, and `login`
/// is root's), the program itself elsewhere.
fn behind_login(
    script: &str,
    home: &std::path::Path,
) -> (bt_core::SessionOptions, crate::jobs::ShellParent) {
    let (command, parent) = if cfg!(target_os = "macos") {
        let user = std::env::var("USER").unwrap_or_else(|_| "nobody".to_owned());
        (
            (
                "/usr/bin/login".to_owned(),
                vec![
                    "-qflp".to_owned(),
                    user,
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    script.to_owned(),
                ],
            ),
            crate::jobs::ShellParent::Login,
        )
    } else {
        (
            (
                "/bin/sh".to_owned(),
                vec!["-c".to_owned(), script.to_owned()],
            ),
            crate::jobs::ShellParent::Direct,
        )
    };
    let options = bt_core::SessionOptions {
        command: Some(command),
        working_directory: Some(home.to_owned()),
        home: None,
        env: std::collections::HashMap::new(),
        cols: 80,
        rows: 24,
        cell_px: (9, 18),
        terminal: bt_core::TerminalOptions {
            scrollback: 100,
            osc52: bt_core::Osc52::Off,
            cursor: bt_core::CaretShape::default(),
            blink: bt_core::CursorBlink::default(),
        },
        theme: bt_core::Theme::BATERI,
        dock: false,
        cluster: true,
        initial_input: None,
        shell_marks: false,
        pane_uuid: bt_core::PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F1"),
        hostname: None,
        replay: None,
        views: None,
    };
    (options, parent)
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_over_a_real_kablo_is_found_and_read_by_its_childs_pid_behind_login_too() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("tty");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // A password prompt's modes (canonical, no echo), then a wait.
    let (options, parent) = behind_login(
        "stty icanon -echo; printf 'READY\\n'; exec sleep 60",
        &ground.home,
    );
    let (spec, size) = new_session(&options.child_launch(), 100);
    let pane = options.pane_uuid.clone().expect("a pane");
    let mut stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.push(id);
    // The stream's ops read the terminal by the program's pid, as a pane makes them.
    stream.ops = Arc::new(crate::jobs::StreamTty::new(stream.ops, parent));
    let ends = Arc::new(Ends::default());
    let session = bt_core::Session::streamed(options, ends as Arc<dyn bt_core::Wake>, stream)
        .expect("a session over the stream");
    waits_for("the program's first words", || shows(&session, "READY"));

    let pid = session.child_pid().expect("a pid");
    // What kablo says the pid is: the process `login` runs, the one the pane's shell is the
    // child of — or, where there is no login, the program itself.
    if cfg!(target_os = "macos") {
        use crate::jobs::ProcessTable;
        assert_eq!(crate::jobs::SystemTable.name(pid).as_deref(), Some("login"));
    }
    // The terminal is found by the kernel's record of the pane's process, and it is the one the
    // pane's shell is on.
    let device = crate::jobs::pane_terminal(parent, pid).expect("the pane's terminal");
    assert_eq!(session.terminal_device(), Some(device));
    assert_eq!(crate::jobs::session_device(&session), Some(device));
    // A process of the pane is in the pane: the program the shell was made into.
    let shell = {
        use crate::jobs::ProcessTable;
        crate::jobs::SystemTable
            .children(pid)
            .first()
            .copied()
            .unwrap_or(pid)
    };
    assert_eq!(crate::jobs::controlling_terminal(shell), Some(device));
    // The modes the program set are the ones read, and the shell's group is in front.
    let modes = bt_core::TtyModes {
        canonical: true,
        echo: false,
    };
    waits_for("the program's modes from the outside", || {
        session.tty_modes(crate::jobs::tty_modes) == Some(modes)
    });
    let reading = session.tty_reading().expect("a reading");
    assert_eq!(reading.modes, modes);
    {
        use crate::jobs::ProcessTable;
        assert_eq!(
            reading.foreground,
            crate::jobs::SystemTable
                .groups(shell)
                .map(|groups| groups.own)
        );
    }
    assert!(reading.foreground.is_some_and(|group| group > 1));
    // The questions that were always the process table's work the same by the stream's pid:
    // the shell is in front, and the pane's processes are the shell and what it started.
    assert_eq!(
        crate::jobs::foreground(parent, pid, &crate::jobs::SystemTable),
        crate::jobs::Foreground::Idle
    );
    assert!(!crate::jobs::job_in_foreground(
        parent,
        pid,
        &crate::jobs::SystemTable
    ));
    assert_eq!(
        crate::ports::pane_pids(parent, pid, &crate::jobs::SystemTable, &[])[0],
        shell
    );

    // A program that has ended is not asked: its pid may be another process's now.
    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    waits_for("the session to see the end", || !session.reader_alive());
    assert_eq!(session.tty_reading(), None);
    assert_eq!(session.terminal_device(), None);
    drop(session);
    service.stop();
}

/// The options of a pane over `/bin/sh` running `script`, without the integration's marks.
/// The Mac restarts with a pane open: no process and no socket of its terminal is left, and the
/// next bateri shows the pane the same terminal, started again, with what was on it — the line it
/// is given ready typed into the new shell. The one after that finds it living, and starts and
/// types nothing.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_of_this_mac_is_shown_its_terminal_again_after_the_machine_restarts() {
    use bt_core::{DockState, InitialInput, RecordState, ShellPhase};

    let (Some(first), Some(second), Some(third)) = (release(), release(), release()) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("again");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), first.version())
            .expect("a path");
    // The wrapper bateri gives zsh, out of a copy: zsh may write beside it.
    let wrapper = ground.root.join("wrapper");
    std::fs::create_dir(&wrapper).expect("the wrapper");
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/shell/zsh");
    for entry in std::fs::read_dir(assets).expect("the wrapper's files") {
        let entry = entry.expect("a file");
        std::fs::copy(entry.path(), wrapper.join(entry.file_name())).expect("copied");
    }
    let work = ground.root.join("work");
    std::fs::create_dir(&work).expect("the folder");

    let ledger = Arc::new(Ledger::memory());
    let home = ground.home.clone();
    let sockets = ground.sockets.clone();
    // One bateri: its service, and the pane it shows.
    let open = |bundle: Bundle, ready: Option<&str>| {
        let backend = RealMac {
            bundle,
            home: home.clone(),
            sockets: sockets.clone(),
            streams: Default::default(),
            stand_in: Default::default(),
        };
        let service = Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger))
            .expect("a service");
        let mut options = bt_core::SessionOptions {
            command: Some((
                "/bin/zsh".to_owned(),
                vec!["-l".to_owned(), "-i".to_owned()],
            )),
            dock: true,
            shell_marks: true,
            initial_input: ready.map(InitialInput::ready),
            ..plain_options("", &home)
        };
        options.terminal.scrollback = 1000;
        for (name, value) in [("HOME", &home), ("ZDOTDIR", &wrapper)] {
            options
                .env
                .insert(name.to_owned(), value.to_str().expect("text").to_owned());
        }
        let (spec, size) = new_session(&options.child_launch(), 1000);
        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service
            .open_local_kept_wait(&pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        let pid = stream.pid.clone();
        let session = bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream");
        (service, session, pid)
    };
    let at_prompt = |session: &bt_core::Session| {
        session
            .shell_state()
            .is_some_and(|state| state.phase == ShellPhase::Input)
    };
    let typed = |session: &bt_core::Session| {
        let mut dock = DockState::default();
        session.dock_state(&mut dock);
        dock.buffer
    };
    // How the command whose line holds `text` stands.
    let stands = |session: &bt_core::Session, text: &str| {
        session
            .command_records()
            .iter()
            .find(|record| record.text.contains(text))
            .map(|record| record.state)
    };
    let ended = |session: &bt_core::Session, text: &str, code: i32| {
        matches!(
            stands(session, text),
            Some(RecordState::Finished { exit: Some(exit), .. }) if exit == code
        )
    };

    // The first bateri: two commands, one that fails, in a folder the shell is moved to.
    let (service, session, pid) = open(first, None);
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(&kablo));
    ground.made.push(id.clone());
    waits_for("the first prompt", || at_prompt(&session));
    session.write(b"true\r");
    waits_for("the command that ends well", || ended(&session, "true", 0));
    session.write(b"false\r");
    waits_for("the command that fails", || ended(&session, "false", 1));
    session.write(b"cd ../work 2>/dev/null || cd ");
    session.write(work.to_str().expect("text").as_bytes());
    session.write(b"; echo one-$((6*7))\r");
    waits_for("the words of the first life", || shows(&session, "one-42"));
    waits_for("the prompt after them", || at_prompt(&session));
    let kept = ground
        .home
        .join(".local/share/bateri/kept")
        .join(id.as_str());
    waits_for("the record below the test's home", || kept.is_dir());
    let before = pid.get().expect("a process");
    drop(session);
    service.stop();
    ground.switch_off();

    // The next one, after the machine is up: the same terminal, started again.
    let (service, session, pid) = open(second, Some("ssh prod"));
    assert_eq!(
        ledger.terminals_of(ACCOUNT),
        std::slice::from_ref(&id),
        "the same number"
    );
    let again = pid.get().expect("a process");
    assert_ne!(again, before, "a new process");
    waits_for("what was on it", || shows(&session, "one-42"));
    waits_for("the ready line, typed and not run", || {
        typed(&session) == "ssh prod"
    });
    assert!(
        matches!(
            stands(&session, "true"),
            Some(RecordState::Restored { failed: false })
        ),
        "{:?}",
        session.command_records()
    );
    assert!(
        matches!(
            stands(&session, "false"),
            Some(RecordState::Restored { failed: true })
        ),
        "{:?}",
        session.command_records()
    );
    session.write(b"\x15print -r -- \"in:${PWD:t}\"\r");
    waits_for("the folder the shell was in", || shows(&session, "in:work"));
    waits_for("the new command's mark", || ended(&session, "in:", 0));
    waits_for("the next prompt", || at_prompt(&session));
    drop(session);
    service.stop();

    // Quit and open again: the terminal lives, and nothing is started or typed.
    let (service, session, pid) = open(third, Some("ssh prod"));
    assert_eq!(
        ledger.terminals_of(ACCOUNT),
        std::slice::from_ref(&id),
        "the same number"
    );
    assert_eq!(pid.get(), Some(again), "nothing was started");
    waits_for("what was on it", || shows(&session, "in:work"));
    session.write(b"echo two-$((6*7))\r");
    waits_for("the shell, with nothing typed before", || {
        shows(&session, "two-42")
    });
    waits_for("its prompt", || at_prompt(&session));
    assert_eq!(
        typed(&session),
        "",
        "nothing was typed into the living shell"
    );

    // Kablo dies with bateri open: the same terminal is started again under the pane.
    ground.crash();
    waits_for("a new process", || {
        pid.get().is_some_and(|now| now != again)
    });
    waits_for("its prompt", || at_prompt(&session));
    session.write(b"echo three-$((6*7))\r");
    waits_for("the shell started again", || shows(&session, "three-42"));
    assert!(shows(&session, "in:work"), "with what was on it");
    assert_eq!(ledger.terminals_of(ACCOUNT), [id], "the same number");
    drop(session);
    service.stop();
}

/// A pane born as the pipe to a server's terminal is not kept while it is the pipe: the server
/// keeps what it shows. Once that terminal ends, the shell that follows in the same terminal of
/// this Mac is kept as any shell is, and is started again after a restart of the Mac — as that
/// shell, not as the pipe.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_shell_that_follows_a_pipe_is_kept_from_when_the_pipe_is_over() {
    let (Some(first), Some(second)) = (release(), release()) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("after-pipe");
    let mut far = Ground::new("after-pipe-far");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let installed = |home: &Path| {
        PathBuf::from(
            kablo_proto::install::install_path_in(&home.to_string_lossy(), first.version())
                .expect("a path"),
        )
    };
    ground.kept = Some(installed(&ground.home));
    far.kept = Some(installed(&far.home));
    let pane = bt_core::PaneUuid::parse("11111111-2222-4333-8444-555555555555").expect("a pane");
    let ledger = Arc::new(Ledger::memory());
    let (home, sockets) = (ground.home.clone(), ground.sockets.clone());
    let (far_home, far_sockets) = (far.home.clone(), far.sockets.clone());
    let bateri = |bundle: Bundle| {
        let backend = RealMac {
            bundle,
            home: home.clone(),
            sockets: sockets.clone(),
            streams: Default::default(),
            stand_in: StandIn {
                shell: Some(PathBuf::from("/bin/sh")),
                server: Some(FarMachine {
                    home: far_home.clone(),
                    sockets: far_sockets.clone(),
                    pane: pane.clone(),
                }),
                ..StandIn::default()
            },
        };
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service")
    };
    let options = |script: &str| bt_core::SessionOptions {
        command: Some((
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), script.to_owned()],
        )),
        pane_uuid: Some(pane.clone()),
        ..plain_options("", &home)
    };
    let show = |options: bt_core::SessionOptions, stream: bt_core::Stream| {
        bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream")
    };
    // What stands for the pane's pipe: it runs until it is told to be over, and then the shell
    // takes its place in the same terminal, as `ssh-hold --first` execs it.
    let over = ground.root.join("over");
    let pipe = format!(
        "echo ssh-hold-stands-here; while [ ! -e '{}' ]; do sleep 0.05; done; exec /bin/sh -i",
        over.display()
    );
    let shell = "exec /bin/sh -i";

    let service = bateri(first);
    let (spec, size) = new_session(&options(&pipe).child_launch(), 100);
    let (after, _) = new_session(&options(shell).child_launch(), 100);
    let stream = service
        .open_local_piped_wait(&pane, spec, size, after, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    let session = show(options(&pipe), stream);
    waits_for("the pipe", || shows(&session, "ssh-hold-stands-here"));
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.made.push(id.clone());

    // The server's terminal, shown by the real pipe over the service's socket.
    let mut holder = Holder::first(
        service.socket(),
        "b-1",
        Target::New {
            args: vec![b"rasp".to_vec()],
        },
    );
    holder
        .typed
        .write_all(b"echo far-$((6*7))\r")
        .expect("typed");
    waits_for("the server's shell", || {
        String::from_utf8_lossy(&holder.shown.bytes()).contains("far-42")
    });
    far.made.extend(ledger.terminals_of(&far_host().key));
    let kept = ground
        .home
        .join(".local/share/bateri/kept")
        .join(id.as_str());
    assert!(!kept.exists(), "nothing is kept of a pipe");

    // The server's terminal ends, and the pipe gives its place to the shell.
    holder.typed.write_all(b"exit\r").expect("typed");
    assert!(matches!(holder.outcome(), Outcome::Shell(_)));
    std::fs::write(&over, b"").expect("told");
    waits_for("the record of the shell", || kept.join("request").is_file());
    let request = std::fs::read(kept.join("request")).expect("the record");
    let holds = |needle: &[u8]| request.windows(needle.len()).any(|at| at == needle);
    assert!(holds(b"/bin/sh"), "the shell");
    assert!(!holds(b"ssh-hold"), "not the pipe");
    session.write(b"echo local-$((6*7))\r");
    waits_for("the local shell", || shows(&session, "local-42"));
    // Theirs by the home their kablo is put below, as `crash` tells them.
    let relays = |home: &Path| -> Vec<String> {
        let listing = Command::new("ps")
            .args(["-axo", "pid=,command="])
            .output()
            .expect("the processes");
        let home = home.to_string_lossy().into_owned();
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter(|line| line.contains(&home) && line.contains("kablo relay "))
            .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
            .collect()
    };
    // Its relay dies with bateri open: kept from the end of the pipe, and not from the attach the
    // pane is shown by, it is started again all the same.
    let old = relays(&ground.home);
    ground.crash();
    // Typed only once another relay runs: what is typed into the one that is dying is said to be
    // lost, and ends the pane, as it does for any pane.
    waits_for("another relay", || {
        relays(&ground.home).iter().any(|pid| !old.contains(pid))
    });
    let mut typed = Instant::now() - Duration::from_secs(1);
    waits_for("the shell started again", || {
        if typed.elapsed() >= Duration::from_millis(200) {
            session.write(b"echo again-$((6*7))\r");
            typed = Instant::now();
        }
        shows(&session, "again-42")
    });
    assert_eq!(
        ledger.local_terminal_of(&pane),
        Some(id.clone()),
        "as it was"
    );
    drop(session);
    service.stop();
    ground.switch_off();

    // After the restart the pane is what it was when bateri went: a shell of this Mac.
    let service = bateri(second);
    let (after, size) = new_session(&options(shell).child_launch(), 100);
    let stream = service
        .open_local_kept_wait(&pane, after, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    let session = show(options(shell), stream);
    assert_eq!(ledger.local_terminal_of(&pane), Some(id), "the same number");
    // Not `local-42`: a relay that is killed leaves the screen it wrote last.
    waits_for("what was on it", || shows(&session, "again-42"));
    session.write(b"echo back-$((6*7))\r");
    waits_for("a shell again", || shows(&session, "back-42"));
    drop(session);
    service.stop();
}

/// Of two panes' terminals, the one that cannot be started after the restart says why in its pane,
/// which is given a new terminal; what was kept of the old one stays, and the other comes back.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_that_cannot_be_started_again_says_why_and_what_was_kept_of_it_stays() {
    let (Some(first), Some(second)) = (release(), release()) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("unstartable");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), first.version())
            .expect("a path");
    let ledger = Arc::new(Ledger::memory());
    let home = ground.home.clone();
    let sockets = ground.sockets.clone();
    let bateri = |bundle: Bundle| {
        let backend = RealMac {
            bundle,
            home: home.clone(),
            sockets: sockets.clone(),
            streams: Default::default(),
            stand_in: Default::default(),
        };
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service")
    };
    let show = |service: &Service, pane: &str, program: &str| {
        let options = bt_core::SessionOptions {
            command: Some((
                "/bin/sh".to_owned(),
                vec!["-c".to_owned(), program.to_owned()],
            )),
            pane_uuid: bt_core::PaneUuid::parse(pane),
            ..plain_options("", &home)
        };
        let (spec, size) = new_session(&options.child_launch(), 100);
        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service
            .open_local_kept_wait(&pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream")
    };
    let (lost, found) = (
        "11111111-2222-4333-8444-555555555555",
        "66666666-7777-4888-9999-AAAAAAAAAAAA",
    );
    let program = "echo said-$((6*7)); exec /bin/sh -i";
    let beside = "echo beside-$((6*7)); exec /bin/sh -i";

    let service = bateri(first);
    let one = show(&service, lost, program);
    waits_for("the first program", || shows(&one, "said-42"));
    let two = show(&service, found, beside);
    waits_for("the second", || shows(&two, "beside-42"));
    ground.kept = Some(PathBuf::from(&kablo));
    let ids = ledger.terminals_of(ACCOUNT);
    ground.made.extend(ids.iter().cloned());
    let id_of = |pane: &str| {
        ledger
            .local_terminal_of(&bt_core::PaneUuid::parse(pane).expect("a pane"))
            .expect("its terminal")
    };
    let (old, other) = (id_of(lost), id_of(found));
    let kept = |id: &SessionId| {
        ground
            .home
            .join(".local/share/bateri/kept")
            .join(id.as_str())
    };
    waits_for("both records", || {
        kept(&old).is_dir() && kept(&other).is_dir()
    });
    drop((one, two));
    service.stop();
    ground.switch_off();
    // The first cannot be started: the place its screen would be left for its program's relay is
    // taken by a directory.
    let blocked = ground.sockets.join(format!("{}.screen", old.as_str()));
    std::fs::create_dir(&blocked).expect("blocked");
    let record = std::fs::read(kept(&old).join("request")).expect("what was kept");

    let service = bateri(second);
    let one = show(&service, lost, "echo anew-$((6*7)); exec /bin/sh -i");
    let two = show(&service, found, beside);
    waits_for("why it is not the same", || {
        shows(&one, "the saved terminal could not be started again")
    });
    waits_for("a new terminal", || shows(&one, "anew-42"));
    waits_for("the other one's past", || shows(&two, "beside-42"));
    assert_eq!(id_of(found), other, "the other is the one it was");
    let new = id_of(lost);
    assert_ne!(new, old);
    ground.made.push(new);
    assert!(
        ledger.terminals_of(ACCOUNT).contains(&old),
        "the old one is still meant to live"
    );
    assert!(ledger.ending(ACCOUNT).is_empty());
    // How it is started is what the pane said last; that it is kept is what matters.
    assert!(!record.is_empty() && kept(&old).join("request").is_file());
    assert!(kept(&old).join("screen").is_file());
    drop((one, two));
    service.stop();
}

fn plain_options(script: &str, home: &Path) -> bt_core::SessionOptions {
    bt_core::SessionOptions {
        command: Some((
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), script.to_owned()],
        )),
        working_directory: Some(home.to_owned()),
        home: None,
        env: std::collections::HashMap::new(),
        cols: 80,
        rows: 24,
        cell_px: (9, 18),
        terminal: bt_core::TerminalOptions {
            scrollback: 100,
            osc52: bt_core::Osc52::Off,
            cursor: bt_core::CaretShape::default(),
            blink: bt_core::CursorBlink::default(),
        },
        theme: bt_core::Theme::BATERI,
        dock: false,
        cluster: true,
        initial_input: None,
        shell_marks: false,
        pane_uuid: bt_core::PaneUuid::parse("6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F201"),
        hostname: None,
        replay: None,
        views: None,
    }
}

/// A program that writes without end: numbered lines, so that a byte lost or doubled between the
/// terminal and the pane shows as a gap.
const NUMBERED_LINES: &str = r#"exec awk 'BEGIN { for (i = 0; ; i++) printf "L%09d xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n", i }'"#;

/// A program that says it is alive ten times a second.
const TICKS: &str = r#"i=0; while :; do echo "tick $i"; i=$((i+1)); sleep 0.1; done"#;

/// What a pane's stream has now, without waiting for more: at most `limit` bytes.
fn take_now(master: &mut std::fs::File, into: &mut Vec<u8>, limit: usize) {
    let mut chunk = vec![0u8; 64 * 1024];
    let mut taken = 0;
    while taken < limit {
        match master.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                into.extend_from_slice(&chunk[..n]);
                taken += n;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Checks that the bytes of [`NUMBERED_LINES`] come whole and in order, as they are given.
#[derive(Default)]
struct Numbered {
    /// The number the next line is due to have.
    next: u64,
    /// The start of a line that is not whole yet.
    partial: Vec<u8>,
}

impl Numbered {
    /// `Err` names the first line that is not the one after the one before.
    fn feed(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.partial.extend_from_slice(bytes);
        while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line);
            let number: u64 = text
                .trim_start_matches('\r')
                .strip_prefix('L')
                .and_then(|rest| rest.get(..9))
                .and_then(|digits| digits.parse().ok())
                .ok_or_else(|| format!("not a numbered line: {text:?} after line {}", self.next))?;
            if number != self.next {
                return Err(format!(
                    "line {number} came where line {} was due",
                    self.next
                ));
            }
            self.next += 1;
        }
        Ok(())
    }
}

/// Checks that the ticks of [`TICKS`] come whole, in order and none twice.
#[derive(Default)]
struct Ticked {
    /// The number the next tick is due to have.
    next: u64,
    partial: Vec<u8>,
}

impl Ticked {
    fn feed(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.partial.extend_from_slice(bytes);
        while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line);
            let number: u64 = text
                .trim()
                .strip_prefix("tick ")
                .and_then(|rest| rest.parse().ok())
                .ok_or_else(|| format!("not a tick: {text:?} after tick {}", self.next))?;
            if number != self.next {
                return Err(format!(
                    "tick {number} came where tick {} was due",
                    self.next
                ));
            }
            self.next += 1;
        }
        Ok(())
    }

    /// Takes what `master` has now and checks it.
    fn take(&mut self, master: &mut std::fs::File) {
        let mut taken = Vec::new();
        take_now(master, &mut taken, 1 << 20);
        self.feed(&taken)
            .unwrap_or_else(|why| panic!("a tick was lost or doubled: {why}"));
    }
}

/// The numbers of the lines of [`NUMBERED_LINES`] that `bytes` hold whole, in the order they
/// stand: the ones in the stream and the ones in a picture of the screen the stream was given.
fn numbers_in(bytes: &[u8]) -> Vec<u64> {
    let text = String::from_utf8_lossy(bytes);
    let mut numbers = Vec::new();
    for (at, _) in text.match_indices('L') {
        let Some(rest) = text.get(at + 1..) else {
            continue;
        };
        if let Some(digits) = rest.get(..9)
            && rest.get(9..10) == Some(" ")
            && let Ok(number) = digits.parse::<u64>()
        {
            numbers.push(number);
        }
    }
    numbers
}

/// A program that writes `lines` numbered lines, a thousand at a time, and ends: all of it fits
/// in the ring of the terminal many times over for a pane that does not read for some seconds.
fn paced_lines(lines: u32) -> String {
    format!("exec {}", paced_awk(lines))
}

/// [`paced_lines`] as a command that ends, for a script that goes on.
fn paced_awk(lines: u32) -> String {
    format!(
        r#"awk 'BEGIN {{ for (i = 0; i < {lines}; i++) {{ printf "L%09d xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n", i; if (i % 1000 == 999) system("sleep 0.02") }} }}'"#
    )
}

/// Whether the stream the pane reads has ended (not: has nothing now).
fn at_end(master: &mut std::fs::File) -> bool {
    let mut byte = [0u8; 1];
    matches!(master.read(&mut byte), Ok(0))
}

/// A pane that reads nothing of the terminal it shows, beside panes that do. The bridge's
/// stream, which every terminal of this Mac shares, was held back by it (measured: no tick of the
/// pane beside it in 3 s, no second terminal in 6 s): the program
/// never stops writing, the pane never takes a byte, and the account's queue is watched until it
/// is past [`Service::high_water`] — what stops the reading of the bridge — before anything
/// else is asked for: that it is past it is the premise, and the test fails without it, since a
/// test that did not get there would measure nothing. What is measured is printed (`MEASURE`) and
/// held to: **the pane beside the unread one goes on being fed, every tick in order, and a second
/// terminal is given**, and what the unread one was sent comes to it in order once it reads, then
/// the screen in place of what the ring of its terminal no longer has (its program writes faster
/// than anything could be kept).
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_reads_nothing_of_its_terminal_does_not_hold_back_the_ones_beside_it() {
    let Some(mut mac) = HeldMac::start("unread") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let beside = mac
        .open(
            TICKS,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2B1",
            Duration::from_secs(30),
        )
        .expect("the pane that is read");
    let unread = mac
        .open(
            NUMBERED_LINES,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2B2",
            Duration::from_secs(30),
        )
        .expect("the pane that reads nothing");
    mac.keep_count();
    let mut beside_master = std::fs::File::from(beside.master.try_clone().expect("a clone"));
    let mut unread_master = std::fs::File::from(unread.master.try_clone().expect("a clone"));
    let mut ticks = Ticked::default();

    // The unread pane's stream fills, then the account's queue, until what stops the reading of
    // the bridge. Bounded: a program that cannot fill it in this time is a premise that failed.
    let high = Service::high_water();
    let began = Instant::now();
    let mut peak = 0;
    let reached = loop {
        ticks.take(&mut beside_master);
        let queued = mac.service.queued(ACCOUNT).unwrap_or(0);
        peak = peak.max(queued);
        if queued > high {
            break true;
        }
        if began.elapsed() > Duration::from_secs(40) {
            break false;
        }
        thread::sleep(Duration::from_millis(5));
    };
    eprintln!(
        "MEASURE unread: queue past {high} bytes: {reached} (peak {peak}, after {:?})",
        began.elapsed()
    );
    assert!(
        reached,
        "the queue never went past the high-water mark (peak {peak}): the program did not fill it, and nothing was measured"
    );

    // The pane beside it: it goes on being fed while the unread one holds the queue (the first
    // second is the account held back until the pane that takes nothing is let go of: its ticks
    // come then, all of them).
    let before = ticks.next;
    let window = Instant::now();
    while window.elapsed() < Duration::from_secs(3) {
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(20));
    }
    let fed = ticks.next - before;
    eprintln!("MEASURE unread: ticks of the pane beside it in 3 s: {fed} (it is due about 30)");
    assert!(
        fed >= 20,
        "the pane beside the unread one was fed {fed} ticks in 3 s"
    );

    // A second terminal, asked for with a wait that is short for a machine that is not held up
    // (this Mac makes one in milliseconds): it comes, and is fed.
    let asked = Instant::now();
    let second = mac.open(
        TICKS,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2B3",
        Duration::from_secs(6),
    );
    eprintln!(
        "MEASURE unread: the second terminal came: {} (after {:?})",
        second.is_ok(),
        asked.elapsed()
    );
    let second = second.expect("the second terminal, while the first holds nothing");
    let mut second_master = std::fs::File::from(second.master.try_clone().expect("a clone"));
    let mut second_ticks = Ticked::default();
    let waiting = Instant::now();
    while second_ticks.next < 10 && waiting.elapsed() < Duration::from_secs(10) {
        second_ticks.take(&mut second_master);
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        second_ticks.next >= 10,
        "the second terminal was fed {} ticks",
        second_ticks.next
    );
    let queued_then = mac.service.queued(ACCOUNT).unwrap_or(0);

    // The unread pane reads again: what it was sent comes first, whole and in order and nothing
    // between; its program has written far more than the ring of its terminal holds since, so a
    // picture of the screen follows, and from then on the lines go on forward and never back.
    let mut numbered = Numbered::default();
    let mut after_picture = Vec::new();
    let mut whole = None;
    let reading = Instant::now();
    while reading.elapsed() < Duration::from_secs(60) {
        let mut taken = Vec::new();
        take_now(&mut unread_master, &mut taken, 1 << 20);
        match (whole, taken.iter().position(|byte| *byte == 0x1b)) {
            (None, None) => numbered
                .feed(&taken)
                .unwrap_or_else(|why| panic!("a byte was lost or doubled: {why}")),
            (None, Some(at)) => {
                numbered
                    .feed(&taken[..at])
                    .unwrap_or_else(|why| panic!("a byte was lost or doubled: {why}"));
                whole = Some(numbered.next);
                after_picture.extend_from_slice(&taken[at..]);
            }
            (Some(_), _) => after_picture.extend_from_slice(&taken),
        }
        if numbers_in(&after_picture).len() >= 20_000 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let owed = whole.expect("the program wrote far more than the ring keeps: a picture was due");
    eprintln!(
        "MEASURE unread: {owed} whole lines came in order before the picture; queue {queued_then} then, {} now",
        mac.service.queued(ACCOUNT).unwrap_or(0)
    );
    assert!(
        owed >= 5_000,
        "only {owed} lines came before the picture: what the pane was sent is not all there"
    );
    let numbers = numbers_in(&after_picture);
    assert!(
        numbers.windows(2).all(|pair| pair[0] < pair[1]),
        "the lines after the picture do not go forward"
    );
    assert!(
        numbers.first().is_some_and(|first| *first >= owed),
        "the screen shows lines the pane had already: {:?} after {owed}",
        numbers.first()
    );
    assert!(
        numbers.len() >= 20_000,
        "only {} lines came after",
        numbers.len()
    );

    let before = ticks.next;
    let again = Instant::now();
    while again.elapsed() < Duration::from_secs(2) {
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(20));
    }
    let after = ticks.next - before;
    eprintln!(
        "MEASURE unread: ticks of the pane beside it in 2 s once the unread one reads: {after}"
    );
    assert!(after >= 10, "the pane beside it was not fed again: {after}");
    // The ends of the unread pane's stream are let go of before the service stops: its holder is
    // writing into them, and does not stop while they are open.
    drop((beside_master, unread_master, second_master));
    drop((beside, unread, second));
    mac.service.stop();
}

/// A pane that takes nothing for some seconds, while the program of its terminal writes a good
/// deal and ends, is given all of it, in order and none twice, and no picture of the screen,
/// once it reads: what the ring of its terminal keeps for it is what it was not sent, from the
/// byte after the last it was sent. The pane beside it is fed the while and so is a terminal made
/// then. The end of the program, which came while the pane was let go of, is told it.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_takes_nothing_for_some_seconds_is_given_all_its_program_wrote_and_how_it_ended() {
    // The pane may be let go of again while it is given the rest, once the server has said that the
    // program ended: it comes back for what is left, and the terminal is kept that long.
    let keeping = StandIn {
        end_keep: Some(Duration::from_secs(60)),
        ..StandIn::default()
    };
    let Some(mut mac) = HeldMac::start_as("resumes", keeping) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let beside = mac
        .open(
            TICKS,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2D1",
            Duration::from_secs(30),
        )
        .expect("the pane that is read");
    // 60 000 lines of 65 bytes: 3.9 MB, below half the ring (8 MiB), so that the terminal's relay
    // never waits for the pane that takes nothing and its program is done in a second or two.
    let unread = mac
        .open(
            &paced_lines(60_000),
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2D2",
            Duration::from_secs(30),
        )
        .expect("the pane that takes nothing");
    mac.keep_count();
    let mut beside_master = std::fs::File::from(beside.master.try_clone().expect("a clone"));
    let mut unread_master = std::fs::File::from(unread.master.try_clone().expect("a clone"));
    let mut ticks = Ticked::default();

    // Its program is done, the account's queue stands past the mark and then is let go of.
    let high = Service::high_water();
    let began = Instant::now();
    while mac.service.queued(ACCOUNT).unwrap_or(0) <= high
        && began.elapsed() < Duration::from_secs(20)
    {
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        mac.service.queued(ACCOUNT).unwrap_or(0) > high,
        "the queue never went past the high-water mark"
    );
    let window = Instant::now();
    while window.elapsed() < Duration::from_secs(4) {
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "MEASURE resumes: {} ticks of the pane beside it, queue {} after 4 s",
        ticks.next,
        mac.service.queued(ACCOUNT).unwrap_or(0)
    );
    assert!(ticks.next >= 30, "only {} ticks", ticks.next);
    let second = mac
        .open(
            TICKS,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2D3",
            Duration::from_secs(6),
        )
        .expect("a terminal made while a pane takes nothing");

    // It reads: every line, in order, nothing else, and then the end.
    let mut numbered = Numbered::default();
    let reading = Instant::now();
    let mut stray = false;
    while numbered.next < 60_000 && reading.elapsed() < Duration::from_secs(60) {
        let mut taken = Vec::new();
        take_now(&mut unread_master, &mut taken, 1 << 20);
        stray |= taken.contains(&0x1b);
        numbered
            .feed(&taken)
            .unwrap_or_else(|why| panic!("a byte was lost or doubled: {why}"));
        thread::sleep(Duration::from_millis(1));
    }
    eprintln!(
        "MEASURE resumes: {} lines came in order, in {:?}; a picture came: {stray}",
        numbered.next,
        reading.elapsed()
    );
    assert_eq!(numbered.next, 60_000, "lines are missing");
    assert!(!stray, "a picture of the screen came in place of bytes");
    let ending = Instant::now();
    while !at_end(&mut unread_master) && ending.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        at_end(&mut unread_master),
        "the end of the program was not told the pane"
    );
    assert_eq!(
        unread.status.status().map(|status| status.code()),
        Some(Some(0)),
        "how the program ended"
    );
    drop((beside_master, unread_master));
    drop((beside, unread, second));
    mac.service.stop();
}

/// A pane that takes nothing beside one that takes a little, always: the one that takes a
/// little is slow, not stuck, and is given every byte in order and no picture; the one that takes
/// nothing is let go of (what the slow one takes does not count for it), and the account's
/// terminals beside them go on.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_takes_nothing_is_let_go_of_beside_one_that_reads_slowly_and_loses_nothing() {
    stuck_and_slow("stuck-and-slow", false);
}

/// The same, and a key typed into the pane that takes nothing every 50 ms the whole time: what
/// it says is said behind a stream that is asked for and stopped again, and holds nothing back —
/// the slow pane is given no picture and the one beside it its ticks, as when the stuck pane is
/// not typed into.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_takes_nothing_and_is_typed_into_holds_back_none_of_the_ones_beside_it() {
    stuck_and_slow("stuck-and-typed", true);
}

/// A pane that takes nothing, one that reads slowly and one that is read, for ten seconds, or
/// until the slow one has its six megabytes on a machine that is busy; the one that takes nothing is typed into when `types`.
fn stuck_and_slow(name: &str, types: bool) {
    let Some(mut mac) = HeldMac::start(name) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let slow = mac
        .open(
            NUMBERED_LINES,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2E1",
            Duration::from_secs(30),
        )
        .expect("the pane that reads slowly");
    let stuck = mac
        .open(
            NUMBERED_LINES,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2E2",
            Duration::from_secs(30),
        )
        .expect("the pane that takes nothing");
    let beside = mac
        .open(
            TICKS,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2E3",
            Duration::from_secs(30),
        )
        .expect("the pane that is read");
    mac.keep_count();
    let typing = types.then(|| {
        let mut keys =
            std::os::unix::net::UnixStream::from(stuck.master.try_clone().expect("a clone"));
        keys.set_nonblocking(false).expect("blocking");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut typed = 0u32;
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                if keys.write_all(b"x").is_err() {
                    break;
                }
                typed += 1;
                thread::sleep(Duration::from_millis(50));
            }
            typed
        });
        (stop, thread)
    });
    let mut slow_master = std::fs::File::from(slow.master.try_clone().expect("a clone"));
    let mut beside_master = std::fs::File::from(beside.master.try_clone().expect("a clone"));
    let mut numbered = Numbered::default();
    let mut ticks = Ticked::default();
    let began = Instant::now();
    let mut bytes = 0;
    let least = 6 << 20;
    while began.elapsed() < Duration::from_secs(10)
        || (bytes < least && began.elapsed() < Duration::from_secs(30))
    {
        let mut chunk = Vec::new();
        take_now(&mut slow_master, &mut chunk, 16 * 1024);
        assert!(
            !chunk.contains(&0x1b),
            "a picture came in place of the slow pane's bytes after {bytes} bytes, {:?} in",
            began.elapsed()
        );
        bytes += chunk.len();
        numbered
            .feed(&chunk)
            .unwrap_or_else(|why| panic!("a byte was lost or doubled: {why}"));
        ticks.take(&mut beside_master);
        thread::sleep(Duration::from_millis(50));
    }
    let typed = typing.map(|(stop, thread)| {
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        thread.join().expect("the typist")
    });
    eprintln!(
        "MEASURE {name}: {typed:?} keys typed into the stuck pane; the slow pane took {bytes} bytes, {} whole lines in order; {} ticks beside, queue {}",
        numbered.next,
        ticks.next,
        mac.service.queued(ACCOUNT).unwrap_or(0)
    );
    let took = began.elapsed();
    assert!(bytes >= least, "only {bytes} bytes in {took:?}");
    assert!(ticks.next >= 60, "only {} ticks in {took:?}", ticks.next);
    drop((slow_master, beside_master));
    drop((slow, stuck, beside));
    mac.service.stop();
}

/// A pane of this Mac whose program does `before`, writes 60 000 lines the pane never reads (3.9 MB,
/// below half the ring so that the terminal's relay never waits for it), says that it has
/// (`ready` is made) and then does `after`. Returns the pane's stream once it has been let go of
/// for taking nothing: the account's queue went past the mark and came down below it, and the
/// program is done with its lines. What the program does with what the pane says to it is
/// told by files below the ground's directory.
fn a_pane_let_go_of(
    mac: &mut HeldMac,
    uuid: &str,
    before: &str,
    after: &str,
    ready: &std::path::Path,
) -> bt_core::Stream {
    let script = format!(
        "{before}; {}; : > '{}'; {after}",
        paced_awk(60_000),
        ready.display()
    );
    let stream = mac
        .open(&script, uuid, Duration::from_secs(30))
        .expect("the pane that takes nothing");
    mac.keep_count();
    let high = Service::high_water();
    let began = Instant::now();
    while mac.service.queued(ACCOUNT).unwrap_or(0) <= high {
        assert!(
            began.elapsed() < Duration::from_secs(30),
            "the queue never went past the high-water mark"
        );
        thread::sleep(Duration::from_millis(5));
    }
    while mac.service.queued(ACCOUNT).unwrap_or(0) > high || !ready.exists() {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "the pane was not let go of: queue {:?}",
            mac.service.queued(ACCOUNT)
        );
        thread::sleep(Duration::from_millis(5));
    }
    // Past one more look of the service's, so that what was owed no longer counts.
    thread::sleep(Duration::from_millis(500));
    assert!(mac.service.queued(ACCOUNT).unwrap_or(0) <= high);
    stream
}

/// Waits for a file the program writes, up to `seconds`.
fn file_within(path: &std::path::Path, seconds: u64) -> Option<Vec<u8>> {
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(seconds) {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(bytes);
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

/// A pane that was let go of, that never reads again, types ⌃C: it reaches the program, which
/// ends. (A pane that is let go of is not one with nothing to say: what it types, said to a
/// stream that is stopped, is kept until it reads and then sent, does not end the program of a
/// pane that never does.)
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_is_let_go_of_and_never_reads_again_ends_its_program_with_control_c() {
    let Some(mut mac) = HeldMac::start("let-go-int") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let (marker, ready) = (mac.ground.root.join("int"), mac.ground.root.join("ready"));
    let stream = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F1",
        &format!(
            "trap 'echo INT > {0}.tmp; mv {0}.tmp {0}; exit 130' INT",
            marker.display()
        ),
        "while :; do sleep 0.1; done",
        &ready,
    );
    assert!(!marker.exists());
    let mut master = std::fs::File::from(stream.master.try_clone().expect("a clone"));
    master.write_all(&[0x03]).expect("typed");
    // The pane reads nothing from here on: the program has the key all the same.
    assert_eq!(
        file_within(&marker, 20),
        Some(b"INT\n".to_vec()),
        "⌃C did not reach the program of a pane that takes nothing"
    );
    drop((master, stream));
    mac.service.stop();
}

/// A paste of two megabytes — four windows of what the server holds for a terminal — into a pane
/// that is let go of and never reads: the program has every byte of it, in order.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_paste_into_a_pane_that_is_let_go_of_and_never_reads_again_is_whole_and_in_order() {
    let Some(mut mac) = HeldMac::start("let-go-paste") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let (kept, ready) = (
        mac.ground.root.join("pasted"),
        mac.ground.root.join("ready"),
    );
    let stream = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F2",
        "stty raw -echo",
        &format!(
            "head -c 2097152 > {0}.tmp; mv {0}.tmp {0}; sleep 30",
            kept.display()
        ),
        &ready,
    );
    let paste: Vec<u8> = (0..2 * 1024 * 1024usize)
        .map(|at| u8::try_from(at % 251 + 1).expect("a byte"))
        .collect();
    let began = Instant::now();
    // The pane's end waits when the service does not take what it writes: it is the pane's own
    // writer that is held, and it is held for as long as the paste takes to go.
    let mut master =
        std::os::unix::net::UnixStream::from(stream.master.try_clone().expect("a clone"));
    master.set_nonblocking(false).expect("blocking");
    let writer = {
        let paste = paste.clone();
        thread::spawn(move || master.write_all(&paste).expect("pasted"))
    };
    let got = file_within(&kept, 60).expect("the program never had all of the paste");
    writer.join().expect("the writer");
    eprintln!("MEASURE paste: 2 MiB in {:?}", began.elapsed());
    assert!(
        got == paste,
        "the program has {} bytes, not what was pasted",
        got.len()
    );
    drop(stream);
    mac.service.stop();
}

/// The pane's size changes while it is let go of: its program is told, and `stty size` in it says
/// the new one.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_is_let_go_of_and_never_reads_again_has_its_program_told_its_size() {
    let Some(mut mac) = HeldMac::start("let-go-size") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let (marker, ready) = (mac.ground.root.join("size"), mac.ground.root.join("ready"));
    let stream = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F3",
        &format!(
            "trap 'stty size > {0}.tmp; mv {0}.tmp {0}' WINCH",
            marker.display()
        ),
        "while :; do sleep 0.1; done",
        &ready,
    );
    stream.ops.resize(
        std::os::fd::AsFd::as_fd(&stream.master),
        bt_core::PtySize {
            cols: 91,
            rows: 33,
            cell_width: 8,
            cell_height: 16,
        },
    );
    assert_eq!(
        file_within(&marker, 20),
        Some(b"33 91\n".to_vec()),
        "the program was not told the pane's size"
    );
    drop(stream);
    mac.service.stop();
}

/// Closing a pane that is let go of ends its terminal, and so does the quit that ends the programs;
/// each is told that the terminal has ended and neither waits out its time for it.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn closing_a_pane_that_is_let_go_of_ends_its_terminal_and_so_does_the_quit_that_ends_programs() {
    let Some(mut mac) = HeldMac::start("let-go-end") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let hangs = |name: &str| {
        let marker = mac.ground.root.join(name);
        let before = format!(
            "trap 'echo HUP > {0}.tmp; mv {0}.tmp {0}; exit 129' HUP",
            marker.display()
        );
        (marker, before)
    };
    let (closed, before_closed) = hangs("closed");
    let (quit, before_quit) = hangs("quit");
    let ready = mac.ground.root.join("ready-1");
    let first = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F4",
        &before_closed,
        "while :; do sleep 0.1; done",
        &ready,
    );
    let ready = mac.ground.root.join("ready-2");
    let second = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F5",
        &before_quit,
        "while :; do sleep 0.1; done",
        &ready,
    );
    assert_eq!(mac.ledger.terminals_of(ACCOUNT).len(), 2);

    // The pane is closed.
    let pane = bt_core::PaneUuid::parse("6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F4").expect("a pane");
    mac.service.end(&pane);
    assert_eq!(
        file_within(&closed, 20),
        Some(b"HUP\n".to_vec()),
        "the program of the closed pane was not hung up"
    );
    let began = Instant::now();
    while mac.ledger.terminals_of(ACCOUNT).len() != 1 {
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "the terminal was not told to have ended: {:?}",
            mac.ledger.terminals_of(ACCOUNT)
        );
        thread::sleep(Duration::from_millis(20));
    }

    // The quit that ends the programs.
    let pane = bt_core::PaneUuid::parse("6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F5").expect("a pane");
    let asked = Instant::now();
    mac.service
        .end_all(std::slice::from_ref(&pane), Duration::from_secs(30));
    assert!(
        asked.elapsed() < Duration::from_secs(20),
        "the quit waited out its time: {:?}",
        asked.elapsed()
    );
    assert_eq!(file_within(&quit, 5), Some(b"HUP\n".to_vec()));
    assert!(mac.ledger.terminals_of(ACCOUNT).is_empty());
    drop((first, second));
    mac.service.stop();
}

/// The quit that keeps the programs asks nothing of the terminal of a pane that is let go of: its
/// program runs on, and the ledger keeps the terminal for the next launch.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_quit_that_keeps_programs_leaves_the_terminal_of_a_pane_that_is_let_go_of_running() {
    let Some(mut mac) = HeldMac::start("let-go-keep") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let (beat, ready) = (mac.ground.root.join("beat"), mac.ground.root.join("ready"));
    let stream = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F6",
        ":",
        &format!(
            "i=0; while :; do i=$((i+1)); echo $i > {0}.tmp; mv {0}.tmp {0}; sleep 0.1; done",
            beat.display()
        ),
        &ready,
    );
    let count = |path: &std::path::Path| -> u64 {
        String::from_utf8_lossy(&file_within(path, 10).expect("the program's beat"))
            .trim()
            .parse()
            .expect("a count")
    };
    drop(stream);
    mac.service.stop();
    let before = count(&beat);
    thread::sleep(Duration::from_millis(1500));
    assert!(
        count(&beat) > before + 5,
        "the program stopped with the service: {before} then {}",
        count(&beat)
    );
    assert_eq!(mac.ledger.terminals_of(ACCOUNT).len(), 1);
}

/// A question the terminal asks while the pane is let go of is answered once, by the server's
/// screen (nobody attached to answer it), and the pane that comes back to read is not shown the
/// question to answer it again: the program is answered once, not twice and not never.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_question_the_terminal_asks_while_its_pane_is_let_go_of_is_answered_once() {
    let Some(mut mac) = HeldMac::start("let-go-asked") else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let (answers, ready) = (
        mac.ground.root.join("answers"),
        mac.ground.root.join("ready"),
    );
    // The program asks "is the terminal all right?" once its lines are written and the pane has
    // been let go of, waits for what comes back, and says what it found.
    let stream = a_pane_let_go_of(
        &mut mac,
        "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2F7",
        "stty raw -echo min 0 time 1",
        &format!(
            "sleep 2; printf '\\033[5n'; sleep 3; dd bs=4096 count=1 2>/dev/null > {0}.tmp; mv {0}.tmp {0}; sleep 30",
            answers.display()
        ),
        &ready,
    );
    let mut master = std::fs::File::from(stream.master.try_clone().expect("a clone"));
    // The terminal's own: wait out the question and the answer, with the pane taking nothing.
    assert!(
        file_within(&answers, 30).is_some(),
        "the program found no answer at all"
    );
    // The pane reads on, as the emulator of a pane does: every question it is shown it answers.
    // What it is given after the lines it was owed is a picture of the screen (it has an escape
    // in it, where the program's lines have none) in place of the stretch of the stream that
    // held the question.
    let (mut seen, mut asked) = (0usize, 0usize);
    let mut tail = Vec::new();
    let mut picture_at = None;
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(90)
        && picture_at.is_none_or(|at: Instant| at.elapsed() < Duration::from_secs(3))
    {
        let mut chunk = Vec::new();
        take_now(&mut master, &mut chunk, 1 << 20);
        seen += chunk.len();
        if picture_at.is_none() && chunk.contains(&0x1b) {
            picture_at = Some(Instant::now());
        }
        tail.extend_from_slice(&chunk);
        while let Some(at) = tail.windows(4).position(|w| w == b"\x1b[5n") {
            asked += 1;
            tail.drain(..at + 4);
            master.write_all(b"\x1b[0n").expect("answered");
        }
        let keep = tail.len().saturating_sub(3);
        tail.drain(..keep);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        picture_at.is_some(),
        "the pane read {seen} bytes and was given no picture in place of the stretch with the question"
    );
    eprintln!("MEASURE asked: the pane read {seen} bytes and was shown the question {asked} times");
    let found = file_within(&answers, 5).expect("the program's answers");
    assert_eq!(
        found, b"\x1b[0n",
        "the program was not answered exactly once"
    );
    assert_eq!(
        asked, 0,
        "the pane was shown a question that was answered already"
    );
    drop((master, stream));
    mac.service.stop();
}

/// This Mac's account over a real kablo in a ground of its own, for the tests that open several
/// panes on it.
struct HeldMac {
    service: Service,
    ledger: Arc<Ledger>,
    ground: Ground,
}

impl HeldMac {
    /// `None` without a kablo release (the caller says `SKIPPED`).
    fn start(name: &str) -> Option<HeldMac> {
        HeldMac::start_as(name, StandIn::default())
    }

    fn start_as(name: &str, stand_in: StandIn) -> Option<HeldMac> {
        let bundle = release()?;
        let mut ground = Ground::new(name);
        let service_dir = ground.root.join("svc");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&service_dir)
            .expect("the service's directory");
        let kablo =
            kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
                .expect("a path");
        let backend = RealMac {
            bundle,
            home: ground.home.clone(),
            sockets: ground.sockets.clone(),
            streams: Default::default(),
            stand_in,
        };
        let ledger = Arc::new(Ledger::memory());
        let service = Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger))
            .expect("a service");
        ground.kept = Some(PathBuf::from(kablo));
        Some(HeldMac {
            service,
            ledger,
            ground,
        })
    }

    /// A pane `uuid` over `/bin/sh -c script`, waiting at most `wait` for its terminal.
    fn open(&self, script: &str, uuid: &str, wait: Duration) -> Result<bt_core::Stream, Refusal> {
        let mut options = plain_options(script, &self.ground.home);
        options.pane_uuid = bt_core::PaneUuid::parse(uuid);
        let pane = options.pane_uuid.clone().expect("a pane");
        let (spec, size) = new_session(&options.child_launch(), 100);
        self.service.open_local_wait(&pane, spec, size, wait)
    }

    /// The terminals that exist now are the ones the ground ends when it goes.
    fn keep_count(&mut self) {
        self.ground.made = self.ledger.terminals_of(ACCOUNT);
    }
}

/// A pane that takes the bytes of a program that never stops writing, `every` of its reading apart,
/// for `seconds` and until it has `least` bytes: every byte of the program must come, in order and
/// as the program wrote it, and no picture of the screen in place of any. Slow is not stuck: what
/// holds the program back is the pane's reading, byte by byte, and the ring of the terminal never
/// gets past the pane. The pane is always behind its program, which is the premise: it reads once
/// the account holds back more than a chunk for it, however slow a busy machine makes the program,
/// and that it was behind at nearly every reading is checked.
fn read_slowly(name: &str, every: Duration, seconds: u64, least: usize) {
    let Some(mut mac) = HeldMac::start(name) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let slow = mac
        .open(
            NUMBERED_LINES,
            "6B2F3E4D-5C6B-4A89-9EA0-B6C5D4E3F2C1",
            Duration::from_secs(30),
        )
        .expect("the pane that reads slowly");
    mac.keep_count();
    let mut master = std::fs::File::from(slow.master.try_clone().expect("a clone"));
    let mut numbered = Numbered::default();
    let (mut reads, mut full, mut behind, mut bytes) = (0u32, 0u32, 0u32, 0usize);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(seconds)
        || (bytes < least && began.elapsed() < Duration::from_secs(60))
    {
        // The wait is no stall: the pane is let go of only when a megabyte is held back.
        let waited = Instant::now();
        let held = loop {
            let held = mac.service.queued(ACCOUNT).unwrap_or(0);
            if held >= 64 * 1024 || waited.elapsed() >= Duration::from_secs(1) {
                break held;
            }
            thread::sleep(Duration::from_millis(1));
        };
        let mut chunk = Vec::new();
        take_now(&mut master, &mut chunk, 16 * 1024);
        if let Some(at) = chunk.iter().position(|byte| *byte == 0x1b) {
            let around = &chunk[at.saturating_sub(60)..(at + 80).min(chunk.len())];
            panic!(
                "a picture of the screen came in place of the program's bytes after {} bytes, {:?} in: {:?}",
                bytes + at,
                began.elapsed(),
                String::from_utf8_lossy(around)
            );
        }
        reads += 1;
        full += u32::from(chunk.len() >= 16 * 1024);
        behind += u32::from(chunk.len() >= 16 * 1024 || held >= 64 * 1024);
        bytes += chunk.len();
        numbered
            .feed(&chunk)
            .unwrap_or_else(|why| panic!("a byte was lost or doubled: {why}"));
        thread::sleep(every);
    }
    eprintln!(
        "MEASURE slow: {bytes} bytes in {reads} readings {every:?} apart, {full} of them full, behind at {behind}, {} whole lines, all in order",
        numbered.next
    );
    assert!(
        behind * 10 >= reads * 9,
        "the pane kept up with its program: behind at {behind} of {reads} readings ({full} full)"
    );
    assert!(
        bytes >= least,
        "only {bytes} bytes in {:?}",
        began.elapsed()
    );
    drop(master);
    drop(slow);
    mac.service.stop();
}

/// A pane that reads a few megabytes a second of a program that writes without end gets every
/// byte of it, in order, and no picture: the ring of the terminal waits for it. Any way of letting
/// the panes beside a pane that reads nothing go on must leave this as it is.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_reads_slowly_is_given_every_byte_of_its_program_in_order_and_no_picture() {
    read_slowly("slow", Duration::from_millis(3), 8, 16 << 20);
}

/// The same for a pane that reads about a megabyte a second (a pane that is busy drawing). The
/// bridge's reading used to be held back by a count that fell only when a whole backlog was
/// written and did not include what the bridge's reader had sent the loop and the loop had not
/// counted yet, so the account stood still for longer than the relay waits for the pane, and the
/// relay's ring got past it: a picture and some tens of megabytes missing.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_reads_a_megabyte_a_second_is_given_every_byte_of_its_program_in_order_and_no_picture()
 {
    read_slowly("slower", Duration::from_millis(50), 10, 6 << 20);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_over_a_real_kablo_comes_back_to_its_terminal_with_its_screen_and_the_program_is_told_nothing()
 {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("back");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = Arc::new(RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    });
    let ledger = Arc::new(Ledger::memory());

    // The program asks the terminal a question and turns on the pixel mouse, then writes down,
    // byte by byte, every line it is typed — the questions' answers included, which come as
    // input.
    let log = ground.root.join("received");
    let script = format!(
        "printf 'FIRST\\n'; printf '\\033[?1016h'; printf '\\033[c'; \
         while IFS= read -r line; do \
         printf '%s' \"$line\" | od -An -c -v | tr -d ' \\n' >> '{}'; echo >> '{}'; \
         printf 'LINE\\n'; done",
        log.display(),
        log.display()
    );

    // The first bateri: the pane's terminal is made, its question is answered once, the pane
    // types a line.
    let service = Service::start(&service_dir, backend.clone(), ledger.clone()).expect("a service");
    let options = plain_options(&script, &ground.home);
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    assert!(stream.silence.is_none(), "a terminal just made has no past");
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.push(id.clone());
    let session = bt_core::Session::streamed(
        options,
        Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
        stream,
    )
    .expect("a session over the stream");
    waits_for("the program's first words", || shows(&session, "FIRST"));
    waits_for("the pixel mouse", || session.pixel_mouse());
    session.write(b"a\r");
    waits_for("the first line", || shows(&session, "LINE"));
    waits_for("the program's log", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.lines().count() == 1)
    });
    // The bateri goes; the terminal does not.
    drop(session);
    service.stop();

    // The next bateri: the pane finds its terminal, not a new one, and is given the whole of
    // what it wrote. The pane was restored with a line ready for its first prompt (a remote
    // pane's `ssh host`): the program is running already, and the line is not typed into it.
    let service = Service::start(&service_dir, backend, ledger.clone()).expect("a second service");
    let mut options = plain_options(&script, &ground.home);
    options.initial_input = Some(bt_core::InitialInput::run("injected"));
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("its terminal");
    assert!(stream.pid.get().is_some_and(|pid| pid > 1));
    assert!(stream.silence.is_some(), "a terminal that has a past");
    assert_eq!(ledger.terminals_of(ACCOUNT), std::slice::from_ref(&id));
    let ends = Arc::new(Ends::default());
    let session =
        bt_core::Session::streamed(options, Arc::clone(&ends) as Arc<dyn bt_core::Wake>, stream)
            .expect("a session over the stream");
    assert!(session.is_shown_again());
    waits_for("the screen of the past", || {
        shows(&session, "FIRST") && shows(&session, "LINE")
    });
    waits_for("the pixel mouse across the restart", || {
        session.pixel_mouse()
    });
    waits_for("the past read", || !session.replaying());

    // What the pane types reaches the program, and what the program has been told is the one
    // answer to its question and the two lines: the past was read without answering again.
    session.write(b"x\r");
    waits_for("the second line", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.lines().count() == 2)
    });
    let received = std::fs::read_to_string(&log).expect("the log");
    let answers = received.matches("033[?62;22c").count();
    assert_eq!(answers, 1, "one answer to the one question: {received:?}");
    let lines: Vec<&str> = received.lines().collect();
    assert!(lines[0].ends_with('a'), "{received:?}");
    assert_eq!(lines[1], "x", "nothing but the typed line: {received:?}");
    assert_eq!(lines.len(), 2, "{received:?}");

    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    waits_for("the session to see the end", || !session.reader_alive());
    drop(session);
    service.stop();
}

/// A process that was stopped, let go on when this goes: a relay left stopped would keep its
/// terminal from ending with the test.
struct Stopped(libc::pid_t);

impl Drop for Stopped {
    fn drop(&mut self) {
        // SAFETY: a process this test stopped, by the pid it stopped it with.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

/// Two terminals found again, the relay of one stopped (busy, or stuck). kablo's list of the
/// machine's terminals waits for every relay to answer, and lists one that did not in time as
/// broken, with no process id. The pane of the other is told its pid by its own relay, not after
/// the list; the pane of the stopped one is told when its relay goes on. It was settled with no
/// pid, and never knew what ran in it (a shell's icon, the prompt bar under a program).
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_found_again_is_told_its_pid_by_its_relay_and_one_that_was_stopped_when_it_goes_on() {
    use crate::kablo::service::LocalAsk;
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("unanswered");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = Arc::new(RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    });
    let ledger = Arc::new(Ledger::memory());
    let script = "printf 'READY\\n'; exec cat";

    // Two terminals, shown by two panes of the first bateri.
    let service = Service::start(&service_dir, backend.clone(), ledger.clone()).expect("a service");
    let mut panes = Vec::new();
    let mut sessions = Vec::new();
    for uuid in [
        "00000000-0000-4000-8000-00000000000A",
        "00000000-0000-4000-8000-00000000000B",
    ] {
        let mut options = plain_options(script, &ground.home);
        options.pane_uuid = Some(bt_core::PaneUuid::parse(uuid).expect("a pane"));
        let (spec, size) = new_session(&options.child_launch(), 1000);
        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service
            .open_local_wait(&pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        let session = bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream");
        panes.push(pane);
        sessions.push(session);
    }
    for session in &sessions {
        waits_for("the program to be ready", || shows(session, "READY"));
    }
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.extend(ledger.terminals_of(ACCOUNT));
    let other = ledger
        .local_terminal_of(&panes[1])
        .expect("the other pane's terminal");
    drop(sessions);
    service.stop();

    // The other terminal's relay stops answering. It is found by its warden, whose command line
    // names this ground's directory of sockets: no terminal of the person's has that.
    let one_pid = |args: &[&str]| {
        let found = Command::new("pgrep").args(args).output().expect("pgrep");
        let found = String::from_utf8_lossy(&found.stdout);
        let pids: Vec<libc::pid_t> = found
            .lines()
            .filter_map(|pid| pid.trim().parse().ok())
            .collect();
        assert_eq!(pids.len(), 1, "one process for {args:?}: {pids:?}");
        pids[0]
    };
    let warden = one_pid(&[
        "-f",
        &format!(
            "kablo warden --id {} --dir {}",
            other.as_str(),
            ground.sockets.display()
        ),
    ]);
    let relay = one_pid(&["-P", &warden.to_string(), "-f", "kablo relay"]);
    // SAFETY: the relay of a terminal this test made, found under that terminal's warden.
    assert_eq!(unsafe { libc::kill(relay, libc::SIGSTOP) }, 0);
    let stopped = Stopped(relay);

    // The next bateri finds both terminals.
    let service = Service::start(&service_dir, backend, ledger.clone()).expect("a second service");
    let shown_again = |pane: &bt_core::PaneUuid| {
        let mut options = plain_options(script, &ground.home);
        options.pane_uuid = Some(pane.clone());
        let launch = options.child_launch();
        let (spec, size) = new_session(&launch, 1000);
        let (stream, ask) = LocalAsk::new(pane, spec, size, launch, service.found_again(pane))
            .unwrap_or_else(|_| panic!("a stream for the pane"));
        service.submit_local(ask);
        bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream")
    };
    let session = shown_again(&panes[0]);
    let unanswered = shown_again(&panes[1]);
    assert!(session.is_shown_again() && unanswered.is_shown_again());
    // The first pane: its past, and its pid from its own relay.
    waits_for("the past read", || !session.replaying());
    assert!(shows(&session, "READY"));
    waits_for("its pid", || session.front_known());
    assert!(session.child_pid().is_some_and(|pid| pid > 1));
    // The second waits for its relay, whatever the list said of it meanwhile.
    assert!(!unanswered.child_settled(), "its relay has not answered");

    // Its relay goes on: its past, and its pid.
    drop(stopped);
    waits_for("the other's past read", || !unanswered.replaying());
    assert!(shows(&unanswered, "READY"));
    waits_for("the other's pid", || unanswered.child_pid().is_some());
    assert!(unanswered.front_known());

    service.end_all(&panes, Duration::from_secs(10));
    waits_for("the sessions to see the end", || {
        !session.reader_alive() && !unanswered.reader_alive()
    });
    drop((session, unanswered));
    service.stop();
}

/// A program that asks its terminal the moment it starts — the size of a cell in pixels, which
/// only bateri answers, and who the terminal is — in a pane that attaches half a second after
/// kablo made the terminal (a launch that brings back many tabs, a Mac under load): both are
/// answered, once, by bateri. kablo answers a terminal nobody is attached to by itself, who it is
/// and nothing that needs bateri, and a program that took those answers would do without what
/// bateri has for the whole of its run.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_that_asks_before_its_pane_attached_is_answered_by_the_pane() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("asks");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = Arc::new(RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: StandIn {
            gap: Some((b"ASKS".to_vec(), Duration::from_millis(500))),
            ..StandIn::default()
        },
    });
    let ledger = Arc::new(Ledger::memory());

    // The program asks before anything else, then writes down, byte by byte, the line it is
    // typed: the answers come as input, ahead of it.
    let log = ground.root.join("received");
    let script = format!(
        "printf '\\033[16t\\033[c'; printf 'ASKS\\n'; IFS= read -r line; \
         printf '%s' \"$line\" | od -An -c -v | tr -d ' \\n' >> '{}'; echo >> '{}'; \
         printf 'DONE\\n'; sleep 30",
        log.display(),
        log.display()
    );
    let service = Service::start(&service_dir, backend, ledger.clone()).expect("a service");
    let options = plain_options(&script, &ground.home);
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.push(id.clone());
    let session = bt_core::Session::streamed(
        options,
        Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
        stream,
    )
    .expect("a session over the stream");
    waits_for("the program's words", || shows(&session, "ASKS"));
    session.write(b"a\r");
    waits_for("the program's log", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.lines().count() == 1)
    });
    let received = std::fs::read_to_string(&log).expect("the log");
    assert!(
        !received.contains("033[?6c"),
        "kablo answered for the pane: {received:?}"
    );
    // The cell, 9 by 18 pixels (`plain_options`): bateri's answer, and only bateri's.
    assert_eq!(
        received.matches("033[6;18;9t").count(),
        1,
        "the question only bateri answers was answered once: {received:?}"
    );
    assert_eq!(
        received.matches("033[?62;22c").count(),
        1,
        "who the terminal is, once: {received:?}"
    );
    assert_eq!(
        received.trim_end().len(),
        "033[6;18;9t033[?62;22ca".len(),
        "the two answers and the typed line, nothing else: {received:?}"
    );
    assert!(received.trim_end().ends_with('a'), "{received:?}");

    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    waits_for("the session to see the end", || !session.reader_alive());
    drop(session);
    service.stop();
}

// ─── a measurement ───────────────────────────────────────────────────────

/// What a pane does with `view_changed`: a flag, taken on the pane's own turn.
#[derive(Default)]
struct PaneFlag {
    pending: Arc<std::sync::atomic::AtomicBool>,
    /// The program's end was told to the pane ([`bt_core::Wake::child_exit`]).
    exited: Arc<std::sync::atomic::AtomicBool>,
}

impl bt_core::Wake for PaneFlag {
    fn wake(&self) {}
    fn child_exit(&self, _: Option<i32>) {
        self.exited
            .store(true, std::sync::atomic::Ordering::Release);
    }
    fn copy_to_clipboard(&self, _: String) {}
    fn title_changed(&self) {}
    fn search_changed(&self) {}
    fn command_started(&self) {}
    fn phase_edge(&self) {}
    fn remote_command_edge(&self) {}
    fn mirror_changed(&self) {}
    fn environment_changed(&self) {}
    fn remote_up(&self) {}
    fn remote_typed(&self) {}
    fn link_hover_lost(&self) {}
    fn pointer_changed(&self) {}
    fn blocks_changed(&self) {}
    fn unseen_changed(&self) {}
    fn program_status_changed(&self) {}
    fn screen_changed(&self) {}
    fn notification(&self) {}
    fn view_changed(&self) {
        self.pending
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// The options of a pane whose program is `demopen --files` (the example, built next to the test
/// binary), run by `/bin/sh` with job control as the view tests do.
fn demopen_options(home: &Path) -> bt_core::SessionOptions {
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(Path::to_path_buf))
        .map(|profile| profile.join("examples").join("demopen"))
        .expect("the path of the test binary");
    assert!(program.is_file(), "build it: {}", program.display());
    let mut views = bt_core::pencere::ViewOptions::new("bateri-test", "0.0.0");
    views.native_entry_limit = Some(pencere_sandbox::ModuleLimits::default().component as u64);
    let mut options = plain_options("", home);
    options.command = Some((
        "/bin/sh".to_owned(),
        vec![
            "-c".to_owned(),
            "set -m; \"$1\" --files".to_owned(),
            "sh".to_owned(),
            program.display().to_string(),
        ],
    ));
    options.rows = 10;
    options.views = Some(views);
    options
}

/// A pane that is opened for a program has a terminal that is started with that program, and a
/// program that shows a view asks its terminal whether it shows views the moment it starts. On a
/// server the pane attaches a round trip later (here the line to kablo is that long): the
/// terminal keeps the question for the pane ([`crate::open_with::CLIENT_WAIT_MS`]), the pane
/// answers, and the view opens. Answered by the terminal itself, which shows no views, the
/// program takes the pane for a plain terminal.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_started_with_its_terminal_is_answered_by_the_pane_that_attaches_late() {
    use bt_core::pencere::Action;
    use std::sync::atomic::Ordering;

    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("late");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: StandIn {
            late: Some(Duration::from_millis(300)),
            ..Default::default()
        },
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // The program is the terminal's own, with no shell before it: what a pane opened for a
    // program asks of kablo.
    let mut options = demopen_options(&ground.home);
    let program = options
        .command
        .as_ref()
        .and_then(|(_, words)| words.last().cloned())
        .expect("the program");
    let words = vec![program, "--files".to_owned()];
    options.command = Some((words[0].clone(), words[1..].to_vec()));
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let home = ground.home.to_string_lossy().into_owned();
    let mut asked = crate::kablo::service::program_session(&words, Some(&home));
    asked.history = spec.history;
    asked.env = spec.env;
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, asked, size, Duration::from_secs(30))
        .expect("a terminal of this Mac");
    ground.made.push(ledger.terminals_of(ACCOUNT).remove(0));
    ground.kept = Some(PathBuf::from(kablo));
    let wake = PaneFlag::default();
    let pending = Arc::clone(&wake.pending);
    let session = Arc::new(
        bt_core::Session::streamed(options, Arc::new(wake), stream)
            .expect("a session over the stream"),
    );

    let begun = Instant::now();
    let mut started = false;
    while !started {
        if pending.swap(false, Ordering::AcqRel) {
            started = session
                .take_view_actions()
                .iter()
                .any(|action| matches!(action, Action::StartView(_)));
        }
        // A program that was told of a terminal that shows no views writes its list as text
        // and ends.
        assert!(
            started || (session.reader_alive() && begun.elapsed() < Duration::from_secs(20)),
            "the program was not answered by its pane and shows no view: {:?}",
            screen(&session)
        );
        thread::sleep(Duration::from_millis(2));
    }
    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    drop(session);
    service.stop();
}

/// A program that asks where the cursor is the moment it starts and says what it was told, as
/// hex. It waits long for the answer, so that a busy machine cannot make it give up.
const ASK_FOR_THE_CURSOR: &str = "stty raw -echo min 0 time 100; printf '\\033[6n'; \
     got=$(dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \\n'); \
     stty sane; echo \"got:$got\"";

/// A program that a command starts for a pane (`bateri split -- PROGRAM`) runs before the app has
/// made the pane, and asks its terminal the moment it starts. kablo's command has the terminal
/// keep the questions for that pane, and the pane the app makes for a terminal that runs already
/// (from now on, with a picture of the screen: [`crate::kablo::hub::Hub::resume`]) is shown the
/// question after the picture: its answer is the one the program hears. Answered by the terminal
/// itself, which shows no views, a program that shows one takes its pane for a plain terminal (an
/// editor opened with `bateri split -- textpen FILE` on a server came up as `vi`).
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_a_command_started_for_a_pane_is_answered_by_the_pane_that_is_placed() {
    use crate::hold::wire::Target;
    use crate::kablo::service::tests::Holder;
    use kablo_bateri::message::hex_word;

    let Some(mut here) = Here::with_panes("placed") else {
        return;
    };
    let kablo = here
        .ground
        .kept
        .clone()
        .expect("the kablo that was installed");
    // The command as the app of another machine carries it here (`-S`): it starts the terminal
    // and says its number, and the pane is asked for by the one that is told the number.
    let words = ["split", "--", "/bin/sh", "-c", ASK_FOR_THE_CURSOR].map(hex_word);
    let ran = Command::new(&kablo)
        .args(["bateri", "--hex"])
        .args(&words)
        .env(sockdir_variable(), &here.ground.sockets)
        .env("HOME", &here.ground.home)
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::null())
        .output()
        .expect("kablo");
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(
        ran.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let id = said.trim().rsplit('\n').next().unwrap_or_default();
    here.ground
        .made
        .push(SessionId::new(id).expect("the number of the terminal"));
    // The program has asked by now, and its terminal has had the time to answer, had it meant to.
    thread::sleep(Duration::from_millis(400));

    let mut pane = Holder::start(
        here.service.socket(),
        id,
        Target::Resume {
            account: ACCOUNT.into(),
            offset: None,
        },
    );
    let shown = |pane: &Holder| String::from_utf8_lossy(&pane.shown.bytes()).into_owned();
    waits_for("the question is shown to the pane", || {
        let shown = shown(&pane);
        // Answered already, the pane is shown what the program said of it, in a picture.
        assert!(
            !shown.contains("got:"),
            "the terminal answered for itself before its pane came: {shown:?}"
        );
        shown.contains("\x1b[6n")
    });
    pane.typed.write_all(b"\x1b[9;9R").expect("typed");
    waits_for("the program hears the pane", || {
        let shown = shown(&pane);
        assert!(
            !shown.contains("got:1b5b313b3152"),
            "the terminal answered for itself: {shown:?}"
        );
        shown.contains("got:1b5b393b3952")
    });
}

/// The same on this computer, with a program that shows a view: `bateri split -- PROGRAM` in a
/// terminal here starts the program in a terminal of this computer's kablo, and the pane the app
/// makes for it reads that terminal from its first byte, as a terminal it is shown again. The
/// terminal kept the program's first questions for it, so nothing of what the pane reads is past
/// that was answered already: the pane answers, and the view opens.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_a_command_started_here_shows_its_view_in_the_pane_that_is_placed() {
    use bt_core::pencere::Action;
    use kablo_bateri::message::hex_word;
    use std::sync::atomic::Ordering;

    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("placed-here");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let channel = LocalChannel::new(ground.home.clone());
    let installed = ensure_here(&channel, &bundle, true).expect("kablo, installed");
    let kablo = ground.home.join(&installed.path);
    ground.kept = Some(kablo.clone());
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: StandIn {
            late: Some(Duration::from_millis(300)),
            ..Default::default()
        },
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    // The command, as the app carries it to this computer for a program on a server (`-S
    // @local`): it starts the program's terminal and says its number.
    let options = demopen_options(&ground.home);
    let program = options
        .command
        .as_ref()
        .and_then(|(_, words)| words.last().cloned())
        .expect("the program");
    let words = ["split", "--", program.as_str(), "--files"].map(hex_word);
    let ran = Command::new(&kablo)
        .args(["bateri", "--hex-here"])
        .args(&words)
        .env(sockdir_variable(), &ground.sockets)
        .env("HOME", &ground.home)
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::null())
        .output()
        .expect("kablo");
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(
        ran.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let id = SessionId::new(said.trim().rsplit('\n').next().unwrap_or_default())
        .expect("the number of the terminal");
    ground.made.push(id.clone());

    // The pane the app makes for it: the terminal is written beside the pane first, and the
    // pane finds it there.
    let pane = options.pane_uuid.clone().expect("a pane");
    ledger.shown(ACCOUNT, &id, Some(&pane));
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("the terminal of this Mac that was started");
    assert_eq!(ledger.terminals_of(ACCOUNT), [id], "found, not made again");
    let wake = PaneFlag::default();
    let pending = Arc::clone(&wake.pending);
    let session = Arc::new(
        bt_core::Session::streamed(options, Arc::new(wake), stream)
            .expect("a session over the stream"),
    );

    let begun = Instant::now();
    let mut started = false;
    while !started {
        if pending.swap(false, Ordering::AcqRel) {
            started = session
                .take_view_actions()
                .iter()
                .any(|action| matches!(action, Action::StartView(_)));
        }
        // A program that was told of a terminal that shows no views writes its list as text
        // and ends.
        assert!(
            started || (session.reader_alive() && begun.elapsed() < Duration::from_secs(20)),
            "the program was not answered by its pane and shows no view: {:?}",
            screen(&session)
        );
        thread::sleep(Duration::from_millis(2));
    }
    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    drop(session);
    service.stop();
}

/// `bateri split -- PROGRAM` here for a program that ends at once (`ls`): it has ended before the
/// pane the app makes for it comes for its terminal. The pane goes with it, as it would have had
/// it come in time, and is given no terminal in its place — it was given one: an empty shell,
/// under a number that named the program's terminal and not the one on the screen.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_a_command_started_here_that_ended_before_its_pane_came_takes_the_pane_with_it() {
    use crate::kablo::service::LocalAsk;
    use kablo_bateri::message::hex_word;
    use std::os::unix::net::UnixStream;

    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("placed-ended");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let channel = LocalChannel::new(ground.home.clone());
    let installed = ensure_here(&channel, &bundle, true).expect("kablo, installed");
    let kablo = ground.home.join(&installed.path);
    ground.kept = Some(kablo.clone());
    let backend = RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: StandIn::default(),
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");

    let words = ["split", "--", "/bin/sh", "-c", "exit 3"].map(hex_word);
    let ran = Command::new(&kablo)
        .args(["bateri", "--hex-here"])
        .args(&words)
        .env(sockdir_variable(), &ground.sockets)
        .env("HOME", &ground.home)
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::null())
        .output()
        .expect("kablo");
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(
        ran.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let id = SessionId::new(said.trim().rsplit('\n').next().unwrap_or_default())
        .expect("the number of the terminal");
    ground.made.push(id.clone());
    // The program has ended by the time the app makes the pane.
    thread::sleep(Duration::from_millis(400));

    // The pane the app makes for it, as it makes it: the terminal is written beside the pane
    // first, and the pane is a program's. What a terminal made in its place would run lasts, so
    // that one would be seen.
    let options = plain_options("sleep 30", &ground.home);
    let pane = options.pane_uuid.clone().expect("a pane");
    ledger.shown(ACCOUNT, &id, Some(&pane));
    let launch = options.child_launch();
    let (spec, size) = new_session(&launch, 1000);
    let (stream, mut ask) =
        LocalAsk::new(&pane, spec, size, launch, service.found_again(&pane)).expect("a request");
    ask.goes_with_its_terminal();
    service.submit_local(ask);

    // A socket whose far end is shut already refuses the options (macOS says `EINVAL`): the
    // stream has ended then, and the reads below return at once.
    let mut master = UnixStream::from(stream.master);
    let _ = master.set_nonblocking(false);
    let _ = master.set_read_timeout(Some(Duration::from_secs(20)));
    let mut shown = Vec::new();
    master
        .read_to_end(&mut shown)
        .expect("the pane's stream ends: it is given no terminal in place of the program's");
    let mut exit = UnixStream::from(stream.exit);
    let _ = exit.set_read_timeout(Some(Duration::from_secs(20)));
    exit.read_to_end(&mut Vec::new()).expect("the exit signal");
    assert!(!stream.status.is_ordinary(), "nor an ordinary shell");
    let code = stream.status.status().and_then(|status| status.code());
    assert!(matches!(code, None | Some(3)), "{code:?}");
    assert!(
        ledger
            .terminals_of(ACCOUNT)
            .iter()
            .all(|terminal| *terminal == id),
        "no terminal is made for the pane: {:?}",
        ledger.terminals_of(ACCOUNT)
    );
    eprintln!(
        "the pane was shown {:?} and ended with {code:?}",
        String::from_utf8_lossy(&shown)
    );
    service.stop();
}

/// Has the program receive `size` bytes of a file the pane gives it, and says how long it took
/// (from the call to its answer), the way the pane's turn drives the session.
#[allow(clippy::too_many_arguments)]
fn receive_time(
    label: &str,
    session: &Arc<bt_core::Session>,
    pending: &std::sync::atomic::AtomicBool,
    exited: &std::sync::atomic::AtomicBool,
    dir: &Path,
    source: &Path,
    content: &[u8],
    remote_to: Option<&str>,
    before: &dyn Fn(),
) -> Duration {
    use bt_core::pencere::{Action, FileGrant};
    use std::sync::atomic::Ordering;

    let files = crate::native_view::ViewFiles::new(
        Arc::new(Arc::downgrade(session)),
        Arc::new(|_: &Path| {}),
    );
    let mut started = false;
    let mut said: Vec<String> = Vec::new();
    let turn = |said: &mut Vec<String>, started: &mut bool| {
        if !pending.swap(false, Ordering::AcqRel) {
            return;
        }
        for action in session.take_view_actions() {
            match action {
                Action::StartView(_) => *started = true,
                Action::ToView(text) => said.push(text),
                Action::ReadFile {
                    read,
                    handle,
                    offset,
                    length,
                    ..
                } => files.read(read, &handle, offset, length),
                _ => {}
            }
        }
    };
    let begun = Instant::now();
    while !started {
        turn(&mut said, &mut started);
        assert!(begun.elapsed() < Duration::from_secs(30), "no view started");
        thread::sleep(Duration::from_millis(1));
    }
    eprintln!("[{label}] view started after {:?}", begun.elapsed());
    let given = crate::native_view::GivenFile::of(source).expect("a source");
    let handle = session
        .grant_file(&FileGrant { size: given.size })
        .expect("a handle");
    files.keep_given(&handle, given);
    let into = remote_to.map_or_else(|| dir.join(format!("received-{label}")), PathBuf::from);
    let request = format!(
        r#"{{"call":{{"id":1,"method":"receive","params":{{"handle":"{handle}","to":"{}"}}}}}}"#,
        into.display()
    );
    let deadline: u64 = std::env::var("BT_MEASURE_TIMEOUT_S")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(600);
    before();
    let since = Instant::now();
    assert!(session.module_message(&request), "the view is open");
    while !said
        .iter()
        .any(|text| text.contains(r#""response":{"id":1,"#))
    {
        turn(&mut said, &mut started);
        // A terminal that ends under the transfer (the server refused its input) is a visible
        // end, not a wait.
        if !session.reader_alive() {
            // What the view is told of the end comes a moment after the reader stopped.
            for _ in 0..200 {
                turn(&mut said, &mut started);
                thread::sleep(Duration::from_millis(5));
            }
            panic!(
                "[{label}] the terminal ended before the file was received, after {:?}; the \
                 pane was told the program ended: {}; the view saw: {said:?}",
                since.elapsed(),
                exited.load(Ordering::Acquire)
            );
        }
        assert!(
            since.elapsed() < Duration::from_secs(deadline),
            "[{label}] not received in time"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let took = since.elapsed();
    assert!(
        remote_to.is_some() || std::fs::read(&into).is_ok_and(|bytes| bytes == content),
        "[{label}] not as given"
    );
    took
}

/// Writes the figures of one run.
fn report(label: &str, took: Duration, bytes: usize) {
    eprintln!(
        "MEASURE {label}: {} MiB in {:.2} s = {:.2} MiB/s",
        bytes >> 20,
        took.as_secs_f64(),
        (bytes as f64 / 1_048_576.0) / took.as_secs_f64()
    );
}

/// The same file, received by the same program, through a PTY of the pane's own and through a
/// terminal of a real kablo. Run in release, with the example built first
/// (`cargo build --release -p bt-core --example demopen`):
/// `cargo test --release -p bt-shell-common --lib measure_file_receive -- --ignored --nocapture`.
/// `BT_MEASURE_MIB` (50), `BT_MEASURE_MODES` (`direct,kablo`) and `BT_MEASURE_TIMEOUT_S` (600) set
/// the size, the runs and the wait. The kablo run does not finish while the input path has no
/// back-pressure: the bytes the pane writes faster than the terminal reads are dropped on the way
/// (`BUSY` from the bridge, `INPUT_FULL` from the relay), and the program waits for them.
#[test]
#[ignore = "measurement: starts real processes and moves tens of megabytes"]
fn measure_file_receive_direct_pty_and_kablo() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mib: usize = std::env::var("BT_MEASURE_MIB")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(50);
    let size = mib << 20;
    let mut ground = Ground::new("measure");
    let source = ground.root.join("given");
    let content: Vec<u8> = (0..size)
        .map(|at| u8::try_from(at % 251).unwrap_or(0))
        .collect();
    std::fs::write(&source, &content).expect("a file");
    let modes = std::env::var("BT_MEASURE_MODES").unwrap_or_else(|_| "direct,kablo".to_owned());

    if modes.contains("direct") {
        let wake = PaneFlag::default();
        let pending = Arc::clone(&wake.pending);
        let exited = Arc::clone(&wake.exited);
        let session = Arc::new(
            bt_core::Session::spawn(demopen_options(&ground.home), Arc::new(wake))
                .expect("a session"),
        );
        let took = receive_time(
            "direct",
            &session,
            &pending,
            &exited,
            &ground.root,
            &source,
            &content,
            None,
            &|| {},
        );
        report("direct PTY (Session::spawn)", took, size);
        session.shutdown();
        let _ = std::fs::remove_file(ground.root.join("received-direct"));
    }

    if modes.contains("kablo") {
        let service_dir = ground.root.join("svc");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&service_dir)
            .expect("the service's directory");
        let kablo =
            kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
                .expect("a path");
        let backend = RealMac {
            bundle,
            home: ground.home.clone(),
            sockets: ground.sockets.clone(),
            streams: Default::default(),
            stand_in: Default::default(),
        };
        let ledger = Arc::new(Ledger::memory());
        let service = Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger))
            .expect("a service");
        let options = demopen_options(&ground.home);
        let (spec, term_size) = new_session(&options.child_launch(), 1000);
        let pane = options.pane_uuid.clone().expect("a pane");
        let stream = service
            .open_local_wait(&pane, spec, term_size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        let id = ledger.terminals_of(ACCOUNT).remove(0);
        ground.kept = Some(PathBuf::from(kablo));
        ground.made.push(id);
        let wake = PaneFlag::default();
        let pending = Arc::clone(&wake.pending);
        let exited = Arc::clone(&wake.exited);
        let session = Arc::new(
            bt_core::Session::streamed(options, Arc::new(wake), stream)
                .expect("a session over the stream"),
        );
        let took = receive_time(
            "kablo",
            &session,
            &pending,
            &exited,
            &ground.root,
            &source,
            &content,
            None,
            &|| {},
        );
        report("kablo terminal (Session::streamed)", took, size);
        service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
        drop(session);
        service.stop();
    }
}

/// What the ssh measurement keeps on the server: one directory below `/tmp`, named, made by the
/// measurement and removed with it. kablo's sockets (`KABLO_DIR`), its home and its binary are
/// all below it; the user's own kablo and its terminals are not looked at.
struct RaspDir {
    host: String,
    dir: String,
    made: Vec<SessionId>,
    /// A file of this measurement outside the directory, removed with it.
    extra: Option<String>,
}

impl RaspDir {
    fn ssh(&self) -> Command {
        let mut command = Command::new("ssh");
        command.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ControlMaster=no",
            &self.host,
        ]);
        command
    }

    /// Runs a script on the server, with its standard input from `input`.
    fn run(&self, script: &str, input: Stdio) -> (Option<i32>, String) {
        let output = self.ssh().arg(script).stdin(input).output().expect("ssh");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    fn put(&self, local: &Path, name: &str) {
        let file = std::fs::File::open(local).expect("a file to put");
        let script = format!(
            "cat > {dir}/{name} && chmod 755 {dir}/{name}",
            dir = self.dir
        );
        let (status, _) = self.run(&script, Stdio::from(file));
        assert_eq!(status, Some(0), "put {name}");
    }

    /// The environment kablo has on the server, as words of a script.
    fn env(&self) -> String {
        format!(
            "env HOME={dir}/h KABLO_DIR={dir}/s KABLO_TEST_END_KEEP_MS={keep}",
            dir = self.dir,
            keep = if std::env::var_os("BT_SSH_KEEP").is_some() {
                600_000
            } else {
                200
            }
        )
    }
}

impl Drop for RaspDir {
    fn drop(&mut self) {
        if std::env::var_os("BT_SSH_KEEP").is_some() {
            eprintln!("MEASURE kept: {}", self.dir);
            return;
        }
        let (_, err) = self.run(
            &format!("cat {}/attach.err 2>/dev/null | tail -5", self.dir),
            Stdio::null(),
        );
        if !err.trim().is_empty() {
            eprintln!("MEASURE attach.err: {}", err.trim());
        }
        // The terminals this measurement made, by name; then its own directory, and nothing else.
        let kablo = format!("{}/h/.local/share/bateri/kablo", self.dir);
        for id in &self.made {
            let script = format!(
                "{} {kablo}/*/kablo end --force {} >/dev/null 2>&1",
                self.env(),
                id.as_str()
            );
            let _ = self.run(&script, Stdio::null());
        }
        // What `end` did not reach, by process id and only if its command line names this directory.
        let leftover = format!(
            "for p in $(pgrep -f '[b]t-ssh-meas-{}/'); do kill $p; done",
            std::process::id()
        );
        let _ = self.run(&leftover, Stdio::null());
        if let Some(file) = &self.extra
            && file.contains("/bt-ssh-meas-")
            && file.ends_with(".recv")
        {
            let _ = self.run(&format!("rm -f {file}"), Stdio::null());
        }
        if self.dir.starts_with("/tmp/bt-ssh-meas") && self.dir.len() > "/tmp/bt-ssh-meas".len() {
            let _ = self.run(&format!("rm -rf {}", self.dir), Stdio::null());
        }
    }
}

/// This Mac's service, with a server for the one account it keeps: the bridge is `ssh`, the
/// kablo is the one put below the measurement's directory, its sockets are that directory's.
struct RaspBackend {
    rasp: Arc<Mutex<RaspDir>>,
    version: String,
}

impl Backend for RaspBackend {
    fn pane(&self, _: &Peer) -> PaneFound {
        PaneFound::Nowhere
    }
    fn route(&self, _: &[String]) -> Option<KabloHost> {
        None
    }
    fn master(&self, _: &KabloHost) -> Result<Option<Vec<Vec<u8>>>, Refusal> {
        Ok(None)
    }
    fn master_made(&self, _: &KabloHost, _: u8) -> Result<(), Refusal> {
        Ok(())
    }
    fn install(&self, _: &KabloHost, _: &[SessionId]) -> Result<Installed, Refusal> {
        Ok(Installed {
            target: kablo_proto::install::Target::LinuxAarch64,
            version: self.version.clone(),
            path: kablo_proto::install::install_path(&self.version)
                .map_err(|_| Refusal::plain())?,
            fresh: false,
            census: None,
        })
    }
    fn version(&self) -> Option<String> {
        Some(self.version.clone())
    }
    fn carry(&self, _: &KabloHost, installed: &Installed) -> io::Result<Carried> {
        let rasp = self.rasp.lock().unwrap_or_else(|e| e.into_inner());
        let mut command = rasp.ssh();
        command.arg(format!(
            "{} {}/h/{} attach 2>>{}/attach.err",
            rasp.env(),
            rasp.dir,
            installed.path,
            rasp.dir
        ));
        start(command)
    }
}

/// The same file, received by the same program on a server over ssh: `ssh <host>` carries
/// `kablo attach`, the terminal is `demopen --files` on the server, the file is on this Mac and
/// is read by handle. Needs `BT_SSH_DEMOPEN` (demopen built for the server, aarch64 musl) and the
/// server's kablo from the release (`KABLO_DIST`); `BT_SSH_HOST` (`rasp`), `BT_MEASURE_MIB` (50),
/// `BT_MEASURE_TIMEOUT_S` (600). Everything it makes on the server is below `/tmp/bt-ssh-meas-<pid>`.
#[test]
#[ignore = "measurement: starts real processes on a server and moves tens of megabytes over ssh"]
fn measure_file_receive_over_ssh() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run");
        return;
    };
    let Some(demopen) = std::env::var_os("BT_SSH_DEMOPEN").map(PathBuf::from) else {
        eprintln!("SKIPPED: BT_SSH_DEMOPEN is not set");
        return;
    };
    let host = std::env::var("BT_SSH_HOST").unwrap_or_else(|_| "rasp".to_owned());
    let mib: usize = std::env::var("BT_MEASURE_MIB")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(50);
    let size = mib << 20;
    let mut ground = Ground::new("measure-ssh");
    let source = ground.root.join("given");
    let content: Vec<u8> = (0..size)
        .map(|at| u8::try_from(at % 251).unwrap_or(0))
        .collect();
    std::fs::write(&source, &content).expect("a file");

    let dir = format!("/tmp/bt-ssh-meas-{}", std::process::id());
    let rasp = Arc::new(Mutex::new(RaspDir {
        host,
        dir: dir.clone(),
        made: Vec::new(),
        extra: None,
    }));
    let version = bundle.version().to_owned();
    {
        let rasp = rasp.lock().expect("lock");
        let (status, said) = rasp.run(
            &format!(
                "mkdir -m 700 {dir} && mkdir -m 700 {dir}/s && mkdir -p {dir}/h/.local/share/bateri/kablo/{version} && uname -m"
            ),
            Stdio::null(),
        );
        assert_eq!(status, Some(0), "the directory on the server");
        assert_eq!(said.trim(), "aarch64");
        let artifact = bundle
            .artifact(kablo_proto::install::Target::LinuxAarch64)
            .expect("a kablo for the server");
        rasp.put(
            &artifact.path,
            &format!("h/.local/share/bateri/kablo/{version}/kablo"),
        );
        rasp.put(&demopen, "demopen");
    }

    if std::env::var_os("BT_SSH_RAW").is_some() {
        // The same bytes through a bare `ssh host cat`, with the handshake taken off.
        let (host, _) = {
            let rasp = rasp.lock().expect("lock");
            (rasp.host.clone(), ())
        };
        let hello = Instant::now();
        let _ = Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", &host, "true"])
            .status();
        let hello = hello.elapsed();
        let file = std::fs::File::open(&source).expect("the file");
        let begun = Instant::now();
        let _ = Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", &host, "cat >/dev/null"])
            .stdin(Stdio::from(file))
            .status();
        let all = begun.elapsed();
        let net = all.saturating_sub(hello);
        eprintln!(
            "MEASURE raw ssh cat: {mib} MiB in {:.2} s (handshake {:.2} s) = {:.2} MiB/s net, {:.2} MiB/s with the handshake",
            all.as_secs_f64(),
            hello.as_secs_f64(),
            mib as f64 / net.as_secs_f64(),
            mib as f64 / all.as_secs_f64()
        );
    }
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let backend = RaspBackend {
        rasp: Arc::clone(&rasp),
        version,
    };
    let ledger = Arc::new(Ledger::memory());
    let service =
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service");
    let options = demopen_options(&ground.home);
    let (mut spec, term_size) = new_session(&options.child_launch(), 1000);
    spec.argv = [
        "/bin/sh",
        "-c",
        "sleep 5; set -m; \"$1\" --files",
        "sh",
        &format!("{dir}/demopen"),
    ]
    .iter()
    .map(|arg| arg.as_bytes().to_vec())
    .collect();
    spec.env.retain(|(name, _)| name != b"PWD");
    spec.env.push((b"PATH".to_vec(), b"/usr/bin:/bin".to_vec()));
    spec.cwd = Some(dir.clone().into_bytes());
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, spec, term_size, Duration::from_secs(60))
        .expect("a terminal on the server");
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    rasp.lock().expect("lock").made.push(id);
    let wake = PaneFlag::default();
    let pending = Arc::clone(&wake.pending);
    let exited = Arc::clone(&wake.exited);
    let session = Arc::new(
        bt_core::Session::streamed(options, Arc::new(wake), stream)
            .expect("a session over the stream"),
    );
    // `BT_SSH_RECV=/dev/shm`: the file lands in memory on the server (the disk there is slow).
    let remote_file = match std::env::var("BT_SSH_RECV") {
        Ok(place) => format!("{place}/bt-ssh-meas-{}.recv", std::process::id()),
        Err(_) => format!("{dir}/received"),
    };
    rasp.lock().expect("lock").extra = Some(remote_file.clone());
    let top: Mutex<Option<thread::JoinHandle<io::Result<String>>>> = Mutex::new(None);
    let mac_top: Mutex<Option<thread::JoinHandle<io::Result<String>>>> = Mutex::new(None);
    let begin_top = || {
        if std::env::var_os("BT_MAC_TOP").is_some() {
            *mac_top.lock().expect("lock") = Some(thread::spawn(|| {
                Command::new("sh")
                    .args(["-c", "top -l 6 -s 2 -o cpu -n 7 -stats pid,command,cpu | grep -E 'CPU usage|ssh|cloudflared|bt_shell|PID' | tail -n +4"])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            }));
        }
        if std::env::var_os("BT_SSH_TOP").is_none() {
            return;
        }
        let mut command = rasp.lock().expect("lock").ssh();
        command.arg("top -b -n 9 -d 2 -w 200 -o %CPU | awk '/%Cpu/{print} /^ *[0-9]+ /{ if ($9+0>=1.0) print }'");
        *top.lock().expect("lock") = Some(thread::spawn(move || {
            command
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        }));
    };
    let took = receive_time(
        "ssh",
        &session,
        &pending,
        &exited,
        &ground.root,
        &source,
        &content,
        Some(&remote_file),
        &begin_top,
    );
    report("kablo terminal over ssh (Session::streamed)", took, size);
    if let Some(top) = mac_top.lock().expect("lock").take() {
        eprintln!(
            "MEASURE mac top:\n{}",
            top.join().ok().and_then(Result::ok).unwrap_or_default()
        );
    }
    if let Some(top) = top.lock().expect("lock").take() {
        eprintln!(
            "MEASURE top (2 s samples, the first is since boot):\n{}",
            top.join().ok().and_then(Result::ok).unwrap_or_default()
        );
    }
    // What arrived is what was given: the size and the sum, on the server and here.
    let (_, there) = rasp
        .lock()
        .expect("lock")
        .run(&format!("md5sum < {remote_file}"), Stdio::null());
    let here = Command::new("md5")
        .arg("-q")
        .arg(&source)
        .output()
        .expect("md5");
    eprintln!(
        "MEASURE sums: server {} / here {}",
        there.trim(),
        String::from_utf8_lossy(&here.stdout).trim()
    );
    assert!(
        there.starts_with(String::from_utf8_lossy(&here.stdout).trim()),
        "not as given"
    );
    ground.kept = None;
    service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    drop(session);
    service.stop();
}

/// The contract the window keeps with the `bateri` command of kablo that two repositories write —
/// the counter (`kablo bateri --next-number`, which numbers the terminals the window opens) —
/// against the real kablo, not a stand-in: what kablo's own tests prove of its half, this proves of
/// the window's. (The words of a relayed command are the other: the tests of the relay below.)
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_real_kablo_counts_for_the_window() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    // The `bateri` command is kablo's from 0.6 on: an earlier release has none to hold to.
    let mut parts = bundle.version().split(['.', '-', '+']);
    let at_least_0_6 = match (
        parts.next().and_then(|part| part.parse::<u32>().ok()),
        parts.next().and_then(|part| part.parse::<u32>().ok()),
    ) {
        (Some(major), Some(minor)) => (major, minor) >= (0, 6),
        _ => false,
    };
    if !at_least_0_6 {
        eprintln!(
            "SKIPPED: kablo {} has no `bateri` command (KABLO_DIST names a 0.6 release)",
            bundle.version()
        );
        return;
    }
    let ground = Ground::new("contract");
    let channel = LocalChannel::new(ground.home.clone());
    let installed = match ensure_here(&channel, &bundle, true) {
        Ok(installed) => installed,
        Err(Failure::Impossible(why)) => {
            eprintln!("SKIPPED: this machine is not one kablo is built for: {why:?}");
            return;
        }
        Err(other) => panic!("kablo was not installed: {other:?}"),
    };

    // The window's counter is kablo's, run as the install put it: a number, once.
    let counting = LocalChannel {
        home: ground.home.clone(),
        limit: Duration::from_secs(15),
    };
    assert_eq!(install::next_number(&counting, &installed.path), Some(1));
    assert_eq!(install::next_number(&counting, &installed.path), Some(2));
    assert_eq!(
        std::fs::read_to_string(ground.home.join(".local/share/bateri/next")).expect("the counter"),
        "3\n"
    );
}

// ─── programs and connections over a real kablo ──────────────────────────

/// This Mac's connection to a real kablo with one terminal on it, so that the service has the
/// connection up for the programs and connections tests ask it for.
pub(crate) struct Here {
    ground: Ground,
    service: Service,
    mac: Arc<RealMac>,
    _terminal: bt_core::Stream,
}

impl Here {
    pub(crate) fn new(name: &str) -> Option<Here> {
        Here::logging_in_with(name, None)
    }

    /// As [`Here::new`], where the person logs in with `shell`.
    fn logging_in_with(name: &str, shell: Option<PathBuf>) -> Option<Here> {
        Here::with(name, shell, None)
    }

    /// As [`Here::new`], where the app takes what the programs say to it and `mailer` answers.
    fn mailing(
        name: &str,
        mailer: Arc<dyn Fn(crate::kablo::service::Letter) + Send + Sync>,
    ) -> Option<Here> {
        Here::with(name, None, Some(mailer))
    }

    /// As [`Here::new`], where a holder that connects is in a pane of the app's.
    fn with_panes(name: &str) -> Option<Here> {
        Here::standing_in(
            name,
            StandIn {
                panes: true,
                ..StandIn::default()
            },
        )
    }

    fn with(
        name: &str,
        shell: Option<PathBuf>,
        mailer: Option<Arc<dyn Fn(crate::kablo::service::Letter) + Send + Sync>>,
    ) -> Option<Here> {
        Here::standing_in(
            name,
            StandIn {
                shell,
                mailer,
                ..StandIn::default()
            },
        )
    }

    fn standing_in(name: &str, stand_in: StandIn) -> Option<Here> {
        let Some(bundle) = release() else {
            eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
            return None;
        };
        let mut ground = Ground::new(name);
        let service_dir = ground.root.join("svc");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&service_dir)
            .expect("the service's directory");
        let kablo =
            kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
                .expect("a path");
        let mac = Arc::new(RealMac {
            bundle,
            home: ground.home.clone(),
            sockets: ground.sockets.clone(),
            streams: Default::default(),
            stand_in,
        });
        let ledger = Arc::new(Ledger::memory());
        let service =
            Service::start(&service_dir, mac.clone(), Arc::clone(&ledger)).expect("a service");
        let options = plain_options("sleep 600", &ground.home);
        let (spec, size) = new_session(&options.child_launch(), 1000);
        let pane = options.pane_uuid.clone().expect("a pane");
        let terminal = service
            .open_local_wait(&pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        let id = ledger.terminals_of(ACCOUNT).remove(0);
        ground.kept = Some(PathBuf::from(kablo));
        ground.made.push(id);
        Some(Here {
            ground,
            service,
            mac,
            _terminal: terminal,
        })
    }

    /// This computer as a server a job runs programs on, over the real kablo.
    pub(crate) fn served(&self) -> crate::kablo::served::Served {
        crate::kablo::served::Served::new(self.service.backend(), super::host())
    }

    fn run(&self, words: &[&str]) -> Result<crate::kablo::remote::RemoteCommand, String> {
        let command = kablo_proto::v1::stream::Command::new(
            words.iter().map(|word| word.as_bytes().to_vec()).collect(),
        );
        self.service
            .streams()
            .command(ACCOUNT, command, Duration::from_secs(30))
    }
}

/// Starts `sleep` for ten minutes as a program of `dir` (its command line starts with `dir/sleep`,
/// as a kablo put below a ground's home does; a copy of a program of the system is not allowed to
/// run), apart from this process (the shell that starts it ends at once, as kablo's daemons are
/// apart from what started them): its process id.
fn sleep_apart(dir: &Path) -> String {
    let program = dir.join("sleep");
    let output = Command::new("/bin/sh")
        .args([
            "-c",
            "exec -a \"$0\" /bin/sleep 600 </dev/null >/dev/null 2>&1 & echo $!",
            &program.to_string_lossy(),
        ])
        .output()
        .expect("sh");
    let pid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert!(pid.parse::<u32>().is_ok(), "{pid:?}");
    pid
}

/// A ground's end ends every process that runs a program of the ground, whoever started it: a
/// command a test ran over the connection (the package watch) was no child of a warden and outlived
/// every run of the tests.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_ground_ends_a_program_of_its_own_that_nothing_of_it_started() {
    let ground = Ground::new("ends-its-own");
    let pid = sleep_apart(&ground.home);
    assert!(alive(&pid));
    drop(ground);
    let ended = (0..200).any(|_| {
        thread::sleep(Duration::from_millis(10));
        !alive(&pid)
    });
    if !ended {
        let _ = Command::new("kill").args(["-9", &pid]).status();
    }
    assert!(ended, "the program of the ground runs on");
}

/// A test that is killed drops no ground: what it left running from its grounds is ended when its
/// process is gone, and nothing else.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn what_a_killed_test_left_running_from_its_grounds_ends_with_its_process() {
    // A process that stands for the test that is killed, and a program left from its ground.
    let mut test = Command::new("/bin/sleep")
        .arg("2")
        .spawn()
        .expect("a stand-in for the test");
    let ground = PathBuf::from(format!("{}lifeline", grounds_of(test.id())));
    let left = sleep_apart(&ground.join("h"));
    // And one of another ground, that is not its.
    let other = TempRoot::new("not-a-ground");
    let kept = sleep_apart(&other.0);
    // Whatever this test ends with, neither runs on after it.
    let _ended = Leftovers(
        vec![
            (left.clone(), ground.join("h/sleep")),
            (kept.clone(), other.0.join("sleep")),
        ],
        ground.clone(),
    );
    let _ = Command::new("/bin/sh")
        .args(["-c", &lifeline_script(test.id())])
        .status()
        .expect("the lifeline");
    thread::sleep(Duration::from_millis(500));
    assert!(alive(&left), "ended while the test was there");
    let _ = test.wait();
    waits_for("what it left to end", || !alive(&left));
    assert!(alive(&kept), "a program of no ground of it was ended");
}

/// The processes a test started apart from itself, by their ids and the program each runs, and a
/// folder of its own: ended and removed when the test is, however it ends. A process id is ended
/// only while it still runs that program (an id is given again once its process is gone).
struct Leftovers(Vec<(String, PathBuf)>, PathBuf);

impl Drop for Leftovers {
    fn drop(&mut self) {
        for (pid, program) in &self.0 {
            let runs = Command::new("ps")
                .args(["-o", "args=", "-p", pid])
                .output()
                .is_ok_and(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .starts_with(program.to_string_lossy().as_ref())
                });
            if runs {
                let _ = Command::new("kill").args(["-9", pid]).status();
            }
        }
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// Whether the process `pid` is there.
fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_over_a_real_kablo_is_given_its_input_and_gives_its_output_errors_and_how_it_ended() {
    let Some(here) = Here::new("run") else {
        return;
    };
    let crate::kablo::remote::RemoteCommand {
        stdin,
        mut stdout,
        mut stderr,
        end,
    } = here
        .run(&[
            "sh",
            "-c",
            "echo out-first; echo err-first >&2; cat; echo out-last; echo err-last >&2; exit 5",
        ])
        .expect("a program");
    let mut stdin = stdin.expect("an input");
    stdin.write_all(b"typed\n").expect("written");
    drop(stdin);
    // The two are read apart: neither waits for the other.
    let errors = thread::spawn(move || {
        let mut err = String::new();
        stderr.read_to_string(&mut err).expect("errors");
        err
    });
    let mut out = String::new();
    stdout.read_to_string(&mut out).expect("output");
    assert_eq!(out, "out-first\ntyped\nout-last\n");
    assert_eq!(errors.join().expect("errors"), "err-first\nerr-last\n");
    assert_eq!(end.wait(), Ok(Exit::Code(5)));
}

/// The pid of the bridge (`kablo attach`) a service keeps from below `home`, if it has one.
fn bridge_pid(home: &Path) -> Option<u32> {
    let listing = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .ok()?;
    let home = home.to_string_lossy().into_owned();
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .find_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            let command = command.trim_start();
            (command.starts_with(&home) && command.ends_with(" attach"))
                .then(|| pid.parse().ok())
                .flatten()
        })
}

/// What a program says over the connection to this Mac's kablo: `Err` is why there is none.
fn says_over(here: &Here, word: &str) -> Result<String, String> {
    let crate::kablo::remote::RemoteCommand {
        stdin,
        mut stdout,
        end,
        ..
    } = here.run(&["sh", "-c", &format!("echo {word}")])?;
    drop(stdin);
    let mut out = String::new();
    stdout.read_to_string(&mut out).map_err(|e| e.to_string())?;
    let _ = end.wait();
    Ok(out)
}

/// The folder of kablo is removed while the connection is up and the bridge goes: the file is not
/// there to start, the next dial writes kablo again, a bridge is made from it, and the terminal
/// that ran from the removed file is still there. The service is the real one, over a real kablo.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_kablo_removed_while_the_connection_is_up_is_written_again_and_the_terminal_lives() {
    let Some(here) = Here::new("removed") else {
        return;
    };
    let kablo = here
        .ground
        .kept
        .clone()
        .expect("the kablo the terminal runs from");
    let home = here.ground.home.clone();
    assert_eq!(says_over(&here, "before").as_deref(), Ok("before\n"));
    let bridge = {
        let mut found = None;
        waits_for("the bridge", || {
            found = bridge_pid(&home);
            found.is_some()
        });
        found.expect("the bridge")
    };

    std::fs::remove_dir_all(kablo.parent().expect("a version folder")).expect("removed");
    // SAFETY: a signal to the bridge of this test's own service, found by its home.
    unsafe { libc::kill(bridge as libc::pid_t, libc::SIGKILL) };

    waits_for("kablo written again", || kablo.exists());
    waits_for("a bridge from it", || {
        bridge_pid(&home).is_some_and(|pid| pid != bridge)
    });
    waits_for("the connection back", || {
        says_over(&here, "after").as_deref() == Ok("after\n")
    });
    // The terminal that ran from the removed file went on, and is the account's still.
    let listed = Command::new(&kablo)
        .arg("list")
        .env(sockdir_variable(), &here.ground.sockets)
        .stdin(Stdio::null())
        .output()
        .expect("kablo");
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    let id = here.ground.made.first().expect("a terminal");
    assert!(listed.contains(id.as_str()), "{listed}");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_the_server_cannot_start_is_refused_in_the_servers_words() {
    let Some(here) = Here::new("refused") else {
        return;
    };
    let error = here
        .run(&["/nonexistent-dir/no-such-program"])
        .err()
        .expect("refused");
    assert_eq!(error, "No such file or directory");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_whose_handles_are_dropped_is_ended_on_the_server() {
    let Some(here) = Here::new("hangup") else {
        return;
    };
    let pidfile = here.ground.home.join("pid");
    let command = here
        .run(&[
            "sh",
            "-c",
            &format!("echo $$ > '{}'; exec sleep 600", pidfile.display()),
        ])
        .expect("a program");
    let started = Instant::now();
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        {
            break pid;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the program never started"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert!(alive(&pid), "the program runs while it is held");
    drop(command);
    let dropped = Instant::now();
    while alive(&pid) && dropped.elapsed() < Duration::from_secs(20) {
        thread::sleep(Duration::from_millis(50));
    }
    let ended = !alive(&pid);
    if !ended {
        // What the test started is not left behind.
        let _ = Command::new("kill").args(["-9", &pid]).status();
    }
    assert!(
        ended,
        "the program was still there 20 s after its handles were dropped"
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_connection_over_a_real_kablo_reaches_a_server_of_the_far_machine_and_its_ends_end_apart() {
    let Some(here) = Here::new("tcp") else {
        return;
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("an address").port();
    // The far end answers each line with its length and, when the other end has said all it has,
    // says "bye" and closes.
    let far = thread::spawn(move || {
        let (mut peer, _) = listener.accept().expect("a connection");
        let mut said = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = peer.read(&mut buf).expect("read");
            if n == 0 {
                break;
            }
            said.extend_from_slice(buf.get(..n).unwrap_or_default());
            peer.write_all(format!("{}\n", said.len()).as_bytes())
                .expect("answered");
        }
        peer.write_all(b"bye").expect("said bye");
        said
    });
    let mut remote = here
        .service
        .streams()
        .connection(ACCOUNT, "127.0.0.1", port, Duration::from_secs(30))
        .expect("a connection");
    let mut writer = remote.writer.take().expect("a writer");
    writer.write_all(b"hello").expect("written");
    let mut first = [0u8; 2];
    remote.reader.read_exact(&mut first).expect("the answer");
    assert_eq!(&first, b"5\n");
    drop(writer);
    let mut rest = String::new();
    remote.reader.read_to_string(&mut rest).expect("the rest");
    assert_eq!(rest, "bye");
    assert_eq!(far.join().expect("the far end"), b"hello");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn thirty_two_megabytes_go_through_a_program_and_come_back_whole_while_both_are_read_and_written() {
    let Some(here) = Here::new("big") else {
        return;
    };
    const BYTES: usize = 32 << 20;
    let crate::kablo::remote::RemoteCommand {
        stdin,
        mut stdout,
        stderr: _stderr,
        end,
    } = here.run(&["cat"]).expect("a program");
    let mut stdin = stdin.expect("an input");
    let started = Instant::now();
    let writer = thread::spawn(move || {
        let mut chunk = vec![0u8; 61_440];
        let mut sent = 0usize;
        while sent < BYTES {
            let n = chunk.len().min(BYTES - sent);
            for (offset, byte) in chunk.iter_mut().take(n).enumerate() {
                *byte = ((sent + offset) % 251) as u8;
            }
            stdin
                .write_all(chunk.get(..n).unwrap_or_default())
                .expect("written");
            sent += n;
        }
    });
    let (done, heard) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buf = vec![0u8; 100_000];
        let mut got = 0usize;
        let mut wrong = None;
        loop {
            let n = stdout.read(&mut buf).expect("read");
            if n == 0 {
                break;
            }
            for (offset, byte) in buf.iter().take(n).enumerate() {
                if *byte != ((got + offset) % 251) as u8 && wrong.is_none() {
                    wrong = Some(got + offset);
                }
            }
            got += n;
        }
        let _ = done.send((got, wrong));
    });
    let (got, wrong) = heard
        .recv_timeout(Duration::from_secs(180))
        .expect("the 32 MiB came back in time");
    assert_eq!(wrong, None, "the first wrong byte");
    assert_eq!(got, BYTES);
    writer.join().expect("the writer");
    reader.join().expect("the reader");
    assert_eq!(end.wait(), Ok(Exit::Code(0)));
    report(
        "32 MiB through a program, both ways",
        started.elapsed(),
        BYTES * 2,
    );
}

/// The pids of the processes on this machine that run the helper's script.
fn helper_shells() -> std::collections::HashSet<String> {
    let listing = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter(|line| line.contains("IFS= read -r bt_line"))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_helper_over_a_real_kablo_answers_what_exists_the_ports_and_the_load_and_leaves_no_sh_idle() {
    use crate::kablo::served::Served;
    use crate::remote_helper::{Answer, Dial, LoadReply, Query, RemoteHelper, Reply, Request};
    let Some(here) = Here::new("helper") else {
        return;
    };
    let before = helper_shells();
    let file = here.ground.home.join("a file.txt");
    std::fs::write(&file, b"twelve bytes").expect("a file");
    let backend = here.service.backend();
    let mut helper = RemoteHelper::idling(Duration::from_millis(500));
    let mut ask = |query: Query| {
        let (tx, answers) = mpsc::channel();
        let backend = Arc::clone(&backend);
        let reply: Reply = Box::new(move |answer| {
            let _ = tx.send(answer);
        });
        helper.ask(Request {
            command: 1,
            dial: Dial::new(
                Served::new(Arc::clone(&backend), super::host()),
                crate::ssh_route::Ask::Never,
            ),
            host: "this computer".to_owned(),
            query,
            reply,
        });
        answers
            .recv_timeout(Duration::from_secs(60))
            .expect("the worker replies")
    };

    // What exists, and what a folder holds.
    let path = file.to_string_lossy().into_owned();
    let answer = ask(Query::Verify {
        candidates: vec!["nowhere-at-all".to_owned(), path.clone()],
        cwd: here.ground.home.to_string_lossy().into_owned(),
    });
    match answer {
        Ok(Answer::Verified(Some((1, found, entry)))) => {
            assert_eq!(found, path);
            assert!(
                matches!(
                    entry,
                    crate::remote_files::RemoteEntry::File { size: Some(12), .. }
                ),
                "{entry:?}"
            );
        }
        other => panic!("expected the second candidate, got {other:?}"),
    }
    let home = here.ground.home.to_string_lossy().into_owned();
    assert!(matches!(
        ask(Query::Count(home)),
        Ok(Answer::Counted(Some(
            crate::remote_files::RemoteEntry::Dir(_)
        )))
    ));
    // The load line and the port list: a Linux server reads them, any other says it cannot.
    assert!(matches!(
        ask(Query::Load { detail: false }),
        Ok(Answer::Load(LoadReply::Sample(_) | LoadReply::NoProc))
    ));
    assert!(matches!(
        ask(Query::Ports {
            shell: std::process::id()
        }),
        Ok(Answer::Ports(_))
    ));

    // One `sh` runs on the server for all of it, and it is gone once the helper has idled.
    let ours: Vec<String> = helper_shells().difference(&before).cloned().collect();
    assert_eq!(ours.len(), 1, "one helper shell: {ours:?}");
    let idled = Instant::now();
    while idled.elapsed() < Duration::from_secs(20) && ours.iter().any(|pid| alive(pid)) {
        thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<&String> = ours.iter().filter(|pid| alive(pid)).collect();
    for pid in &left {
        // What the test started is not left behind.
        let _ = Command::new("kill").args(["-9", pid]).status();
    }
    assert!(left.is_empty(), "the helper's sh stayed: {left:?}");
}

/// The pids of the processes on this machine that run a program with these words.
fn running(words: &str) -> std::collections::HashSet<String> {
    let listing = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter(|line| line.contains(words))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_folder_goes_up_and_comes_down_over_a_real_kablo_with_the_same_contents() {
    use crate::download::{self, Conflict};
    use crate::kablo::served::Served;
    use crate::ssh_route::Ask;
    use crate::upload::{self, Outcome, Shared};
    let Some(here) = Here::new("updown") else {
        return;
    };
    let served = Served::new(here.service.backend(), super::host());
    let home = here.ground.home.clone();
    let site = home.join("src/site");
    std::fs::create_dir_all(site.join("css")).expect("a tree");
    std::fs::write(site.join("css/site.css"), b"body{}").expect("a file");
    std::fs::write(site.join("a name with spaces.js"), vec![b'j'; 70_000]).expect("a file");
    let server = home.join("server");
    std::fs::create_dir_all(&server).expect("the server's folder");

    // Up: the probe finds the folder, the stream puts the tree in it.
    let (items, reply) = upload::probe(
        &served,
        Ask::Never,
        "this computer",
        Some(&server.to_string_lossy()),
        &[site.to_string_lossy().into_owned()],
    )
    .expect("a probe");
    assert!(reply.existing.is_empty());
    let shared = Arc::new(Shared::default());
    assert_eq!(
        upload::transfer(&served, &items[0], &reply.dir, &shared, || {}),
        Outcome::Done
    );
    assert_eq!(shared.progress().1, 2, "two files went");
    assert_eq!(
        std::fs::read(server.join("site/css/site.css")).expect("css"),
        b"body{}"
    );
    assert_eq!(
        std::fs::read(server.join("site/a name with spaces.js"))
            .expect("js")
            .len(),
        70_000
    );

    // Down: the same tree lands whole in the folder it is given.
    let landing = home.join("Downloads");
    std::fs::create_dir_all(&landing).expect("a landing folder");
    let (outcome, landed) = download::transfer(
        &served,
        &server.join("site").to_string_lossy(),
        &landing.join("site"),
        Conflict::KeepBoth,
        &Arc::new(Shared::default()),
        || {},
        |_| {},
    );
    assert_eq!(outcome, Outcome::Done);
    assert_eq!(landed, Some(landing.join("site")));
    assert_eq!(
        std::fs::read(landing.join("site/css/site.css")).expect("css"),
        b"body{}"
    );
    assert_eq!(
        std::fs::read(landing.join("site/a name with spaces.js"))
            .expect("js")
            .len(),
        70_000
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_cancelled_upload_ends_its_tar_on_the_server_and_removes_the_half_written_file() {
    use crate::kablo::served::Served;
    use crate::upload::{self, Outcome, Shared};
    let Some(here) = Here::new("cancel") else {
        return;
    };
    let served = Served::new(here.service.backend(), super::host());
    let home = here.ground.home.clone();
    let server = home.join("server");
    std::fs::create_dir_all(&server).expect("the server's folder");
    let big = home.join("big.bin");
    {
        let mut file = std::fs::File::create(&big).expect("a big file");
        let block = vec![b'z'; 8 << 20];
        for _ in 0..48 {
            file.write_all(&block).expect("a block");
        }
    }
    let before = running("tar -x -v -p -o -f -");
    let item = upload::measure(&big).expect("measured");
    let dir = server.to_string_lossy().into_owned();
    let shared = Arc::new(Shared::default());
    let (sender, ended) = mpsc::channel();
    thread::spawn({
        let shared = Arc::clone(&shared);
        let served = served.clone();
        move || {
            let _ = sender.send(upload::transfer(&served, &item, &dir, &shared, || {}));
        }
    });
    // The server's tar has begun the file when it is there; it has said so a moment later.
    let began = Instant::now();
    while !server.join("big.bin").exists() && began.elapsed() < Duration::from_secs(30) {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        server.join("big.bin").exists(),
        "the stream never got going"
    );
    thread::sleep(Duration::from_millis(100));
    shared.cancel();
    let outcome = ended
        .recv_timeout(Duration::from_secs(30))
        .expect("the stream thread ended");
    assert_eq!(outcome, Outcome::Cancelled);

    // The server's tar is gone with the stream, and the file it had begun is removed.
    let waited = Instant::now();
    while running("tar -x -v -p -o -f -")
        .difference(&before)
        .next()
        .is_some()
        && waited.elapsed() < Duration::from_secs(20)
    {
        thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<String> = running("tar -x -v -p -o -f -")
        .difference(&before)
        .cloned()
        .collect();
    for pid in &left {
        // What the test started is not left behind.
        let _ = Command::new("kill").args(["-9", pid]).status();
    }
    assert!(left.is_empty(), "the server's tar stayed: {left:?}");
    assert!(
        !server.join("big.bin").exists(),
        "the half-written file stayed"
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_write_to_a_program_that_reads_nothing_waits_on_its_window_until_the_program_is_ended() {
    use std::sync::atomic::AtomicBool;
    let Some(here) = Here::new("blocked") else {
        return;
    };
    let mut command = here.run(&["sleep", "600"]).expect("a program");
    let mut input = command.stdin.take().expect("its input");
    let end = Arc::clone(&command.end);
    let (sender, result) = mpsc::channel();
    thread::spawn(move || {
        let stop = AtomicBool::new(false);
        let bytes = vec![b'q'; 16 << 20];
        let _ = sender.send(input.write_all_within(
            &bytes,
            Duration::from_secs(120),
            Duration::from_millis(10),
            &stop,
        ));
    });
    assert!(
        result.recv_timeout(Duration::from_millis(1500)).is_err(),
        "sixteen megabytes were taken by a program that reads nothing"
    );
    end.kill();
    let written = result
        .recv_timeout(Duration::from_secs(20))
        .expect("the write ended with the program");
    assert_eq!(
        written.expect_err("the stream is over").kind(),
        std::io::ErrorKind::BrokenPipe
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_forward_over_a_real_kablo_carries_both_ways_and_ends_with_its_connections() {
    use crate::kablo::served::Served;
    use crate::port_forward::{self, forward};
    let Some(here) = Here::new("forward") else {
        return;
    };
    let served = Served::new(here.service.backend(), super::host());
    // A server of the far machine: whatever it is sent it sends back.
    let echo = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("an echo server");
    let echo_port = echo.local_addr().expect("an address").port();
    thread::spawn(move || {
        for connection in echo.incoming().flatten() {
            thread::spawn(move || {
                let mut connection = connection;
                let mut again = connection.try_clone().expect("a clone");
                let _ = std::io::copy(&mut connection, &mut again);
            });
        }
    });
    let local = port_forward::free_local_port(0).expect("a free port");
    let forwarding = forward(&served, local, [127, 0, 0, 1].into(), echo_port).expect("a forward");
    assert_eq!(forwarding.local(), local);

    // A megabyte goes through and comes back whole while it is being read.
    let bytes: Vec<u8> = (0..1 << 20).map(|at| (at * 31 % 251) as u8).collect();
    let mut client = std::net::TcpStream::connect(("127.0.0.1", local)).expect("the local port");
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("a timeout");
    let mut sending = client.try_clone().expect("a clone");
    let sent = bytes.clone();
    let writing = thread::spawn(move || {
        sending.write_all(&sent).expect("the bytes go");
    });
    let mut back = vec![0u8; bytes.len()];
    client.read_exact(&mut back).expect("the bytes come back");
    writing.join().expect("the writer");
    assert!(back == bytes, "the same bytes");

    // A second connection is its own.
    let mut second = std::net::TcpStream::connect(("127.0.0.1", local)).expect("a second one");
    second
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("a timeout");
    second.write_all(b"ping").expect("a write");
    let mut pong = [0u8; 4];
    second.read_exact(&mut pong).expect("an echo");
    assert_eq!(&pong, b"ping");

    // Ending the forward closes the open connections and the port.
    drop(forwarding);
    let mut rest = Vec::new();
    let ended = client.read_to_end(&mut rest);
    assert!(
        ended.is_ok() || ended.is_err_and(|error| error.kind() != std::io::ErrorKind::WouldBlock),
        "the connection stayed open"
    );
    let waited = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", local)).is_ok()
        && waited.elapsed() < Duration::from_secs(10)
    {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", local)).is_err(),
        "the port still listens"
    );

    // A port that is taken here is told in the words of the system.
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a taken port");
    let taken_port = taken.local_addr().expect("an address").port();
    let error =
        forward(&served, taken_port, [127, 0, 0, 1].into(), echo_port).expect_err("a taken port");
    assert_eq!(
        error,
        format!("bind [127.0.0.1]:{taken_port}: Address already in use")
    );
}

// ─── a relayed command over a real kablo ─────────────────────────────────

mod relayed {
    use super::*;
    use crate::agent::message::{Kind, Relay, Reply};
    use crate::agent::relay::serve;
    use crate::kablo::service::Gone;
    use crate::ssh_route::Ask;
    use bt_core::CommandLevel;

    /// Writes the `bateri` command of the machine the `home` is the home of, as a program with
    /// `body` to run in place of kablo's.
    fn stub_bateri(home: &Path, body: &str) {
        let at = home.join(".local/share/bateri/shell/bin/bateri");
        std::fs::create_dir_all(at.parent().expect("a directory")).expect("bin");
        std::fs::write(&at, format!("#!/bin/sh\n{body}\n")).expect("the command");
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).expect("exec");
    }

    /// The `bateri` command kablo's installation writes (`ensure_here`), which starts kablo.
    fn real_bateri(here: &Here) {
        let bundle = release().expect("a release");
        ensure_here(&LocalChannel::new(here.ground.home.clone()), &bundle, true)
            .expect("kablo and its command");
    }

    fn relay(server: &str, words: &[&str]) -> Relay {
        Relay {
            server: server.to_owned(),
            words: words.iter().map(|word| (*word).to_owned()).collect(),
        }
    }

    /// What the app answers a program that asked for `relay`, with `prod` a server whose commands
    /// are at `prod_level` and this computer's at `local_level`.
    fn answer(
        here: &Here,
        prod_level: CommandLevel,
        local_level: CommandLevel,
        relay: &Relay,
        gone: &Gone,
    ) -> Reply {
        *here.mac.stand_in.level.lock().expect("lock") = Some(prod_level);
        serve(
            Some(here.service.backend()),
            Ask::Never,
            local_level,
            &|_| Vec::new(),
            relay,
            gone,
        )
    }

    fn relayed(reply: Reply) -> crate::agent::message::Relayed {
        match reply {
            Reply::Relayed(relayed) => relayed,
            other => panic!("not a relayed command: {other:?}"),
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn the_words_of_a_relayed_command_reach_kablos_bateri_whole_for_a_server_and_for_this_computer()
    {
        let Some(here) = Here::new("relay-words") else {
            return;
        };
        real_bateri(&here);
        // Kablo reads the words (hex) and says which one it does not know, in the words it was
        // given: nothing a shell on the way reads changed them.
        let word = "a b'c\"d$HOME`x`\\z\nand a line";
        for server in ["prod", "@local"] {
            let reply = answer(
                &here,
                CommandLevel::Full,
                CommandLevel::Own,
                &relay(server, &[word]),
                &Gone::new(),
            );
            let said = relayed(reply);
            assert_eq!(said.status, 64, "{server}: {said:?}");
            assert_eq!(
                said.stderr[..2],
                ["bateri: no command 'a b'c\"d$HOME`x`\\z", "and a line'"],
                "{server}: {said:?}"
            );
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_split_for_this_computer_starts_the_program_it_names_and_is_told_when_it_names_none() {
        let Some(mut here) = Here::new("relay-split") else {
            return;
        };
        real_bateri(&here);
        let home = here.ground.home.clone();
        // This computer is the app's own, not its server: a shell bateri has an integration for,
        // named alone, is the program asked for, and a bootstrap left in the home is not run.
        let shells = home.join("shells");
        std::fs::create_dir_all(&shells).expect("a directory");
        let shell = shells.join("zsh");
        std::fs::write(
            &shell,
            format!(
                "#!/bin/sh\n: > '{}'\nexec cat\n",
                home.join("shell.ran").display()
            ),
        )
        .expect("a shell");
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).expect("exec");
        let boot = home.join(".local/share/bateri/shell/boot.sh");
        std::fs::create_dir_all(boot.parent().expect("a directory")).expect("shell directory");
        std::fs::write(
            &boot,
            format!("touch '{}'\nexec cat\n", home.join("boot.ran").display()),
        )
        .expect("a bootstrap");

        let said = relayed(answer(
            &here,
            CommandLevel::Full,
            CommandLevel::Own,
            &relay("@local", &["split", "--", &shell.display().to_string()]),
            &Gone::new(),
        ));
        assert_eq!(said.status, 0, "{said:?}");
        assert_eq!(said.stdout, "p1\n", "{said:?}");
        here.ground
            .made
            .push(SessionId::new("p1").expect("a terminal name"));
        let started = Instant::now();
        while !home.join("shell.ran").exists() && started.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(home.join("shell.ran").exists(), "the shell did not start");
        assert!(!home.join("boot.ran").exists(), "the bootstrap ran");

        // No program: nothing is started, and the program that asked is told what to do.
        let said = relayed(answer(
            &here,
            CommandLevel::Full,
            CommandLevel::Own,
            &relay("@local", &["split"]),
            &Gone::new(),
        ));
        assert_eq!(said.status, 1, "{said:?}");
        assert_eq!(said.stdout, "", "{said:?}");
        let text = said.stderr.join("\n");
        assert!(text.contains("needs a program"), "{text}");
        assert!(!text.contains("bateri terminal"), "{text}");
        assert!(!home.join(".local/share/bateri/terminals/p2").exists());
        assert!(!home.join("boot.ran").exists(), "the bootstrap ran");
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_relayed_command_runs_with_the_path_of_a_login_shell_for_a_server_and_for_this_computer() {
        let shells = TempRoot::new("relay-login-shell");
        let shell = shells.0.join("login-shell");
        std::fs::write(
            &shell,
            "#!/bin/sh\nPATH=\"$HOME/login-bin:$PATH\"\nexport PATH\nexec /bin/sh \"$@\"\n",
        )
        .expect("a shell");
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).expect("exec");
        let Some(here) = Here::logging_in_with("relay-path", Some(shell)) else {
            return;
        };
        stub_bateri(&here.ground.home, "echo \"$PATH\"");
        for server in ["prod", "@local"] {
            let reply = answer(
                &here,
                CommandLevel::Full,
                CommandLevel::Own,
                &relay(server, &["capture", "p9"]),
                &Gone::new(),
            );
            let said = relayed(reply);
            let path = said.stdout.trim_end();
            // (`path_helper` of the login shell puts the entries where it likes: it is there.)
            assert!(
                path.split(':')
                    .any(|entry| entry == format!("{}/login-bin", here.ground.home.display())),
                "{server}: {said:?}"
            );
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_relayed_command_ends_on_the_server_when_the_conversation_does() {
        let Some(here) = Here::new("relay-gone") else {
            return;
        };
        let pid_file = here.ground.home.join("pid");
        stub_bateri(
            &here.ground.home,
            &format!("echo $$ > '{}'; exec sleep 600", pid_file.display()),
        );
        for server in ["prod", "@local"] {
            let _ = std::fs::remove_file(&pid_file);
            let gone = Gone::new();
            let waiting = {
                let backend = here.service.backend();
                let gone = gone.clone();
                let ask = relay(server, &["wait", "p9"]);
                let prod = *here.mac.stand_in.level.lock().expect("lock");
                thread::spawn(move || {
                    let _ = prod;
                    serve(
                        Some(backend),
                        Ask::Never,
                        CommandLevel::Own,
                        &|_| Vec::new(),
                        &ask,
                        &gone,
                    )
                })
            };
            *here.mac.stand_in.level.lock().expect("lock") = Some(CommandLevel::Full);
            let started = Instant::now();
            while !pid_file.exists() && started.elapsed() < Duration::from_secs(30) {
                thread::sleep(Duration::from_millis(20));
            }
            let pid = std::fs::read_to_string(&pid_file)
                .expect("the command started")
                .trim()
                .to_owned();
            assert!(alive(&pid), "{server}: the command is not running");
            // The program that asked hung up (`^C` on `bateri wait`).
            gone.end();
            let _ = waiting.join().expect("the relay ended");
            let ended = Instant::now();
            while alive(&pid) && ended.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(!alive(&pid), "{server}: the command is still running");
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_relayed_command_that_prints_more_than_four_mib_is_ended_and_the_answer_says_so() {
        let Some(here) = Here::new("relay-loud") else {
            return;
        };
        let pid_file = here.ground.home.join("pid");
        stub_bateri(
            &here.ground.home,
            &format!("echo $$ > '{}'; exec yes x", pid_file.display()),
        );
        for server in ["prod", "@local"] {
            let reply = answer(
                &here,
                CommandLevel::Full,
                CommandLevel::Own,
                &relay(server, &["capture", "p9"]),
                &Gone::new(),
            );
            match reply {
                Reply::Failed(failed) => {
                    assert_eq!(failed.kind, Kind::Failed);
                    assert_eq!(
                        failed.text,
                        format!("bateri capture on {server} printed more than 4 MiB and was ended")
                    );
                }
                other => panic!("{server}: {other:?}"),
            }
            // The command is ended on the server too, not left to print to nobody.
            let pid = std::fs::read_to_string(&pid_file)
                .expect("the command started")
                .trim()
                .to_owned();
            let waited = Instant::now();
            while alive(&pid) && waited.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_millis(50));
            }
            assert!(!alive(&pid), "{server}: the command is still running");
        }
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn commands_that_are_off_are_refused_before_anything_runs_and_nobody_is_asked_for_a_password() {
        let Some(here) = Here::new("relay-off") else {
            return;
        };
        let marker = here.ground.home.join("ran");
        stub_bateri(
            &here.ground.home,
            &format!("echo ran > '{}'", marker.display()),
        );
        // The server's commands are off.
        let refused = |reply: Reply| match reply {
            Reply::Failed(failed) => {
                assert_eq!(failed.kind, Kind::Refused, "{failed:?}");
                failed.text
            }
            other => panic!("not refused: {other:?}"),
        };
        let text = refused(answer(
            &here,
            CommandLevel::Off,
            CommandLevel::Full,
            &relay("prod", &["capture", "p9"]),
            &Gone::new(),
        ));
        assert!(text.contains("off"), "{text}");
        // This computer's are.
        refused(answer(
            &here,
            CommandLevel::Full,
            CommandLevel::Off,
            &relay("@local", &["capture", "p9"]),
            &Gone::new(),
        ));
        assert!(!marker.exists(), "something ran");
        // A name that is no server bateri keeps terminals on.
        match answer(
            &here,
            CommandLevel::Full,
            CommandLevel::Full,
            &relay("elsewhere", &["capture", "p9"]),
            &Gone::new(),
        ) {
            Reply::Failed(failed) => {
                assert!(
                    failed
                        .text
                        .contains("elsewhere is not a server bateri keeps"),
                    "{failed:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(!marker.exists(), "something ran");
        // A program in no pane (a cron job) is asked of nobody: every server was reached with a
        // call that cannot open a sheet (this computer needs no login).
        assert_eq!(
            *here.mac.stand_in.asked.lock().expect("lock"),
            [false, false]
        );
    }

    /// A real sshd (the container of kablo's `tests/e2e`, started by hand with a key of the
    /// trial's own), as the one server of the service: the bridge is `ssh <destination> kablo
    /// attach`, and `prod` is that server.
    struct Sshd {
        /// The words before the command: ssh's options and the destination.
        ssh: Vec<String>,
        version: String,
        streams: std::sync::OnceLock<crate::kablo::service::Streams>,
    }

    impl Sshd {
        fn command(&self) -> Command {
            let mut command = Command::new("ssh");
            command.args(&self.ssh);
            command
        }

        /// Runs `script` on the server, with `input` for its standard input.
        fn run(&self, script: &str, input: &[u8]) -> (Option<i32>, String) {
            let mut child = self
                .command()
                .arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("ssh");
            let mut stdin = child.stdin.take().expect("stdin");
            let input = input.to_vec();
            let writer = thread::spawn(move || {
                let _ = stdin.write_all(&input);
            });
            let output = child.wait_with_output().expect("ssh");
            let _ = writer.join();
            // The person's startup files talk before the script does (the container's .bashrc).
            let said = String::from_utf8_lossy(&output.stdout);
            let said: Vec<&str> = said
                .lines()
                .filter(|line| !line.starts_with("kablo-e2e: noise"))
                .collect();
            (output.status.code(), said.join("\n"))
        }
    }

    impl Backend for Sshd {
        fn pane(&self, _: &Peer) -> PaneFound {
            PaneFound::Nowhere
        }

        fn route(&self, _: &[String]) -> Option<KabloHost> {
            None
        }

        fn master(&self, _: &KabloHost) -> Result<Option<Vec<Vec<u8>>>, Refusal> {
            Ok(None)
        }

        fn master_made(&self, _: &KabloHost, _: u8) -> Result<(), Refusal> {
            Ok(())
        }

        fn install(&self, _: &KabloHost, _: &[SessionId]) -> Result<Installed, Refusal> {
            Ok(Installed {
                target: kablo_proto::install::Target::LinuxAarch64,
                version: self.version.clone(),
                path: kablo_proto::install::install_path(&self.version)
                    .map_err(|_| Refusal::plain())?,
                fresh: false,
                census: None,
            })
        }

        fn version(&self) -> Option<String> {
            Some(self.version.clone())
        }

        fn carry(&self, _: &KabloHost, installed: &Installed) -> io::Result<Carried> {
            let mut command = self.command();
            command.arg(format!("\"$HOME/{}\" attach", installed.path));
            start(command)
        }

        fn serving(&self, streams: crate::kablo::service::Streams) {
            let _ = self.streams.set(streams);
        }

        fn command(
            &self,
            server: &KabloHost,
            command: kablo_proto::v1::stream::Command,
            _: Ask,
            wait: Duration,
        ) -> Result<crate::kablo::remote::RemoteCommand, String> {
            self.streams
                .get()
                .ok_or_else(|| "the service is not running".to_owned())?
                .command(&server.key, command, wait)
        }

        fn reach(
            &self,
            args: &[String],
            _: Ask,
            _: &dyn Fn(&str) -> Vec<SessionId>,
        ) -> Result<crate::kablo::service::Reached, String> {
            match args.first().map(String::as_str) {
                Some("prod") => Ok(crate::kablo::service::Reached {
                    server: super::host(),
                    level: CommandLevel::Full,
                }),
                other => Err(format!("{other:?} is not a server")),
            }
        }
    }

    /// The commands a person's `bateri` is, over a real sshd with a login shell of its own: the
    /// words arrive whole, the command runs with what the login shell sets, one that is not set up
    /// says so, and it ends on the server when the conversation does.
    ///
    /// By hand: start the container of kablo's `tests/e2e` (`docker run -d --rm -p 127.0.0.1::22
    /// kablo-e2e`), put a key of the trial's own in `/home/tester/.ssh/authorized_keys`, and name
    /// the port and the private key in `BT_SSHD_PORT` and `BT_SSHD_KEY`; it uses nothing else of
    /// the person's ssh.
    #[test]
    #[ignore = "needs a real sshd: BT_SSHD_PORT and BT_SSHD_KEY name the container of kablo's tests/e2e"]
    fn a_relayed_command_runs_over_a_real_sshd_under_the_login_shell_and_ends_with_the_conversation()
     {
        let (Some(port), Some(key)) = (
            std::env::var_os("BT_SSHD_PORT"),
            std::env::var_os("BT_SSHD_KEY"),
        ) else {
            eprintln!("SKIPPED: BT_SSHD_PORT and BT_SSHD_KEY are not set");
            return;
        };
        let Some(bundle) = release() else {
            eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
            return;
        };
        let version = bundle.version().to_owned();
        let mut ssh: Vec<String> = [
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "ConnectTimeout=5",
            "-p",
        ]
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
        ssh.push(port.to_string_lossy().into_owned());
        ssh.push("-i".to_owned());
        ssh.push(key.to_string_lossy().into_owned());
        ssh.push("tester@127.0.0.1".to_owned());
        let sshd = Arc::new(Sshd {
            ssh,
            version: version.clone(),
            streams: Default::default(),
        });
        let path = kablo_proto::install::install_path(&version).expect("a path");
        // kablo for the server, and the files of a server bateri has set up: the writer's own.
        let (status, said) = sshd.run("uname -m", &[]);
        assert_eq!(status, Some(0), "the server's machine");
        let target = match said.trim() {
            "aarch64" | "arm64" => kablo_proto::install::Target::LinuxAarch64,
            "x86_64" => kablo_proto::install::Target::LinuxX86_64,
            other => panic!("a server of {other}: no kablo for it"),
        };
        let artifact = bundle.artifact(target).expect("a kablo for the server");
        let (status, _) = sshd.run(
            &format!(
                "mkdir -p \"$(dirname \"$HOME/{path}\")\" && cat > \"$HOME/{path}.new\" && chmod 755 \"$HOME/{path}.new\" && mv -f \"$HOME/{path}.new\" \"$HOME/{path}\""
            ),
            &std::fs::read(&artifact.path).expect("the binary"),
        );
        assert_eq!(status, Some(0), "kablo put on the server");
        let (status, _) = sshd.run("sh", crate::ssh_wrap::files_script(Some(&path)).as_bytes());
        assert_eq!(status, Some(0), "the files of the server");

        let ground = Ground::new("sshd");
        let service_dir = ground.root.join("svc");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&service_dir)
            .expect("the service's directory");
        let ledger = Arc::new(Ledger::memory());
        let service =
            Service::start(&service_dir, sshd.clone(), Arc::clone(&ledger)).expect("a service");
        // A terminal on the server keeps the connection up.
        let options = plain_options("sleep 600", &ground.home);
        let (mut spec, size) = new_session(&options.child_launch(), 1000);
        spec.argv = ["/bin/sleep", "600"]
            .iter()
            .map(|arg| arg.as_bytes().to_vec())
            .collect();
        // What is a path of this Mac is none on the server.
        spec.cwd = Some(b"/tmp".to_vec());
        spec.env.retain(|(name, _)| name != b"PWD");
        spec.env.push((b"PATH".to_vec(), b"/usr/bin:/bin".to_vec()));
        let pane = options.pane_uuid.clone().expect("a pane");
        let _terminal = service
            .open_local_wait(&pane, spec, size, Duration::from_secs(60))
            .expect("a terminal on the server");
        let served = |relay: &Relay, gone: &Gone| {
            serve(
                Some(service.backend()),
                Ask::Never,
                CommandLevel::Own,
                &|_| Vec::new(),
                relay,
                gone,
            )
        };

        // The words arrive whole through sshd, the user's login shell and kablo's own command.
        let word = "a b'c\"d$HOME`x`\\z\nand a line";
        let said = relayed(served(&relay("prod", &[word]), &Gone::new()));
        assert_eq!(said.status, 64, "{said:?}");
        let lines: Vec<&String> = said
            .stderr
            .iter()
            .filter(|line| !line.contains("noise from .bashrc"))
            .collect();
        assert_eq!(
            lines[..2],
            ["bateri: no command 'a b'c\"d$HOME`x`\\z", "and a line'"],
            "{said:?}"
        );

        // The command runs under the login shell of the person: `bash -lc`, `/etc/profile`.
        let (status, _) = sshd.run(
            "cat > \"$HOME/.local/share/bateri/shell/bin/bateri\" && chmod 755 \"$HOME/.local/share/bateri/shell/bin/bateri\"",
            b"#!/bin/sh\necho \"$SHELL\"\necho \"$PATH\"\n",
        );
        assert_eq!(status, Some(0));
        let said = relayed(served(&relay("prod", &["capture", "p9"]), &Gone::new()));
        let out: Vec<&str> = said
            .stdout
            .lines()
            .filter(|l| !l.contains("noise"))
            .collect();
        assert_eq!(out.first(), Some(&"/bin/bash"), "{said:?}");
        assert!(
            out.get(1)
                .is_some_and(|path| path.contains("/usr/local/games")),
            "the PATH a login shell sets: {said:?}"
        );

        // A server bateri has not set up says so.
        let (status, _) = sshd.run("rm -rf \"$HOME/.local/share/bateri\"", b"");
        assert_eq!(status, Some(0));
        let said = relayed(served(&relay("prod", &["capture", "p9"]), &Gone::new()));
        assert_eq!(said.status, 127, "{said:?}");
        assert!(
            said.stderr.iter().any(|line| line
                == "bateri: bateri is not set up on prod: open a terminal on it in bateri first"),
            "{said:?}"
        );

        // `bateri wait` ended by a `^C`: the conversation is over, and so is the command.
        let (status, _) = sshd.run(
            "mkdir -p \"$HOME/.local/share/bateri/shell/bin\" && cat > \"$HOME/.local/share/bateri/shell/bin/bateri\" && chmod 755 \"$HOME/.local/share/bateri/shell/bin/bateri\"",
            b"#!/bin/sh\necho $$ > \"$HOME/relay.pid\"\nexec sleep 600\n",
        );
        assert_eq!(status, Some(0));
        let gone = Gone::new();
        let waiting = {
            let (backend, gone) = (service.backend(), gone.clone());
            thread::spawn(move || {
                serve(
                    Some(backend),
                    Ask::Never,
                    CommandLevel::Own,
                    &|_| Vec::new(),
                    &relay("prod", &["wait", "p9"]),
                    &gone,
                )
            })
        };
        let mut pid = String::new();
        let started = Instant::now();
        while pid.is_empty() && started.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(100));
            pid = sshd
                .run("cat \"$HOME/relay.pid\" 2>/dev/null", b"")
                .1
                .trim()
                .to_owned();
        }
        assert!(!pid.is_empty(), "the command did not start");
        let there = |pid: &str| {
            sshd.run(&format!("kill -0 {pid} && echo yes"), b"")
                .1
                .trim()
                == "yes"
        };
        assert!(there(&pid), "the command is not running on the server");
        gone.end();
        let _ = waiting.join().expect("the relay ended");
        let ended = Instant::now();
        while there(&pid) && ended.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(200));
        }
        assert!(!there(&pid), "the command is still running on the server");
        service.end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
        service.stop();
    }
}

/// A relay that crashes leaves nothing to the one the warden starts, and the marks of a command
/// that started long ago went out of the ring with its first bytes: the terminal comes back with
/// nothing that says a command runs, and the pane reads as a shell at its prompt. What holds the
/// terminal says otherwise, and the pane's owner tells the session so.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_browsers_request_over_a_real_kablo_reaches_the_servers_loopback() {
    use crate::browser::profile::ProfileKey;
    use crate::browser::proxy::Proxy;
    use crate::browser::route::{Routes, Through, prove};
    use crate::kablo::served::Served;
    let Some(here) = Here::new("browser") else {
        return;
    };
    let served = Served::new(here.service.backend(), super::host());
    // What is on the far machine's loopback: a dev server, the program's listener of the proof
    // (which gives its token to one connection), and an echo for a tunnel.
    let bind = || std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a listener");
    let (dev, proof, echo) = (bind(), bind(), bind());
    let (dev_port, proof_port, echo_port) = (
        dev.local_addr().expect("an address").port(),
        proof.local_addr().expect("an address").port(),
        echo.local_addr().expect("an address").port(),
    );
    thread::spawn(move || {
        for connection in dev.incoming().flatten() {
            thread::spawn(move || {
                let mut connection = connection;
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && connection.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                // What the dev server reads is a request in origin form, with no identity.
                let ok = head.starts_with("GET /app HTTP/1.1\r\n")
                    && !head.to_lowercase().contains("proxy-");
                let body = if ok {
                    "from the far loopback"
                } else {
                    "the head was wrong"
                };
                let _ = write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    thread::spawn(move || {
        if let Ok((mut connection, _)) = proof.accept() {
            let _ = connection.write_all(b"0123456789abcdef0123456789abcdef");
        }
    });
    thread::spawn(move || {
        for connection in echo.incoming().flatten() {
            thread::spawn(move || {
                let mut connection = connection;
                let mut again = connection.try_clone().expect("a clone");
                let _ = std::io::copy(&mut connection, &mut again);
            });
        }
    });

    // The way is shown, then used by the proxy for the profile of the machine.
    let way = Arc::new(Through(served));
    prove(
        &*way,
        proof_port,
        "0123456789abcdef0123456789abcdef",
        Duration::from_secs(20),
    )
    .expect("kablo's connection ends at the loopback of the server");
    let routes = Routes::new();
    routes.set("far", way);
    let proxy = Proxy::bind(routes).expect("a proxy");
    proxy.allow(
        "user",
        "secret",
        &ProfileKey::new("far", "app", None).expect("a key"),
    );
    let credentials = "Proxy-Authorization: Basic dXNlcjpzZWNyZXQ=\r\n";

    let mut client = std::net::TcpStream::connect(("127.0.0.1", proxy.port())).expect("the proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("a timeout");
    write!(
        client,
        "GET http://127.0.0.1:{dev_port}/app HTTP/1.1\r\nHost: 127.0.0.1:{dev_port}\r\n{credentials}\r\n"
    )
    .expect("a request");
    let mut answer = vec![0u8; 0];
    let mut byte = [0u8; 1];
    while !answer.ends_with(b"from the far loopback") {
        assert!(
            client.read(&mut byte).expect("an answer") == 1,
            "{}",
            String::from_utf8_lossy(&answer)
        );
        answer.push(byte[0]);
    }
    assert!(String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 200 OK"));

    let mut tunnel = std::net::TcpStream::connect(("127.0.0.1", proxy.port())).expect("the proxy");
    tunnel
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("a timeout");
    write!(
        tunnel,
        "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n{credentials}\r\n"
    )
    .expect("a connect");
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(tunnel.read(&mut byte).expect("a head") == 1);
        head.push(byte[0]);
    }
    assert!(String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200 "));
    tunnel.write_all(b"ping").expect("a write");
    let mut pong = [0u8; 4];
    tunnel.read_exact(&mut pong).expect("an echo");
    assert_eq!(&pong, b"ping");
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_whose_marks_went_with_its_relay_is_a_command_once_the_owner_says_so() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("mark");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo =
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), bundle.version())
            .expect("a path");
    let backend = Arc::new(RealMac {
        bundle,
        home: ground.home.clone(),
        sockets: ground.sockets.clone(),
        streams: Default::default(),
        stand_in: Default::default(),
    });
    let ledger = Arc::new(Ledger::memory());
    // A command starts, and prints more than the ring holds.
    let script = "printf '\\033]133;A;bt_block=1\\007\\033]133;C\\007'; \
         head -c 9000000 /dev/zero | tr '\\0' 'x'; printf '\\nALIVE\\n'; exec sleep 300";

    let service = Service::start(&service_dir, backend.clone(), ledger.clone()).expect("a service");
    let options = plain_options(script, &ground.home);
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let pane = options.pane_uuid.clone().expect("a pane");
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("a terminal of this computer");
    let id = ledger.terminals_of(ACCOUNT).remove(0);
    ground.kept = Some(PathBuf::from(kablo));
    ground.made.push(id.clone());
    let session = bt_core::Session::streamed(
        options,
        Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
        stream,
    )
    .expect("a session over the stream");
    waits_for_within(60, "the program's output", || shows(&session, "ALIVE"));
    assert!(session.running_command().is_some(), "its marks say so");
    drop(session);
    service.stop();

    // The relay crashes, and the warden starts another.
    let relays = || {
        let found = Command::new("pgrep")
            .args(["-f", &format!("relay --id {id}$")])
            .output()
            .expect("pgrep");
        String::from_utf8_lossy(&found.stdout)
            .lines()
            .filter_map(|pid| pid.trim().parse::<i32>().ok())
            .collect::<Vec<i32>>()
    };
    let crashed = relays();
    assert_eq!(crashed.len(), 1, "one relay: {crashed:?}");
    // SAFETY: the relay of a terminal this test made, found by that terminal's name.
    assert_eq!(unsafe { libc::kill(crashed[0], libc::SIGKILL) }, 0);
    waits_for("the warden to start another relay", || {
        let now = relays();
        now.len() == 1 && now != crashed
    });

    let service = Service::start(&service_dir, backend, ledger).expect("a second service");
    let options = plain_options(script, &ground.home);
    let (spec, size) = new_session(&options.child_launch(), 1000);
    let stream = service
        .open_local_wait(&pane, spec, size, Duration::from_secs(30))
        .expect("its terminal");
    let session = bt_core::Session::streamed(
        options,
        Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
        stream,
    )
    .expect("a session over the stream");
    session.set_shell_name(Some("zsh".to_owned()));
    waits_for("the past read", || !session.replaying());
    assert_eq!(
        session.running_command(),
        None,
        "no mark says a command runs"
    );
    assert_eq!(session.pane_title().whole(), "zsh");

    assert!(session.note_program_in_front(Some("/work/api".to_owned())));
    assert!(session.running_command().is_some());
    assert_eq!(session.pane_title().whole(), "api");
    drop(session);
    service.stop();
}

// ─── programs over a real kablo ──────────────────────────────────────────

mod packages {
    use super::*;
    use crate::agent::LOCAL_SERVER;
    use crate::agent::message::{Failure as Said, Kind, Reply, Request};
    use crate::agent::relay;
    use crate::apps::package::Who;
    use crate::apps::upload::{Through, WAIT};
    use crate::apps::{Answerer, Config, Curl, Watches};
    use crate::kablo::served::Served;
    use crate::kablo::service::{Gone, Letter};
    use crate::ssh_route::Ask;
    use bt_core::pencere::Digest;
    use ed25519_dalek::{Signer, SigningKey};
    use std::sync::OnceLock;

    fn base64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// A release of `demo` signed with an invented key, below `dir`, as the files a `file:` source
    /// is: its address and the key it is signed with.
    fn publish(dir: &Path, version: &str) -> (String, String) {
        let key = SigningKey::from_bytes(&[3; 32]);
        let target = crate::apps::this_target().expect("a target");
        std::fs::create_dir_all(dir).expect("a folder");
        let body = format!("#!/bin/sh\necho demo-ran {version}\n");
        let program = dir.join(format!("demo-{version}"));
        std::fs::write(&program, &body).expect("a program");
        let sum = Digest::of(body.as_bytes()).to_string();
        let public = format!("ed25519:{}", base64(key.verifying_key().as_bytes()));
        let json = format!(
            r#"{{"name":"demo","version":"{version}","protocol":[1],"views":[{{"kind":"lua","versions":["0.1"]}}],"key":"{public}","files":{{"{target}":{{"url":"file://{}","sha256":"{sum}"}}}},"previous":[]}}"#,
            program.display()
        );
        let manifest = dir.join("app.json");
        std::fs::write(&manifest, &json).expect("an app.json");
        let signature = format!(
            "ed25519:{}\n",
            base64(&key.sign(json.as_bytes()).to_bytes())
        );
        std::fs::write(dir.join("app.json.sig"), signature).expect("a signature");
        (format!("file://{}", manifest.display()), public)
    }

    /// `bateri` with `words`, run on this computer's account over the real kablo.
    fn bateri(served: &Served, words: &[&str]) -> crate::agent::message::Relayed {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        relay::run_for(
            served,
            LOCAL_SERVER,
            &words,
            &Gone::new(),
            Duration::from_secs(60),
        )
        .expect("the command ran")
    }

    fn runs(home: &Path) -> String {
        let output = Command::new(home.join(".local/share/bateri/apps/bin/demo"))
            .output()
            .expect("the program runs");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_real_kablo_installs_and_updates_a_program_by_asking_the_app_that_answers_over_the_mail() {
        let answerer = Arc::new(
            crate::apps::Config::for_this_machine(
                TempRoot::new("packages-app-folder").0.join("apps"),
            )
            .map(|config: Config| Answerer::new(config, Arc::new(Curl)))
            .expect("a target"),
        );
        let served: Arc<OnceLock<Served>> = Arc::default();
        // The app's side of the mail: what `kablo bateri package …` says is answered as the app
        // does, for this computer's own account, and a file is written over the real connection.
        let mailer: Arc<dyn Fn(Letter) + Send + Sync> = {
            let (answerer, served) = (Arc::clone(&answerer), Arc::clone(&served));
            Arc::new(move |letter: Letter| {
                let (answerer, served) = (Arc::clone(&answerer), Arc::clone(&served));
                thread::spawn(move || {
                    let text = String::from_utf8_lossy(&letter.bytes).into_owned();
                    let who = Who {
                        account: letter.account.clone(),
                        host: letter.host.clone(),
                        local: super::is_account(&letter.account),
                    };
                    let reply = match (Request::parse(&text), served.get()) {
                        (Ok(Request::Package(package)), Some(served)) => answerer.answer(
                            &who,
                            package,
                            &Through {
                                served: served.clone(),
                                wait: WAIT,
                            },
                        ),
                        (Ok(other), _) => Reply::Failed(Said::new(
                            Kind::Failed,
                            format!("not for here: {other:?}"),
                        )),
                        (Err(failure), _) => Reply::Failed(failure),
                    };
                    letter.answer(reply.encode().into_bytes());
                });
            })
        };
        let Some(here) = Here::mailing("packages", mailer) else {
            return;
        };
        let _ = served.set(here.served());
        let home = here.ground.home.clone();
        ensure_here(
            &LocalChannel::new(home.clone()),
            &release().expect("a release"),
            true,
        )
        .expect("kablo and its command");
        let dir = here.ground.root.join("source");
        let (source, key) = publish(&dir, "1.0.0");
        let served = here.served();

        // Nothing is on the machine; a key nobody approved is not taken without being asked, and
        // there is no one to ask here.
        let said = bateri(&served, &["package", "install", &source]);
        assert_eq!(said.status, 77, "{said:?}");
        assert!(!home.join(".local/share/bateri/apps/bin/demo").exists());

        // Approved by name, it is asked for, judged, fetched over the connection and put in use.
        let said = bateri(&served, &["package", "install", &source, "--trust", &key]);
        assert_eq!(said.status, 0, "{said:?}");
        assert_eq!(runs(&home), "demo-ran 1.0.0");
        let listed = bateri(&served, &["package", "list"]);
        assert!(listed.stdout.contains("demo"), "{listed:?}");
        assert!(listed.stdout.contains("1.0.0"), "{listed:?}");
        // Asked again, nothing is brought.
        let said = bateri(&served, &["package", "install", &source]);
        assert_eq!(said.status, 0, "{said:?}");

        // A watch tells the app what the machine has, and a newer release is taken when Check Now
        // has it ask at once.
        let watches = Arc::new(Watches::new());
        let backend = here.service.backend();
        {
            let watches = Arc::clone(&watches);
            thread::spawn(move || {
                watches.keep(ACCOUNT, &|| {
                    let words = ["package".to_owned(), "watch".to_owned()];
                    backend.command(
                        &super::host(),
                        relay::start(true, "", &words),
                        Ask::Never,
                        WAIT,
                    )
                });
            });
        }
        waits_for("the machine's state", || {
            answerer
                .machine(ACCOUNT)
                .is_some_and(|machine| machine.installed == ["demo"])
        });
        publish(&dir, "1.1.0");
        answerer.forget();
        waits_for("the watch to be endable", || watches.ask_now() >= 1);
        waits_for("the newer release", || runs(&home) == "demo-ran 1.1.0");
    }
}

/// `bateri config` over the real kablo: the words reach the app as they were typed, the app runs
/// them on its settings, and the terminal prints what it answers with its status.
mod config {
    use super::*;
    use crate::agent::LOCAL_SERVER;
    use crate::agent::message::{Failure as Said, Kind, Relayed, Reply, Request};
    use crate::agent::relay;
    use crate::config_command;
    use crate::kablo::service::{Gone, Letter};

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_real_kablo_hands_bateri_config_to_the_app_and_prints_its_answer() {
        let settings = TempRoot::new("config-settings");
        let root = settings.0.clone();
        // The app's side of the mail: a `config` of this computer's account runs on the
        // settings, as the app runs it.
        let mailer: Arc<dyn Fn(Letter) + Send + Sync> = Arc::new(move |letter: Letter| {
            let text = String::from_utf8_lossy(&letter.bytes).into_owned();
            let reply = match Request::parse(&text) {
                Ok(Request::Config(words)) if super::is_account(&letter.account) => {
                    let ran = config_command::run(&root, &words);
                    Reply::Relayed(Relayed::of(ran.status, &ran.stderr, &ran.stdout))
                }
                Ok(other) => Reply::Failed(Said::new(Kind::Failed, format!("not here: {other:?}"))),
                Err(failure) => Reply::Failed(failure),
            };
            letter.answer(reply.encode().into_bytes());
        });
        let Some(here) = Here::mailing("config", mailer) else {
            return;
        };
        ensure_here(
            &LocalChannel::new(here.ground.home.clone()),
            &release().expect("a release"),
            true,
        )
        .expect("kablo and its command");
        let served = here.served();
        let bateri = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            relay::run_for(
                &served,
                LOCAL_SERVER,
                &words,
                &Gone::new(),
                Duration::from_secs(60),
            )
            .expect("the command ran")
        };

        let said = bateri(&["config", "set", "font.family", "Kode Mono"]);
        assert_eq!(said.status, 0, "{said:?}");
        assert_eq!(said.stdout, "font.family = \"Kode Mono\"  (was not set)\n");
        assert_eq!(bateri(&["config", "get", "family"]).stdout, "Kode Mono\n");
        let refused = bateri(&["config", "set", "split_style", "dots"]);
        assert_eq!(refused.status, 64, "{refused:?}");
        assert!(
            refused
                .stderr
                .iter()
                .any(|line| line.contains("split_style")),
            "{refused:?}"
        );
        assert_eq!(
            bateri(&["config", "set", "commands.level", "full"]).status,
            77
        );
        let file =
            std::fs::read_to_string(settings.0.join(crate::settings::FILE_NAME)).expect("the file");
        assert!(file.contains("family = \"Kode Mono\""), "{file}");
        assert!(file.contains("split_style = \"cards\""), "{file}");
    }
}

/// The report `agents/claude/resume` makes is one kablo's own validator takes: run in a
/// terminal of a real kablo, with the token it gave, for a process of that terminal.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_real_kablo_takes_the_report_of_the_claude_hook() {
    let Some(bundle) = release() else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("resume-hook");
    let channel = LocalChannel::new(ground.home.clone());
    let installed = match ensure_here(&channel, &bundle, true) {
        Ok(installed) => installed,
        Err(Failure::Impossible(why)) => {
            eprintln!("SKIPPED: this machine is not one kablo is built for: {why:?}");
            return;
        }
        Err(other) => panic!("kablo was not installed: {other:?}"),
    };
    ground.kept = Some(ground.home.join(&installed.path));
    let script = ground
        .home
        .join(".local/share/bateri/shell/agents/claude/resume");
    std::fs::create_dir_all(script.parent().expect("a folder")).expect("the folder");
    std::fs::write(&script, crate::ssh_wrap::RESUME_SCRIPT).expect("the script");

    let id = SessionId::new("t1").expect("an id");
    ground.made.push(id.clone());
    let mut wire = Wire::open(ground.bridge(&installed, None));
    wire.until("the link", |w| w.has(|e| matches!(e, Event::Linked)));
    let mut spec = NewSession::default();
    // The shell says who it is, as the wrapper does, and becomes another program: the name the
    // terminal says is the one that process has by then.
    spec.argv = vec![
        b"/bin/sh".to_vec(),
        b"-c".to_vec(),
        br#"t=$(tty); printf '{"session_id":"0f8b2c1e-1234-4abc-9def-0123456789ab"}' |
            BATERI_CLAUDE_PID=$$ BATERI_CLAUDE_TTY=$t \
            sh "$HOME/.local/share/bateri/shell/agents/claude/resume"
            echo reported; exec sleep 120"#
            .to_vec(),
    ];
    // A terminal's environment starts from the account's, whatever the bridge's home is.
    spec.env.push((
        b"HOME".to_vec(),
        ground.home.as_os_str().as_encoded_bytes().to_vec(),
    ));
    wire.client
        .new_terminal(id.clone(), spec, Attach::new(SIZE))
        .expect("a request");
    wire.until("the report", |w| w.says("reported"));
    // Only a terminal that is kept says what comes back with it.
    wire.client.keep(&id, NewSession::default());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        wire.pump(Duration::from_millis(50));
        let (code, listed) = ground.run(&installed, &["list", "--json"]);
        assert_eq!(code, Some(0), "{listed}");
        if listed.contains(r#""resume":"sleep""#) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the report was not taken: {listed} {}",
            String::from_utf8_lossy(&wire.text)
        );
    }
}

// ─── a program that said how to come back ────────────────────────────────

/// A program that reports how it is to be brought back (OSC 7577), as one that speaks the
/// protocol does, and waits in front of the terminal. Run again, it writes to its last word
/// where it was started and the word before.
const REPORTER: &str = r#"#!/bin/sh
encoded() { printf %s "$1" | base64 | tr -d '\n'; }
if [ "${1-}" = again ]; then
    printf 'cwd=%s\nword=%s\n' "$PWD" "$2" >"$3"
    echo back
    exec sleep 120
fi
body="pid=$$:time=$(date +%s):argv=$(encoded sh),$(encoded "$0"),$(encoded again)"
body=$body,$(encoded 'a b; $(x)'),$(encoded "$1")
mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | shasum -a 256)
printf '\033]7577;%s:mac=%s\033\\' "$body" "${mac%% *}"
echo reported
exec sleep 120
"#;

/// Whether the terminal `id` of the ground's kablo says it comes back with a program.
fn comes_back(ground: &Ground, kablo: &Path, id: &SessionId) -> bool {
    let output = Command::new(kablo)
        .args(["list", "--json"])
        .env(sockdir_variable(), &ground.sockets)
        .stdin(Stdio::null())
        .output()
        .expect("kablo");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.contains(id.as_str()) && line.contains(r#""resume":""#))
}

/// The Mac restarts with a program in a shell and one in a pane of its own, both of which said
/// how to come back: the shell runs the first again as a command of its own, kablo starts the
/// second in its terminal, and both in the folder they were in.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_program_that_said_how_to_come_back_is_back_after_the_machine_restarts() {
    use bt_core::{RecordState, ShellPhase};

    let (Some(first), Some(second)) = (release(), release()) else {
        eprintln!("SKIPPED: there is no kablo release to run (../kablo/dist or KABLO_DIST)");
        return;
    };
    let mut ground = Ground::new("resume");
    let service_dir = ground.root.join("svc");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&service_dir)
        .expect("the service's directory");
    let kablo = PathBuf::from(
        kablo_proto::install::install_path_in(&ground.home.to_string_lossy(), first.version())
            .expect("a path"),
    );
    let wrapper = ground.root.join("wrapper");
    std::fs::create_dir(&wrapper).expect("the wrapper");
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/shell/zsh");
    for entry in std::fs::read_dir(assets).expect("the wrapper's files") {
        let entry = entry.expect("a file");
        std::fs::copy(entry.path(), wrapper.join(entry.file_name())).expect("copied");
    }
    let work = std::fs::canonicalize(&ground.root)
        .expect("the ground")
        .join("work");
    std::fs::create_dir(&work).expect("the folder");
    let reporter = work.join("reporter");
    std::fs::write(&reporter, REPORTER).expect("the program");
    let (in_the_shell, in_its_own) = (ground.root.join("shell"), ground.root.join("own"));

    let ledger = Arc::new(Ledger::memory());
    let home = ground.home.clone();
    let sockets = ground.sockets.clone();
    let service = |bundle: Bundle| {
        let backend = RealMac {
            bundle,
            home: home.clone(),
            sockets: sockets.clone(),
            streams: Default::default(),
            stand_in: Default::default(),
        };
        Service::start(&service_dir, Arc::new(backend), Arc::clone(&ledger)).expect("a service")
    };
    let options = |argv: &[&str]| {
        let mut options = bt_core::SessionOptions {
            command: Some((
                argv[0].to_owned(),
                argv[1..].iter().map(|word| (*word).to_owned()).collect(),
            )),
            dock: true,
            shell_marks: true,
            ..plain_options("", &home)
        };
        options.terminal.scrollback = 1000;
        for (name, value) in [("HOME", &home), ("ZDOTDIR", &wrapper)] {
            options
                .env
                .insert(name.to_owned(), value.to_str().expect("text").to_owned());
        }
        options
    };
    let attach = |options: bt_core::SessionOptions, stream: bt_core::Stream| {
        bt_core::Session::streamed(
            options,
            Arc::new(Ends::default()) as Arc<dyn bt_core::Wake>,
            stream,
        )
        .expect("a session over the stream")
    };
    // A pane that shows a shell, and one whose program is `REPORTER` itself.
    let shell_pane = plain_options("", &home).pane_uuid.expect("a pane");
    let program_pane =
        bt_core::PaneUuid::parse("7C3A4F5E-6D7C-4B9A-8FB1-C7D6E5F4A312").expect("a second pane");
    let open = |service: &Service| {
        let shell = options(&["/bin/zsh", "-l", "-i"]);
        let (mut spec, size) = new_session(&shell.child_launch(), 1000);
        spec.takes_resume = true;
        let stream = service
            .open_local_kept_wait(&shell_pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        let shell = attach(shell, stream);
        let mut program = options(&[
            "/bin/sh",
            reporter.to_str().expect("text"),
            in_its_own.to_str().expect("text"),
        ]);
        program.pane_uuid = Some(program_pane.clone());
        let (mut spec, size) = new_session(&program.child_launch(), 1000);
        crate::open_with::ask_for_program(&mut spec);
        let stream = service
            .open_local_program_wait(&program_pane, spec, size, Duration::from_secs(30))
            .expect("a terminal of this Mac");
        (shell, attach(program, stream))
    };

    let first_service = service(first);
    let (shell, program) = open(&first_service);
    let shell_id = ledger
        .local_terminal_of(&shell_pane)
        .expect("the shell's terminal");
    let program_id = ledger
        .local_terminal_of(&program_pane)
        .expect("the program's terminal");
    ground.kept = Some(kablo.clone());
    ground.made.push(shell_id.clone());
    ground.made.push(program_id.clone());
    waits_for("the first prompt", || {
        shell
            .shell_state()
            .is_some_and(|state| state.phase == ShellPhase::Input)
    });
    shell.write(
        format!(
            "cd {} && sh {} {}\r",
            work.display(),
            reporter.display(),
            in_the_shell.display()
        )
        .as_bytes(),
    );
    waits_for("the shell's program to report", || {
        shows(&shell, "reported") && comes_back(&ground, &kablo, &shell_id)
    });
    waits_for("the pane's program to report", || {
        shows(&program, "reported") && comes_back(&ground, &kablo, &program_id)
    });
    drop((shell, program));
    first_service.stop();
    ground.switch_off();
    assert!(!in_the_shell.exists() && !in_its_own.exists());

    let second_service = service(second);
    let (shell, program) = open(&second_service);
    let said = |file: &Path| std::fs::read_to_string(file).unwrap_or_default();
    let in_work = format!("cwd={}\nword=a b; $(x)\n", work.display());
    waits_for("the shell to run its program again", || {
        said(&in_the_shell) == in_work
    });
    waits_for("the pane's program started again", || {
        said(&in_its_own).ends_with("word=a b; $(x)\n")
    });
    waits_for("the line that says so", || {
        shows(&shell, "resuming reporter") && shows(&shell, "back")
    });
    assert!(
        shell
            .command_records()
            .iter()
            .any(|record| record.text.contains("resum")
                && matches!(record.state, RecordState::Running(_))),
        "{:?}",
        shell.command_records()
    );
    // ⌃C is the program's, and the shell is the person's again.
    shell.write(b"\x03");
    shell.write(b"echo one-$((6*7))\r");
    waits_for("the shell after it", || shows(&shell, "one-42"));
    drop((shell, program));
    second_service.stop();
}
