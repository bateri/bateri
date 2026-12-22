//! The service against holders that are the real `ssh-hold` pipe (on pipes, in
//! threads) and a server that is the fake bridge, over a unix socket in a
//! directory of the test's.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::thread::JoinHandle;

use bt_core::{PtyOps, PtySize, Stream};
use kablo_proto::SessionId;
use kablo_proto::v1::{Exit, stream};

use super::*;
use crate::hold::wire::Target;
use crate::hold::{Config, Outcome, run};
use crate::kablo::fake::{Activity, Age, Bridge};
use crate::kablo::install::Installed;
use crate::program::identity::{Agent, Kind};

/// A private directory with a path short enough for a socket.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(format!("/tmp/bt-svc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .expect("a private directory");
    dir
}

fn until(message: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("{message}");
}

/// The names of terminals, joined by commas.
/// A whole look at a server whose terminals are `names`, all running the version of the package.
fn census_of(names: &[&str]) -> crate::kablo::census::Census {
    crate::kablo::census::Census {
        dirs: Vec::new(),
        terminals: names
            .iter()
            .map(|name| crate::kablo::census::Terminal {
                id: SessionId::new(name).expect("an id"),
                running: true,
                clients: 0,
                version: "0.2.0".into(),
                warden_version: "0.2.0".into(),
            })
            .collect(),
    }
}

fn names(ids: &[SessionId]) -> String {
    ids.iter()
        .map(SessionId::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

fn host(key: &str) -> KabloHost {
    KabloHost {
        host: "rasp".into(),
        port: None,
        argv: vec!["ssh".into(), "rasp".into()],
        config: String::new(),
        key: key.into(),
    }
}

/// The world around the service, as a test sets it.
struct Fake {
    bridge: Arc<Mutex<Bridge>>,
    /// The kablo of this Mac as a world of its own, when a test has both this Mac's terminals
    /// and a server's (one bridge cannot be two machines' connections at once); without it,
    /// every account rides [`Fake::bridge`].
    mac: std::sync::OnceLock<Arc<Mutex<Bridge>>>,
    /// What was asked, in order.
    log: Mutex<Vec<String>>,
    /// The terminals the install and the renewal were told were the ledger's, in order
    /// (`install:t1,t2`).
    lives: Mutex<Vec<String>>,
    /// The install is refused ([`Refusal::plain`]): no kablo can be put there now.
    install_refuses: AtomicBool,
    /// How long the install takes, in milliseconds: a machine too busy to answer at once.
    install_millis: AtomicU64,
    /// How long writing the files takes, in milliseconds, and how many writes are in it at once
    /// now and at the most.
    files_millis: AtomicU64,
    at_once: AtomicU32,
    most_at_once: AtomicU32,
    pane: AtomicBool,
    /// What the pane lookup says of the pane when there is one.
    info: Mutex<PaneInfo>,
    /// The application is still building its first windows: the pane lookup is not answered
    /// until it is done, as the main queue answers nothing before ([`Fake::windows_built`]).
    building: AtomicBool,
    /// A pane of this Mac that waits for its terminal: until its program's pid is known, the
    /// application cannot tell whether a process is in it, and says so ([`PaneFound::Coming`]),
    /// as it does for every process then ([`locate`]).
    found_by: Mutex<Option<bt_core::ChildPid>>,
    kablo: AtomicBool,
    /// The program the master step runs on the pane, if any.
    master: Mutex<Option<Vec<String>>>,
    /// What the permission step says ([`Backend::consent`]); the log has it, and the answer, only
    /// when it is not a plain yes, so that the order of every other test's steps is as it was.
    consent: Mutex<Consent>,
    /// What the look after the login says of a server this Mac believes bateri is on
    /// ([`Backend::confirmed`]).
    confirmed: AtomicBool,
    /// The bytes the install tells its watch of, as `(sent, total)`, before it goes on
    /// ([`Backend::install_watched`]).
    puts: Mutex<Vec<(u64, u64)>>,
    /// While set, the install waits until it is stopped.
    install_holds: AtomicBool,
    fresh: AtomicBool,
    /// The terminals the server says it has, when the look at it is a whole one
    /// ([`Installed::census`]); none, when the look is not.
    listing: Mutex<Option<Vec<&'static str>>>,
    /// The server cannot be renewed now ([`Backend::refresh`] has no answer).
    refresh_fails: AtomicBool,
    /// A renewal that is done mends what kept a bridge from starting ([`Fake::carry_fails_with`]).
    refresh_mends: AtomicBool,
    /// Bridges that fail to start before one does.
    carry_fails: AtomicU32,
    /// The bridges started, each with the flag that ends it.
    carried: Mutex<Vec<Arc<AtomicBool>>>,
    /// The path of the kablo each bridge was asked for, in order (what [`Backend::carry`] was
    /// given, started or not).
    carried_paths: Mutex<Vec<String>>,
    /// While set, no bridge can be started: the network is down (`ConnectionRefused`),
    /// or the server wants a login nobody has saved (`PermissionDenied`).
    carry_error: Mutex<Option<io::ErrorKind>>,
    /// A bridge says what a login file prints and ends before any kablo has spoken.
    carry_noise: AtomicBool,
    /// Why a bridge's stream ends by itself, as its process says.
    eof_cause: Arc<Mutex<Cause>>,
    /// What the panes were told about their connection, in order.
    links: Mutex<Vec<(PaneUuid, PaneLink)>>,
    /// The panes that were told the terminal they show came or went, in order.
    changed: Mutex<Vec<PaneUuid>>,
    /// The panes that were told the program in front of their terminal is another one as far as
    /// an icon tells, in order.
    fronted: Mutex<Vec<PaneUuid>>,
    /// The accounts told their terminals in the background are not what they were, in order.
    background: Mutex<Vec<String>>,
    /// The accounts told their server could be read, with the host, in order.
    reached: Mutex<Vec<(String, String)>>,
    /// The application takes what the programs on a server say to it.
    mail: AtomicBool,
    /// What the programs said, not yet answered.
    letters: Mutex<Vec<Letter>>,
    /// The number the server's counter gives next; 0 is a server that cannot count.
    next_number: AtomicU64,
    /// The settings draw the dock (`[shell] integration = "auto"`).
    dock: AtomicBool,
    completion_list: AtomicBool,
    /// A terminal of this Mac shown again is read from its past ([`Backend::shows_past`]).
    past: AtomicBool,
    /// Who opened what, as the server's records say.
    records: Mutex<Vec<(crate::agent::Terminal, crate::agent::notes::Record)>>,
    /// How long reading the records takes.
    records_take: Mutex<Duration>,
    /// How long the counter of the server takes to answer.
    number_takes: Mutex<Duration>,
    /// The server makes the folder for a program's files ([`Backend::stage_folder`]).
    stages: AtomicBool,
    /// What was asked of the folder, in order: `stage:N` for a step that began when the look for
    /// kablo had been made N times, `ready` for the application told it is made. Apart from
    /// [`Fake::log`], which says what a terminal's start waits for: the folder is not it.
    staged: Mutex<Vec<String>>,
    /// The lines about a pane's wait the service wrote to the log ([`Backend::log_line`]).
    lines: Mutex<Vec<String>>,
    /// How long a wait is before it is told, in milliseconds; 0 is the service's own.
    slow_open_millis: AtomicU64,
    /// What a pane was told the relay kept of its program's records ([`Backend::records_kept`]).
    kept: Mutex<Vec<(PaneUuid, Vec<kablo_proto::v1::StatusRecord>)>>,
    /// The accounts whose known terminals changed, in order ([`Backend::known_changed`]).
    known_told: Mutex<Vec<String>>,
}

impl Fake {
    fn new(bridge: Bridge) -> Arc<Fake> {
        Arc::new(Fake {
            bridge: Arc::new(Mutex::new(bridge)),
            mac: std::sync::OnceLock::new(),
            log: Mutex::new(Vec::new()),
            lives: Mutex::new(Vec::new()),
            install_refuses: AtomicBool::new(false),
            install_millis: AtomicU64::new(0),
            files_millis: AtomicU64::new(0),
            at_once: AtomicU32::new(0),
            most_at_once: AtomicU32::new(0),
            pane: AtomicBool::new(true),
            info: Mutex::new(PaneInfo::default()),
            building: AtomicBool::new(false),
            found_by: Mutex::new(None),
            kablo: AtomicBool::new(true),
            master: Mutex::new(None),
            consent: Mutex::new(Consent::Granted),
            confirmed: AtomicBool::new(true),
            puts: Mutex::new(Vec::new()),
            install_holds: AtomicBool::new(false),
            fresh: AtomicBool::new(false),
            listing: Mutex::new(None),
            refresh_fails: AtomicBool::new(false),
            refresh_mends: AtomicBool::new(false),
            carry_fails: AtomicU32::new(0),
            carry_noise: AtomicBool::new(false),
            carried: Mutex::new(Vec::new()),
            carried_paths: Mutex::new(Vec::new()),
            carry_error: Mutex::new(None),
            eof_cause: Arc::new(Mutex::new(Cause::Dropped)),
            links: Mutex::new(Vec::new()),
            changed: Mutex::new(Vec::new()),
            fronted: Mutex::new(Vec::new()),
            background: Mutex::new(Vec::new()),
            reached: Mutex::new(Vec::new()),
            mail: AtomicBool::new(false),
            letters: Mutex::new(Vec::new()),
            next_number: AtomicU64::new(0),
            dock: AtomicBool::new(true),
            completion_list: AtomicBool::new(true),
            past: AtomicBool::new(true),
            records: Mutex::new(Vec::new()),
            records_take: Mutex::new(Duration::ZERO),
            number_takes: Mutex::new(Duration::ZERO),
            stages: AtomicBool::new(true),
            staged: Mutex::new(Vec::new()),
            lines: Mutex::new(Vec::new()),
            slow_open_millis: AtomicU64::new(0),
            kept: Mutex::new(Vec::new()),
            known_told: Mutex::new(Vec::new()),
        })
    }

    /// The application has built its first windows: the pane lookup is answered from now on.
    fn windows_built(&self) {
        self.building.store(false, Ordering::SeqCst);
    }

    /// The server's counter works and gives `n` next.
    /// What a look at the server says of its terminals ([`Fake::listing`]).
    fn census(&self) -> Option<crate::kablo::census::Census> {
        let listing = self.listing.lock().expect("lock").clone()?;
        Some(census_of(&listing))
    }

    fn counts_from(&self, n: u64) {
        self.next_number.store(n, Ordering::SeqCst);
    }

    /// The network goes (`Some`) or comes back (`None`).
    fn carry_fails_with(&self, kind: Option<io::ErrorKind>) {
        *self.carry_error.lock().expect("lock") = kind;
    }

    fn links(&self) -> Vec<(PaneUuid, PaneLink)> {
        self.links.lock().expect("lock").clone()
    }

    fn changed(&self) -> Vec<PaneUuid> {
        self.changed.lock().expect("lock").clone()
    }

    fn fronted(&self) -> usize {
        self.fronted.lock().expect("lock").len()
    }

    fn kept(&self) -> Vec<(PaneUuid, Vec<kablo_proto::v1::StatusRecord>)> {
        self.kept.lock().expect("lock").clone()
    }

    /// The next letter a program said to the application, once there is one.
    fn letter(&self) -> Letter {
        let mut found = None;
        until("a letter", || {
            let mut letters = self.letters.lock().expect("lock");
            if letters.is_empty() {
                return false;
            }
            found = Some(letters.remove(0));
            true
        });
        found.expect("a letter")
    }

    fn background_told(&self) -> Vec<String> {
        self.background.lock().expect("lock").clone()
    }

    /// The terminals each install and renewal was told were the ledger's.
    fn lives(&self) -> Vec<String> {
        self.lives.lock().expect("lock").clone()
    }

    fn note(&self, what: &str) {
        self.log.lock().expect("lock").push(what.to_owned());
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().expect("lock").clone()
    }

    /// What was asked of the folder for a program's files, in order.
    fn staged(&self) -> Vec<String> {
        self.staged.lock().expect("lock").clone()
    }

    /// The path of the kablo every bridge was asked for, in order.
    fn carried_paths(&self) -> Vec<String> {
        self.carried_paths.lock().expect("lock").clone()
    }

    fn count(&self, what: &str) -> usize {
        self.log()
            .iter()
            .filter(|entry| entry.as_str() == what)
            .count()
    }

    /// The connection to the server breaks: the bridge's stream ends.
    fn break_connection(&self) {
        if let Some(closed) = self.carried.lock().expect("lock").last() {
            closed.store(true, Ordering::SeqCst);
        }
    }

    fn bridge(&self) -> std::sync::MutexGuard<'_, Bridge> {
        self.bridge.lock().expect("lock")
    }

    /// This Mac's kablo becomes a world of its own ([`Fake::mac`]).
    fn apart_mac(&self) {
        let _ = self
            .mac
            .set(Arc::new(Mutex::new(Bridge::new(Age::Current))));
    }

    /// The bridge of this Mac's kablo: the one of its own after [`Fake::apart_mac`], else the
    /// only one.
    fn mac(&self) -> std::sync::MutexGuard<'_, Bridge> {
        self.mac.get().unwrap_or(&self.bridge).lock().expect("lock")
    }

    /// The bridge an account rides.
    fn bridge_of(&self, account: &str) -> Arc<Mutex<Bridge>> {
        if local::is_account(account)
            && let Some(apart) = self.mac.get()
        {
            return Arc::clone(apart);
        }
        Arc::clone(&self.bridge)
    }
}

struct FromBridge {
    bridge: Arc<Mutex<Bridge>>,
    closed: Arc<AtomicBool>,
    pending: Vec<u8>,
}

impl Read for FromBridge {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Ok(0);
            }
            if self.pending.is_empty() {
                self.pending = self.bridge.lock().expect("lock").take_output();
            }
            if !self.pending.is_empty() {
                let n = self.pending.len().min(buffer.len());
                buffer[..n].copy_from_slice(&self.pending[..n]);
                self.pending.drain(..n);
                return Ok(n);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

struct ToBridge(Arc<Mutex<Bridge>>);

impl Write for ToBridge {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("lock").feed(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Backend for Fake {
    fn pane(&self, _: &Peer) -> PaneFound {
        self.note("pane");
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.building.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let coming = self
            .found_by
            .lock()
            .expect("lock")
            .as_ref()
            .is_some_and(|pid| pid.get().is_none());
        if coming {
            PaneFound::Coming
        } else if self.pane.load(Ordering::SeqCst) {
            PaneFound::In(self.info.lock().expect("lock").clone())
        } else {
            PaneFound::Nowhere
        }
    }

    fn route(&self, _: &[String]) -> Option<KabloHost> {
        self.note("route");
        self.kablo.load(Ordering::SeqCst).then(|| host("u@rasp:22"))
    }

    fn consent(&self, _: &KabloHost) -> Consent {
        let consent = *self.consent.lock().expect("lock");
        if consent != Consent::Granted {
            self.note("consent");
        }
        consent
    }

    fn confirmed(&self, _: &KabloHost) -> bool {
        self.note("confirmed");
        self.confirmed.load(Ordering::SeqCst)
    }

    fn answered(&self, _: &KabloHost, answer: Answer) {
        self.note(&format!("answered:{answer:?}").to_lowercase());
    }

    fn setup_changed(&self, _: &PaneUuid, _: &str, setup: Setup) {
        self.note(&match setup {
            Setup::Asking => "setup:asking".to_owned(),
            Setup::Putting { sent, total } => format!("setup:putting:{sent}/{total}"),
            Setup::Done => "setup:done".to_owned(),
            Setup::Gone => "setup:gone".to_owned(),
        });
    }

    fn install_watched(
        &self,
        server: &KabloHost,
        live: &[SessionId],
        watch: &dyn Watch,
    ) -> Result<Installed, Refusal> {
        let puts = self.puts.lock().expect("lock").clone();
        for (sent, total) in puts {
            watch.sent(sent, total);
        }
        while self.install_holds.load(Ordering::SeqCst) && !watch.stopped() {
            thread::sleep(Duration::from_millis(5));
        }
        if watch.stopped() {
            self.note("stopped");
            return Err(Refusal::plain());
        }
        self.install(server, live)
    }

    fn master(&self, _: &KabloHost) -> Result<Option<Vec<Vec<u8>>>, Refusal> {
        self.note("master");
        Ok(self
            .master
            .lock()
            .expect("lock")
            .clone()
            .map(|argv| argv.into_iter().map(String::into_bytes).collect()))
    }

    fn master_made(&self, _: &KabloHost, status: u8) -> Result<(), Refusal> {
        self.note(&format!("master_made:{status}"));
        match status {
            0 => Ok(()),
            255 => Err(Refusal::ended("")),
            _ => Err(Refusal::plain()),
        }
    }

    fn install(&self, _: &KabloHost, live: &[SessionId]) -> Result<Installed, Refusal> {
        self.note("install");
        self.lives
            .lock()
            .expect("lock")
            .push(format!("install:{}", names(live)));
        thread::sleep(Duration::from_millis(
            self.install_millis.load(Ordering::SeqCst),
        ));
        if self.install_refuses.load(Ordering::SeqCst) {
            return Err(Refusal::plain());
        }
        Ok(Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.2.0".into(),
            path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
            fresh: self.fresh.load(Ordering::SeqCst),
            census: self.census(),
        })
    }

    fn version(&self) -> Option<String> {
        Some("0.2.0".into())
    }

    fn dock(&self) -> bool {
        self.dock.load(Ordering::SeqCst)
    }

    fn completion_list(&self) -> bool {
        self.completion_list.load(Ordering::SeqCst)
    }

    fn shows_past(&self) -> bool {
        self.past.load(Ordering::SeqCst)
    }

    /// What the real one does to a server: its relays are replaced by the ones of the
    /// release this computer brings.
    fn refresh(&self, _: &KabloHost, live: &[SessionId]) -> Option<Installed> {
        self.note("refresh");
        self.lives
            .lock()
            .expect("lock")
            .push(format!("refresh:{}", names(live)));
        if self.refresh_fails.load(Ordering::SeqCst) {
            return None;
        }
        if self.refresh_mends.load(Ordering::SeqCst) {
            *self.carry_error.lock().expect("lock") = None;
        }
        self.bridge().replace_relays(Age::Current);
        Some(Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.2.0".into(),
            path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
            fresh: true,
            census: self.census(),
        })
    }

    fn carry(&self, server: &KabloHost, installed: &Installed) -> io::Result<Carried> {
        self.note("carry");
        self.carried_paths
            .lock()
            .expect("lock")
            .push(installed.path.clone());
        if let Some(kind) = *self.carry_error.lock().expect("lock") {
            return Err(io::Error::new(kind, "no bridge"));
        }
        if self
            .carry_fails
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "down"));
        }
        if self.carry_noise.load(Ordering::SeqCst) {
            let cause = Arc::clone(&self.eof_cause);
            return Ok(Carried {
                reader: Box::new(io::Cursor::new(b"welcome\n".to_vec())),
                writer: Box::new(io::sink()),
                close: Box::new(|| {}),
                ended: Box::new(move || *cause.lock().expect("lock")),
            });
        }
        let closed = Arc::new(AtomicBool::new(false));
        // A new connection to the server: what the old one had in flight is lost.
        let bridge = self.bridge_of(&server.key);
        bridge.lock().expect("lock").disconnect();
        self.carried.lock().expect("lock").push(Arc::clone(&closed));
        let ends = Arc::clone(&closed);
        Ok(Carried {
            reader: Box::new(FromBridge {
                bridge: Arc::clone(&bridge),
                closed,
                pending: Vec::new(),
            }),
            writer: Box::new(ToBridge(bridge)),
            close: Box::new(move || ends.store(true, Ordering::SeqCst)),
            ended: {
                let cause = Arc::clone(&self.eof_cause);
                Box::new(move || *cause.lock().expect("lock"))
            },
        })
    }

    fn name(&self) -> Option<String> {
        Some("MacBook".into())
    }

    fn link_changed(&self, pane: &PaneUuid, link: PaneLink) {
        self.links.lock().expect("lock").push((pane.clone(), link));
    }

    fn terminal_changed(&self, pane: &PaneUuid) {
        self.changed.lock().expect("lock").push(pane.clone());
    }

    fn program_changed(&self, pane: &PaneUuid) {
        self.fronted.lock().expect("lock").push(pane.clone());
    }

    fn known_changed(&self, account: &str) {
        self.known_told
            .lock()
            .expect("lock")
            .push(account.to_owned());
    }

    fn records_kept(&self, pane: &PaneUuid, records: &[kablo_proto::v1::StatusRecord], _: u64) {
        self.kept
            .lock()
            .expect("lock")
            .push((pane.clone(), records.to_vec()));
    }

    fn background_changed(&self, account: &str) {
        self.background
            .lock()
            .expect("lock")
            .push(account.to_owned());
    }

    fn files(&self, _: &KabloHost, _: &Installed) {
        let running = self.at_once.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_at_once.fetch_max(running, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(
            self.files_millis.load(Ordering::SeqCst),
        ));
        self.at_once.fetch_sub(1, Ordering::SeqCst);
        self.note("files");
    }

    fn stage_folder(&self, _: &KabloHost) -> Option<crate::stage::Folder> {
        let installs = self.count("install");
        self.staged
            .lock()
            .expect("lock")
            .push(format!("stage:{installs}"));
        self.stages.load(Ordering::SeqCst).then(|| {
            crate::stage::Folder::new(
                PathBuf::from("/home/u/.cache/pencere-stage/c148d55a"),
                "0b5d7c1e9a3f4682d0e1c7a95b3f8d24".into(),
            )
            .expect("a folder")
        })
    }

    fn stage_ready(&self, _: &str) {
        self.staged.lock().expect("lock").push("ready".into());
    }

    fn log_line(&self, line: &str) {
        self.lines.lock().expect("lock").push(line.to_owned());
    }

    fn slow_open(&self) -> Duration {
        match self.slow_open_millis.load(Ordering::SeqCst) {
            0 => waiting::SLOW_OPEN,
            millis => Duration::from_millis(millis),
        }
    }

    fn number(&self, _: &KabloHost) -> Option<u64> {
        self.note("number");
        thread::sleep(*self.number_takes.lock().expect("lock"));
        match self.next_number.load(Ordering::SeqCst) {
            0 => None,
            _ => Some(self.next_number.fetch_add(1, Ordering::SeqCst)),
        }
    }

    fn takes_mail(&self) -> bool {
        self.mail.load(Ordering::SeqCst)
    }

    fn records(&self, _: &KabloHost) -> Vec<(crate::agent::Terminal, crate::agent::notes::Record)> {
        self.note("records");
        thread::sleep(*self.records_take.lock().expect("lock"));
        self.records.lock().expect("lock").clone()
    }

    fn reachable(&self, account: &str, server: &KabloHost) {
        self.reached
            .lock()
            .expect("lock")
            .push((account.to_owned(), server.host.clone()));
    }

    fn mail(&self, letter: Letter) {
        self.letters.lock().expect("lock").push(letter);
    }
}

/// A started service over a fake world.
struct Rig {
    dir: PathBuf,
    service: Service,
    world: Arc<Fake>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        Rig::over(name, Fake::new(Bridge::new(Age::Current)))
    }

    fn over(name: &str, world: Arc<Fake>) -> Rig {
        Rig::graced(name, world, END_GRACE)
    }

    fn graced(name: &str, world: Arc<Fake>, grace: Duration) -> Rig {
        Rig::kept(name, world, Arc::new(Ledger::memory()), grace)
    }

    /// A service whose ledger is the test's.
    fn kept(name: &str, world: Arc<Fake>, ledger: Arc<Ledger>, grace: Duration) -> Rig {
        let dir = scratch(name);
        let service = Service::start_with(&dir, world.clone(), ledger, grace).expect("a service");
        Rig {
            dir,
            service,
            world,
        }
    }

    fn socket(&self) -> PathBuf {
        self.service.socket().to_owned()
    }

    /// The ids of the terminals the server has, once there are `n`.
    fn terminals(&self, n: usize) -> Vec<SessionId> {
        let mut found = Vec::new();
        until("the terminals on the server", || {
            found = ["b-1", "b-2", "b-3"]
                .iter()
                .filter_map(|name| {
                    let id = SessionId::new(name).ok()?;
                    self.world.bridge().has(&id).then_some(id)
                })
                .collect();
            found.len() >= n
        });
        found
    }
}

impl Rig {
    /// Whether the server has a terminal of each name, once it has all of them.
    fn has_terminals(&self, names: &[&str]) {
        until("the terminals on the server", || {
            names
                .iter()
                .all(|name| SessionId::new(name).is_ok_and(|id| self.world.bridge().has(&id)))
        });
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.service.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `pipe` fills two descriptors that are ours from now on.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    }
}

pub(crate) struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl Capture {
    fn of(read: OwnedFd) -> Capture {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&bytes);
        let reader = thread::spawn(move || {
            let mut file = File::from(read);
            let mut buffer = [0u8; 65536];
            while let Ok(n) = file.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                sink.lock().expect("lock").extend_from_slice(&buffer[..n]);
            }
        });
        Capture { bytes, reader }
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.bytes.lock().expect("lock").clone()
    }

    /// Waits until the last writer is gone and all it wrote is in [`Capture::bytes`]: a program
    /// that has ended may have said something that is still in the pipe.
    pub(crate) fn whole(&self) {
        until("the last of what was written", || self.reader.is_finished());
    }
}

/// A pane's `ssh-hold`: the pipe on pipes, in a thread.
pub(crate) struct Holder {
    handle: Option<JoinHandle<Outcome>>,
    pub(crate) typed: File,
    pub(crate) shown: Capture,
}

impl Holder {
    pub(crate) fn start(socket: &Path, terminal: &str, target: Target) -> Holder {
        Holder::run_as(socket, terminal, target, false)
    }

    /// The pipe a pane is born as ([`Config::first`]): a shell follows its terminal.
    pub(crate) fn first(socket: &Path, terminal: &str, target: Target) -> Holder {
        Holder::run_as(socket, terminal, target, true)
    }

    fn run_as(socket: &Path, terminal: &str, target: Target, first: bool) -> Holder {
        let (stdin_read, stdin_write) = pipe();
        let (stdout_read, stdout_write) = pipe();
        let config = Config {
            terminal: SessionId::new(terminal).expect("an id"),
            target,
            first,
            close_at_end: false,
            sockets: vec![socket.to_path_buf()],
            input: stdin_read.as_raw_fd() as RawFd,
            output: stdout_write.as_raw_fd() as RawFd,
            backoff: vec![Duration::from_millis(20)],
            cancel: None,
        };
        let handle = thread::spawn(move || {
            let outcome = run(&config);
            drop((stdin_read, stdout_write));
            outcome
        });
        Holder {
            handle: Some(handle),
            typed: File::from(stdin_write),
            shown: Capture::of(stdout_read),
        }
    }

    fn new(socket: &Path, terminal: &str) -> Holder {
        Holder::start(
            socket,
            terminal,
            Target::New {
                args: vec![b"rasp".to_vec()],
            },
        )
    }

    /// How it ended, with all it wrote in `shown`.
    pub(crate) fn outcome(&mut self) -> Outcome {
        until("the holder ends", || {
            self.handle.as_ref().is_some_and(JoinHandle::is_finished)
        });
        let outcome = self
            .handle
            .take()
            .expect("running")
            .join()
            .expect("the pipe did not panic");
        self.shown.whole();
        outcome
    }
}

#[test]
fn a_first_terminal_is_prepared_in_order_and_its_bytes_and_keys_cross_the_service() {
    let rig = Rig::new("first");
    rig.world.fresh.store(true, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);

    // Gate, call, master, install, number, bridge — and nothing a second time.
    assert_eq!(
        rig.world.log(),
        ["pane", "route", "master", "install", "number", "carry"]
    );

    let mut output = b"ready\r\n\x1b[31mred\x1b[0m".to_vec();
    output.extend(0..=255u8);
    rig.world.bridge().write(&terminal, &output);
    until("the output shown", || {
        holder.shown.bytes().ends_with(&output)
    });
    // The note, once, before anything the terminal said.
    let shown = String::from_utf8_lossy(&holder.shown.bytes()).into_owned();
    let note = "bateri is set up on rasp; if the connection drops, this terminal keeps running";
    assert!(
        shown.starts_with(&format!("\x1b[0m\x1b[2m{note}\x1b[0m\r\n")),
        "{shown:?}"
    );
    assert_eq!(shown.matches(note).count(), 1);

    holder.typed.write_all(b"ls -la\r").expect("typed");
    until("the keys typed", || {
        rig.world.bridge().typed(&terminal) == b"ls -la\r"
    });

    rig.world.bridge().exit(&terminal, Exit::Code(7));
    assert_eq!(holder.outcome(), Outcome::Exit(7));
}

/// The server numbers its terminals: a holder asks with a name of its own, the terminal is the
/// next number the server's counter gives, in the ledger and on the server under it, and the
/// holder is told. The first terminal of an account (a thread that installs) and the ones that
/// follow (a thread that only counts) both do it.
#[test]
fn a_terminal_is_started_under_the_number_the_servers_counter_gives() {
    let rig = Rig::new("numbered");
    rig.world.counts_from(7);
    let mut first = Holder::new(&rig.socket(), "b-1");
    rig.has_terminals(&["p7"]);
    let mut second = Holder::new(&rig.socket(), "b-2");
    rig.has_terminals(&["p7", "p8"]);
    for gone in ["b-1", "b-2"] {
        assert!(
            !rig.world
                .bridge()
                .has(&SessionId::new(gone).expect("a name")),
            "{gone}"
        );
    }
    // Gate, call, master, install, number — and for the second one only the number.
    assert_eq!(
        rig.world.log(),
        [
            "pane", "route", "master", "install", "number", "carry", "pane", "route", "number"
        ]
    );
    // Each holder shows its own terminal and types into it.
    let (one, two) = (
        SessionId::new("p7").expect("a name"),
        SessionId::new("p8").expect("a name"),
    );
    rig.world.bridge().write(&one, b"one");
    rig.world.bridge().write(&two, b"two");
    until("both shown", || {
        first.shown.bytes() == b"one" && second.shown.bytes() == b"two"
    });
    second.typed.write_all(b"x").expect("typed");
    until("the key at the second", || {
        rig.world.bridge().typed(&two) == b"x"
    });
    rig.world.bridge().exit(&one, Exit::Code(0));
    rig.world.bridge().exit(&two, Exit::Code(3));
    assert_eq!(first.outcome(), Outcome::Exit(0));
    assert_eq!(second.outcome(), Outcome::Exit(3));
}

/// A server that cannot count (a home it cannot write, a connection that broke) does not keep a
/// terminal from starting: it keeps the name its holder made, and is asked once per terminal.
#[test]
fn a_server_that_cannot_count_leaves_the_terminal_its_holders_name() {
    let rig = Rig::new("uncounted");
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    assert_eq!(terminal.as_str(), "b-1");
    assert_eq!(rig.world.count("number"), 1);
    rig.world.bridge().write(&terminal, b"ok");
    until("shown", || holder.shown.bytes() == b"ok");
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

/// The holder is told the number, so the pane that outlives the application asks for the
/// terminal by it: a restart finds `p7` where the holder first asked for `b-1`.
#[test]
fn a_numbered_terminal_is_found_again_by_its_number_after_a_restart() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(7);
    let pane = pane_named(&world);
    let first = Rig::kept("number-restart", world.clone(), ledger.clone(), END_GRACE);
    let socket = first.socket();
    let holder = Holder::new(&socket, "b-1");
    first.has_terminals(&["p7"]);
    let terminal = SessionId::new("p7").expect("a name");
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    until("the pane found", || first.service.shown(&pane).is_some());
    assert_eq!(
        first.service.shown(&pane).expect("shown").terminal,
        terminal
    );
    assert!(ledger.keeps("u@rasp:22", &terminal));
    assert!(!ledger.keeps("u@rasp:22", &SessionId::new("b-1").expect("a name")));

    first.service.stop();
    world.bridge().write(&terminal, b"def");
    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    world.bridge().write(&terminal, b"ghi");
    until("the rest, once", || holder.shown.bytes() == b"abcdefghi");
    until("the pane found again", || second.shown(&pane).is_some());
    assert_eq!(second.shown(&pane).expect("shown").terminal, terminal);
    second.stop();
}

/// Which pane a process is in: the pane on its terminal; else not known while a pane waits for
/// its program or a kept terminal of this Mac has no pane yet; else none. "None" is said only when
/// nothing could still be the process's.
#[test]
fn a_process_is_in_the_pane_on_its_terminal_and_in_none_only_when_nothing_is_on_its_way() {
    let on = |device: u64| PaneTerminal {
        device: Some(device),
        settled: true,
    };
    let waiting = PaneTerminal {
        device: None,
        settled: false,
    };
    // Its program ended, or its terminal cannot be read: it is nobody's now, and nothing to wait for.
    let gone = PaneTerminal {
        device: None,
        settled: true,
    };
    /// What is asked, of what panes, with a kept terminal no pane carries or not, and the answer.
    type Case = (&'static str, Option<u64>, Vec<PaneTerminal>, bool, Located);
    let cases: [Case; 9] = [
        (
            "the pane on its terminal",
            Some(7),
            vec![on(5), on(7)],
            false,
            Located::Pane(1),
        ),
        (
            "found though another waits",
            Some(7),
            vec![waiting, on(7)],
            false,
            Located::Pane(1),
        ),
        (
            "found though a terminal has no pane",
            Some(5),
            vec![on(5)],
            true,
            Located::Pane(0),
        ),
        (
            "a pane waits for its program",
            Some(7),
            vec![on(5), waiting],
            false,
            Located::Coming,
        ),
        (
            "a kept terminal has no pane yet",
            Some(7),
            vec![on(5)],
            true,
            Located::Coming,
        ),
        ("no pane yet at all", Some(7), vec![], true, Located::Coming),
        (
            "every pane said, none is it",
            Some(7),
            vec![on(5), gone],
            false,
            Located::Nowhere,
        ),
        (
            "no pane and nothing kept",
            Some(7),
            vec![],
            false,
            Located::Nowhere,
        ),
        (
            "on no terminal",
            None,
            vec![waiting],
            true,
            Located::Nowhere,
        ),
    ];
    for (what, device, panes, uncarried, expected) in cases {
        assert_eq!(locate(device, &panes, uncarried), expected, "{what}");
    }
}

/// An update: the pipe that showed a server's terminal outlives the bateri that showed it, in the
/// pane's terminal of this Mac, and asks the next bateri for it as soon as that one listens — before
/// the pane has its terminal of this Mac back (this Mac's account is still being made), so that no
/// pane can be told to be the pipe's yet. It is answered once the pane's terminal has come, and is
/// shown its terminal again from where it left off; it is not refused, which ended it and left the
/// pane with the shell behind it while the server's program ran on unseen.
#[test]
fn a_pipe_that_asks_again_before_its_panes_terminal_has_come_is_shown_its_terminal_once_it_has() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    // The server and this Mac are two machines: the pane's terminal of this Mac is the one the
    // pipe runs in, and the server's is the one it shows.
    world.apart_mac();
    world.counts_from(7);
    let pane = pane_named(&world);
    let first = Rig::kept("pipe-before-pane", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    first.has_terminals(&["p7"]);
    let terminal = SessionId::new("p7").expect("a name");
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    // The pane's own terminal of this Mac, the one the pipe runs in: the next bateri finds it
    // again, and knows its program's pid once this Mac's list says it is still there.
    let mac = Pane::of(open_local(&first, &pane).expect("a terminal of this Mac"));
    let own = ledger
        .local_terminal_of(&pane)
        .expect("the pane's terminal of this Mac");
    drop(mac);

    first.service.stop();
    world.bridge().write(&terminal, b"def");
    // The next bateri: its windows are being built, and this Mac's account takes a moment to be
    // made, as when the terminals of this Mac are renewed for a new kablo.
    world.building.store(true, Ordering::SeqCst);
    world.install_millis.store(400, Ordering::SeqCst);
    let (stream, ask) = LocalAsk::new(&pane, a_shell(), MAC, a_launch(), true).expect("a request");
    *world.found_by.lock().expect("lock") = Some(stream.pid.clone());
    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    // Another pane of the windows asks for a new terminal, which takes longer to come (the
    // counter is slow): the pipe is answered when its own pane's terminal comes, not the last.
    *world.number_takes.lock().expect("lock") = Duration::from_secs(3);
    let (later, other) =
        LocalAsk::new(&a_pane(), a_shell(), MAC, a_launch(), false).expect("a request");
    // Every pane of the windows asked for its terminal, and the windows are built.
    second.submit_local(ask);
    second.submit_local(other);
    world.windows_built();
    world.bridge().write(&terminal, b"ghi");
    until("the rest, once the pane's terminal has come", || {
        holder.shown.bytes() == b"abcdefghi"
    });
    assert!(stream.pid.get().is_some(), "the pane's terminal came");
    assert!(
        later.pid.get().is_none(),
        "the other pane's terminal is still on its way"
    );
    assert_eq!(
        ledger.local_terminal_of(&pane),
        Some(own),
        "the pane's terminal of this Mac was found again, not made"
    );
    until("the pane found again", || second.shown(&pane).is_some());
    assert_eq!(second.shown(&pane).expect("shown").terminal, terminal);
    assert!(
        holder
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "the pipe goes on"
    );
    // The log says that the pipe waited, once, and which pane it was found in.
    let lines = world.lines.lock().expect("lock").clone();
    let waited = "the pipe of the terminal p7 of u@rasp:22 is in no pane yet";
    let found = format!(
        "the pipe of the terminal p7 of u@rasp:22 is in the pane {}",
        pane.as_str()
    );
    assert_eq!(
        lines.iter().filter(|line| line.contains(waited)).count(),
        1,
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line.contains(&found)), "{lines:?}");
    second.stop();
}

/// A pipe that is in no pane at all waits only while a pane of this Mac waits for its terminal:
/// once the panes have theirs it is refused, says so in the terminal it runs in, and the log says
/// which terminal now runs on unseen.
#[test]
fn a_pipe_in_no_pane_is_refused_once_the_panes_of_this_mac_have_their_terminals() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.apart_mac();
    world.counts_from(7);
    let pane = pane_named(&world);
    let first = Rig::kept("pipe-in-no-pane", world.clone(), ledger.clone(), END_GRACE);
    let mut holder = Holder::new(&first.socket(), "b-1");
    first.has_terminals(&["p7"]);
    let terminal = SessionId::new("p7").expect("a name");
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");

    first.service.stop();
    world.building.store(true, Ordering::SeqCst);
    world.install_millis.store(400, Ordering::SeqCst);
    // The pipe's process is in none of the panes, whatever comes.
    world.pane.store(false, Ordering::SeqCst);
    let (stream, ask) = LocalAsk::new(&pane, a_shell(), MAC, a_launch(), false).expect("a request");
    *world.found_by.lock().expect("lock") = Some(stream.pid.clone());
    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    second.submit_local(ask);
    world.windows_built();
    assert_eq!(holder.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    assert!(
        stream.pid.get().is_some(),
        "refused only once the pane of this Mac had its terminal"
    );
    // What it ends with is said in the terminal it runs in.
    let shown = String::from_utf8_lossy(&holder.shown.bytes()).into_owned();
    assert!(shown.starts_with("abc"), "{shown:?}");
    assert!(shown.contains(NO_PANE), "{shown:?}");
    let lines = world.lines.lock().expect("lock").clone();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("p7 of u@rasp:22 is in no pane")),
        "{lines:?}"
    );
    second.stop();
}

/// A pane that did not come back (a layout that was lost): its terminal of this Mac comes back in a
/// tab of its own, under a new pane, and the pipe in it asks for the server's terminal before that
/// tab is there. It waits for the tab, and is shown its terminal in it: the ledger handed the
/// server's terminal to the new pane with the terminal of this Mac ([`Ledger::rehome`]), as the
/// application does before it opens the tab.
#[test]
fn a_pipe_whose_pane_comes_back_as_a_new_tab_is_shown_its_terminal_in_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.apart_mac();
    world.counts_from(7);
    let old = pane_named(&world);
    let first = Rig::kept("pipe-new-tab", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    first.has_terminals(&["p7"]);
    let terminal = SessionId::new("p7").expect("a name");
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    let mac = Pane::of(open_local(&first, &old).expect("a terminal of this Mac"));
    let own = ledger
        .local_terminal_of(&old)
        .expect("the pane's terminal of this Mac");
    drop(mac);
    first.service.stop();
    world.bridge().write(&terminal, b"def");

    // The next bateri: no pane of its windows carries the terminal (the layout is lost), so the
    // pipe's pane is not known while it is not shown — it is the application that says so, until
    // the tab is there and its terminal has come.
    world.building.store(true, Ordering::SeqCst);
    let tab = a_pane();
    world.info.lock().expect("lock").tab = Some(tab.clone());
    let pending = bt_core::ChildPid::unknown();
    *world.found_by.lock().expect("lock") = Some(pending.clone());
    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    world.windows_built();
    until("the pipe asked", || world.count("pane") >= 2);
    // The tab: what the old pane carried is the new pane's, then the pane asks for the terminal.
    assert_eq!(ledger.rehome(&old, &tab), 2);
    let (stream, ask) = LocalAsk::new(&tab, a_shell(), MAC, a_launch(), true).expect("a request");
    *world.found_by.lock().expect("lock") = Some(stream.pid.clone());
    second.submit_local(ask);
    world.bridge().write(&terminal, b"ghi");
    until("the rest, in the tab", || {
        holder.shown.bytes() == b"abcdefghi"
    });
    assert_eq!(ledger.local_terminal_of(&tab), Some(own));
    until("the tab shows it", || second.shown(&tab).is_some());
    assert_eq!(second.shown(&tab).expect("shown").terminal, terminal);
    drop(pending);
    second.stop();
}

/// The look for kablo writes the shells' files (`install`, and the first dial of an account the
/// ledger brings back, which tidies it); an account whose look could not be made has them written
/// by its first new terminal on the way to its number — once, and not for an account made by a
/// look.
#[test]
fn the_files_of_a_restarted_account_are_written_for_its_first_new_terminal_only() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("files-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    assert_eq!(world.count("install"), 1);
    assert_eq!(world.count("files"), 0, "the look wrote them");
    first.service.stop();
    drop(first);

    // The restored pane takes its terminal back: that brings the account back, and its first dial
    // is not able to look at the server.
    world.refresh_fails.store(true, Ordering::SeqCst);
    let again = Rig::kept("files-2", world.clone(), ledger.clone(), END_GRACE);
    let resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("the pane is back", || resumed.shown.bytes() == b"def");
    assert_eq!(world.count("files"), 0, "a pane coming back writes nothing");
    let numbered = world.count("number");
    let _third = Holder::new(&again.socket(), "b-3");
    until("the new terminal was numbered", || {
        world.count("number") == numbered + 1
    });
    assert_eq!(
        world.count("install"),
        1,
        "a recalled account is not looked at"
    );
    assert_eq!(world.count("files"), 1);
    let _fourth = Holder::new(&again.socket(), "b-4");
    until("the next terminal was numbered", || {
        world.count("number") == numbered + 2
    });
    assert_eq!(world.count("files"), 1, "once");
}

/// An account the ledger brings back is looked at by its first dial of the run, whatever version it
/// has, and by no other dial of it: what ended while no bateri was there is tidied, and the look
/// wrote the shells' files, so no terminal writes them again.
#[test]
fn an_account_the_ledger_brings_back_is_looked_at_by_its_first_dial_only() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("tidy-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    assert_eq!(
        world.count("refresh"),
        0,
        "a look made it: nothing to tidy again"
    );
    first.service.stop();
    drop(first);

    let again = Rig::kept("tidy-2", world.clone(), ledger.clone(), END_GRACE);
    let resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("the pane is back", || resumed.shown.bytes() == b"def");
    assert_eq!(world.count("refresh"), 1);
    assert_eq!(
        world.lives().last().map(String::as_str),
        Some("refresh:b-1")
    );
    let numbered = world.count("number");
    let _third = Holder::new(&again.socket(), "b-3");
    until("the new terminal was numbered", || {
        world.count("number") == numbered + 1
    });
    assert_eq!(world.count("refresh"), 1, "once");
    assert_eq!(world.count("files"), 0, "the look wrote them");
}

/// A terminal the ledger holds that the server does not list is gone from the ledger, and only
/// the rows the ledger had when the look began are judged.
#[test]
fn the_ledger_forgets_the_terminals_a_whole_look_does_not_list() {
    let ledger = Ledger::memory();
    let installed = |census| Installed {
        target: kablo_proto::install::Target::LinuxX86_64,
        version: "0.2.0".into(),
        path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
        fresh: false,
        census,
    };
    let id = |name: &str| SessionId::new(name).expect("an id");
    ledger.remember(&host("u@rasp:22"), &installed(None));
    for name in ["p1", "p2", "p3"] {
        ledger.shown("u@rasp:22", &id(name), None);
    }
    let live = ledger.terminals_of("u@rasp:22");
    // A row written after the look began (`p4`) is not the look's to judge.
    ledger.shown("u@rasp:22", &id("p4"), None);

    // No whole look: nothing is forgotten.
    let kept = forget_gone(&ledger, "u@rasp:22", installed(None), &live);
    assert_eq!(ledger.terminals_of("u@rasp:22").len(), 4);
    assert_eq!(kept.census, None);

    // A whole one: what it does not list goes, what it does stays, and the look is spent.
    let kept = forget_gone(
        &ledger,
        "u@rasp:22",
        installed(Some(census_of(&["p1", "other"]))),
        &live,
    );
    assert_eq!(kept.census, None);
    assert_eq!(ledger.terminals_of("u@rasp:22"), [id("p1"), id("p4")]);
}

/// The look that comes with the first terminal of a server (`prepare`) is the one that forgets
/// what the server no longer has.
#[test]
fn the_first_terminal_of_a_server_forgets_the_rows_the_server_has_lost() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    *world.listing.lock().expect("lock") = Some(vec!["p1"]);
    pane_named(&world);
    let id = |name: &str| SessionId::new(name).expect("an id");
    ledger.remember(
        &host("u@rasp:22"),
        &Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.2.0".into(),
            path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
            fresh: false,
            census: None,
        },
    );
    ledger.shown("u@rasp:22", &id("p1"), None);
    ledger.shown("u@rasp:22", &id("p2"), None);
    let rig = Rig::kept("lost-rows", world.clone(), ledger.clone(), END_GRACE);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    assert!(
        ledger.keeps("u@rasp:22", &terminal),
        "the new terminal is written"
    );
    assert!(ledger.keeps("u@rasp:22", &id("p1")));
    assert!(
        !ledger.keeps("u@rasp:22", &id("p2")),
        "the server does not have it"
    );
    assert_eq!(world.lives()[0], "install:p1,p2");
}

/// The folder a server's programs are offered is made once per account, after the step that
/// brought the account up has answered, and the application is told when it is there: the pane
/// that showed a terminal of the account before that has nothing else to learn it from.
#[test]
fn the_folder_for_a_servers_programs_is_made_once_for_the_account_and_told_when_it_is_there() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let rig = Rig::kept("stage-once", world.clone(), ledger, END_GRACE);
    let _first = Holder::new(&rig.socket(), "b-1");
    until("the folder was told", || world.staged().len() == 2);
    assert_eq!(
        world.staged(),
        ["stage:1", "ready"],
        "after the look for kablo"
    );
    let folder = rig.service.stage_of("u@rasp:22").expect("the folder");
    assert!(folder.dir().ends_with("pencere-stage/c148d55a"));
    assert_eq!(rig.service.stage_of("u@elsewhere:22"), None);

    let _second = Holder::new(&rig.socket(), "b-2");
    let numbered = world.count("number");
    until("the second terminal was numbered", || {
        world.count("number") > numbered
    });
    assert_eq!(world.staged(), ["stage:1", "ready"], "once for the account");
}

/// A server that would not make the folder now is asked again at the next step that has the
/// connection (the bridge's dial, the next terminal), and one that did is never asked again.
#[test]
fn a_folder_the_server_would_not_make_is_tried_again_with_the_next_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    world.stages.store(false, Ordering::SeqCst);
    let rig = Rig::kept("stage-again", world.clone(), ledger, END_GRACE);
    let _first = Holder::new(&rig.socket(), "b-1");
    until("tried", || !world.staged().is_empty());
    assert_eq!(rig.service.stage_of("u@rasp:22"), None);
    assert!(!world.staged().contains(&"ready".to_owned()));

    // A server that could not count is not asked for a folder: it may not be there at all. The
    // bridge's dial asks as well, on a thread of its own and a moment after the terminal's step,
    // so the first terminal's asking is waited out before it is counted.
    let mut tried = world.staged().len();
    let mut still = Instant::now();
    until("the first terminal's steps to end", || {
        let now = world.staged().len();
        if now != tried {
            tried = now;
            still = Instant::now();
        }
        still.elapsed() > Duration::from_millis(300)
    });
    let _uncounted = Holder::new(&rig.socket(), "b-uncounted");
    let asked = world.count("number");
    until("the uncounted terminal was numbered", || {
        world.count("number") > asked
    });
    assert_eq!(
        world.staged().len(),
        tried,
        "no step for a server that did not count"
    );

    // A server that counts is a server that answers: the next terminal's step finds it so.
    world.stages.store(true, Ordering::SeqCst);
    world.counts_from(5);
    let _second = Holder::new(&rig.socket(), "b-2");
    until("the folder was told", || {
        world.staged().contains(&"ready".to_owned())
    });
    assert!(rig.service.stage_of("u@rasp:22").is_some());
    let steps = world.staged().len();
    let _third = Holder::new(&rig.socket(), "b-3");
    let numbered = world.count("number");
    until("the third terminal was numbered", || {
        world.count("number") > numbered
    });
    assert_eq!(
        world.staged().len(),
        steps,
        "a folder that is made is not made again"
    );
}

/// An account the ledger brought back is not looked at, and its folder is made when its terminal
/// is shown again, with the bridge, and not for the terminals' sake: a pane that comes back after
/// an update has its programs offered the folder too.
#[test]
fn the_folder_of_a_restarted_account_is_made_when_its_terminal_is_shown_again() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("stage-restart-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    until("the folder of the first run", || world.staged().len() == 2);
    first.service.stop();
    drop(first);

    let again = Rig::kept("stage-restart-2", world.clone(), ledger, END_GRACE);
    assert_eq!(
        again.service.stage_of("u@rasp:22"),
        None,
        "a folder of a run is of that run"
    );
    let _resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    until("the folder of the second run", || world.staged().len() == 4);
    assert_eq!(world.staged(), ["stage:1", "ready", "stage:1", "ready"]);
    assert_eq!(
        world.count("install"),
        1,
        "a recalled account is not looked at"
    );
    assert!(again.service.stage_of("u@rasp:22").is_some());
}

/// A number a person took by hand (`kablo new --id p7`) is skipped: the counter is asked again,
/// the terminal starts under the next number, the holder is shown it and is not let fall back to
/// a plain `ssh`, and the row written for the number that was taken goes — that terminal is not
/// the pane's to end.
#[test]
fn a_number_a_person_took_by_hand_is_skipped_and_the_terminal_starts_under_the_next() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(7);
    let pane = pane_named(&world);
    let hand_made = world.bridge().add("p7", Size::default());
    let rig = Rig::kept("renumber", world, ledger.clone(), END_GRACE);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    rig.has_terminals(&["p7", "p8"]);
    let next = SessionId::new("p8").expect("a name");
    rig.world.bridge().write(&next, b"mine");
    // The terminal the person made is a line the holder reads first (it runs in the background);
    // what follows is the new terminal's.
    until("the holder shows the next number", || {
        holder.shown.bytes().ends_with(b"mine")
    });
    assert_eq!(rig.world.count("number"), 2, "asked again");
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert_eq!(rig.service.shown(&pane).expect("shown").terminal, next);
    assert!(ledger.keeps("u@rasp:22", &next));
    assert!(
        !ledger.keeps("u@rasp:22", &hand_made),
        "the person's terminal is not the pane's"
    );
    rig.world.bridge().exit(&next, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

/// A server whose numbers are all taken is given up on after a few tries: the pane is the plain
/// `ssh`'s, as it is for a server that cannot count.
#[test]
fn numbers_that_are_all_taken_are_given_up_on_and_the_pane_falls_back() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(7);
    for number in 7..20 {
        world.bridge().add(&format!("p{number}"), Size::default());
    }
    let rig = Rig::over("renumber-all", world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("number"), usize::from(RENUMBER_TRIES) + 1);
}

/// A holder of version 2 is not told a name, so it is not numbered: the server's counter is not
/// even asked, and the terminal is the one it made.
#[test]
fn a_holder_of_the_version_before_is_not_numbered() {
    use crate::hold::wire::{HoldReader, Open, ToApp, ToHold};
    let rig = Rig::new("numbered-old");
    rig.world.counts_from(7);
    let mut stream = std::os::unix::net::UnixStream::connect(rig.socket()).expect("connected");
    let say = |stream: &mut std::os::unix::net::UnixStream, message: &ToApp| {
        let mut bytes = Vec::new();
        message.encode(&mut bytes);
        stream.write_all(&bytes).expect("written");
    };
    say(
        &mut stream,
        &ToApp::Hello {
            newest: 2,
            oldest: 1,
        },
    );
    say(
        &mut stream,
        &ToApp::Open(Open {
            terminal: SessionId::new("b-1").expect("a name"),
            size: kablo_proto::v1::Size {
                cols: 80,
                rows: 24,
                xpixel: 0,
                ypixel: 0,
            },
            target: Target::New {
                args: vec![b"rasp".to_vec()],
            },
        }),
    );
    rig.has_terminals(&["b-1"]);
    assert_eq!(rig.world.count("number"), 0);
    assert!(
        !rig.world
            .bridge()
            .has(&SessionId::new("p7").expect("a name"))
    );
    // What it is sent is what version 2 always read.
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("a timeout");
    let mut reader = HoldReader::new();
    let mut heard = Vec::new();
    let mut buffer = [0u8; 4096];
    while !heard.iter().any(|m| matches!(m, ToHold::Bound { .. })) {
        let n = stream.read(&mut buffer).expect("read");
        assert!(
            n > 0,
            "the connection closed before it was bound: {heard:?}"
        );
        reader.push(&buffer[..n]);
        while let Some(message) = reader.read().expect("whole frames") {
            heard.push(message);
        }
    }
    assert_eq!(heard[0], ToHold::Welcome { version: 2 });
    assert!(heard.contains(&ToHold::Bound {
        account: "u@rasp:22".into(),
        terminal: None,
    }));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_master_step_runs_on_the_pane_and_its_ending_decides() {
    // It ends well: the terminal follows.
    let rig = Rig::new("master-ok");
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "master",
            "master_made:0",
            "install",
            "number",
            "carry"
        ]
    );
    rig.world
        .bridge()
        .exit(&SessionId::new("b-1").expect("id"), Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
    drop(rig);

    // ssh's own failure (a refused password, an unreachable host) ends the
    // pane's command the way ssh would have, with no second ssh behind it.
    let rig = Rig::new("master-255");
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 255".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    assert_eq!(rig.world.count("install"), 0);
    assert_eq!(rig.world.count("carry"), 0);
    drop(rig);

    // Any other ending is the plain ssh's to try.
    let rig = Rig::new("master-1");
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 1".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("install"), 0);
}

/// The pane the question is asked in: a holder in it, and an identity the service can answer to.
fn asking_pane(rig: &Rig) -> PaneUuid {
    let pane = PaneUuid::parse("2b4d6f81-3a5c-4e7d-9f10-a1b2c3d4e5f6").expect("a uuid");
    {
        let mut info = rig.world.info.lock().expect("lock");
        info.tab = Some(pane.clone());
        info.rows = true;
    }
    *rig.world.consent.lock().expect("lock") = Consent::Ask;
    pane
}

/// A server bateri has not been to is asked about in the pane's dock **after** the login and
/// before anything is written to it: the install waits for the answer, and a *Set Up* goes on in
/// the order a terminal always starts in. The row says bateri is going up, and then that it is
/// there; the line in the terminal is the row's, not a second one.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_that_is_asked_about_is_asked_after_the_login_and_a_set_up_goes_on() {
    let rig = Rig::new("ask-set-up");
    let pane = asking_pane(&rig);
    rig.world.fresh.store(true, Ordering::SeqCst);
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    until("the question", || rig.world.count("setup:asking") == 1);
    // The login is made and nothing else: no install, no number, no bridge, until the answer.
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "consent",
            "master",
            "master_made:0",
            "setup:asking"
        ]
    );
    rig.service.answer_setup(&pane, Answer::SetUp);
    let terminal = rig.terminals(1).remove(0);
    until("the row is told it is done", || {
        rig.world.count("setup:done") == 1
    });
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "consent",
            "master",
            "master_made:0",
            "setup:asking",
            "setup:putting:0/0",
            "install",
            "number",
            "setup:done",
            "carry"
        ]
    );
    rig.world.bridge().write(&terminal, b"ready");
    until("the output shown", || {
        holder.shown.bytes().ends_with(b"ready")
    });
    let shown = String::from_utf8_lossy(&holder.shown.bytes()).into_owned();
    assert!(
        !shown.contains("bateri is set up"),
        "the row said it: {shown:?}"
    );
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

/// *Plain ssh* is the plain `ssh` that rides the login that was made, and nothing was written
/// on the way: not the install, not a bridge. The "no" is kept for the host; *Cancel* on the
/// question and a pane that could not be asked in keep nothing.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn plain_ssh_is_the_plain_ssh_and_nothing_is_written_before_it() {
    for (answer, kept) in [
        (Answer::Plain, Some("answered:plain")),
        (Answer::Cancel, None),
        (Answer::Unshown, None),
    ] {
        let rig = Rig::new(&format!("ask-{answer:?}"));
        let pane = asking_pane(&rig);
        let mut holder = Holder::new(&rig.socket(), "b-1");
        until("the question", || rig.world.count("setup:asking") == 1);
        rig.service.answer_setup(&pane, answer);
        assert_eq!(holder.outcome(), Outcome::FallBack, "{answer:?}");
        until("the row goes", || rig.world.count("setup:gone") == 1);
        let mut expected = vec!["pane", "route", "consent", "master", "setup:asking"];
        expected.extend(kept);
        expected.push("setup:gone");
        assert_eq!(rig.world.log(), expected, "{answer:?}");
    }
}

/// A pane that has no identity to be answered to is not asked at all: it is the plain `ssh` at
/// once, with no connection made for it and nothing kept.
#[test]
fn a_pane_that_cannot_be_answered_to_is_not_asked() {
    let rig = Rig::new("ask-nobody");
    *rig.world.consent.lock().expect("lock") = Consent::Ask;
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.log(), ["pane", "route", "consent"]);

    // A pane that says which it is but has no dock has no row to be asked in either: no login, no
    // question — and no text question in the terminal. It is told once, in a dim line, where
    // bateri can be set up from; nothing is written to the server.
    pane_named(&rig.world);
    rig.world.info.lock().expect("lock").rows = false;
    // A pane opened for a program is told nothing: nobody typed the `ssh` there.
    rig.world.info.lock().expect("lock").program = Some(vec!["htop".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1p");
    let _ = holder.outcome();
    let program = String::from_utf8_lossy(&holder.shown.bytes()).into_owned();
    assert!(!program.contains("can keep terminals"), "{program:?}");
    rig.world.info.lock().expect("lock").program = None;
    let mut holder = Holder::new(&rig.socket(), "b-2");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(
        rig.world.log(),
        [
            "pane", "route", "consent", "pane", "route", "consent", "pane", "route", "consent"
        ]
    );
    let told = String::from_utf8_lossy(&holder.shown.bytes()).into_owned();
    assert!(
        told.contains(
            "bateri can keep terminals on rasp running: Shell \u{25b8} Set Up bateri on \u{201c}rasp\u{201d}."
        ),
        "{told:?}"
    );
    assert!(told.contains("\x1b[2m"), "dim: {told:?}");
    // The same server is not told again while bateri runs.
    let mut holder = Holder::new(&rig.socket(), "b-3");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(holder.shown.bytes(), b"", "once per server");
}

/// The person who is asked is waited for for as long as they take, and not longer than the pane:
/// a holder that goes away ends the wait, takes the row down, and nothing is written.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_holder_that_goes_while_it_is_asked_ends_the_question_and_writes_nothing() {
    use crate::hold::wire::{Open, ToApp};
    let rig = Rig::new("ask-gone");
    let _pane = asking_pane(&rig);
    let mut stream = std::os::unix::net::UnixStream::connect(rig.socket()).expect("connected");
    let say = |stream: &mut std::os::unix::net::UnixStream, message: &ToApp| {
        let mut bytes = Vec::new();
        message.encode(&mut bytes);
        stream.write_all(&bytes).expect("written");
    };
    say(
        &mut stream,
        &ToApp::Hello {
            newest: crate::hold::wire::VERSION,
            oldest: crate::hold::wire::OLDEST,
        },
    );
    say(
        &mut stream,
        &ToApp::Open(Open {
            terminal: SessionId::new("b-1").expect("a name"),
            size: kablo_proto::v1::Size {
                cols: 80,
                rows: 24,
                xpixel: 0,
                ypixel: 0,
            },
            target: Target::New {
                args: vec![b"rasp".to_vec()],
            },
        }),
    );
    until("the question", || rig.world.count("setup:asking") == 1);
    drop(stream);
    until("the row goes", || rig.world.count("setup:gone") == 1);
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "consent",
            "master",
            "setup:asking",
            "setup:gone"
        ]
    );
}

/// *Cancel* while bateri goes up stops the install — what the connection was given is not kept —
/// and the pane is the plain `ssh`; no number is drawn and no bridge made. The bytes the install
/// tells are the row's progress, one call per step.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn cancelling_while_bateri_goes_up_stops_the_install_and_the_pane_is_the_plain_ssh() {
    let rig = Rig::new("ask-cancel");
    let pane = asking_pane(&rig);
    rig.world.install_holds.store(true, Ordering::SeqCst);
    *rig.world.puts.lock().expect("lock") = vec![(0, 200), (100, 200), (200, 200)];
    let mut holder = Holder::new(&rig.socket(), "b-1");
    until("the question", || rig.world.count("setup:asking") == 1);
    rig.service.answer_setup(&pane, Answer::SetUp);
    until("the bytes are going", || {
        rig.world.count("setup:putting:200/200") == 1
    });
    rig.service.answer_setup(&pane, Answer::Cancel);
    assert_eq!(holder.outcome(), Outcome::FallBack);
    until("the row goes", || rig.world.count("setup:gone") == 1);
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "consent",
            "master",
            "setup:asking",
            "setup:putting:0/0",
            "setup:putting:0/200",
            "setup:putting:100/200",
            "setup:putting:200/200",
            "stopped",
            "setup:gone"
        ]
    );
    assert_eq!(rig.world.count("install"), 0);
    assert_eq!(rig.world.count("carry"), 0);
}

/// A pane that comes to a server bateri is being taken off is the plain `ssh`: nothing is
/// installed on it, so that the removal does not race a new set-up.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_that_comes_while_bateri_is_being_removed_is_the_plain_ssh() {
    let rig = Rig::new("removing-new");
    let _pane = pane_named(&rig.world);
    rig.service.removing("u@rasp:22");
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("install"), 0);
    assert_eq!(rig.world.count("carry"), 0);
}

/// A server that is set up without asking (`auto`, a host's own `integration = true`, as Shell ▸ Set
/// Up bateri on writes it) shows the set-up in the row all the same, and *Cancel* in it stops it:
/// the person answers to nothing here, so the stop is registered without a question.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_set_up_that_asked_nothing_shows_in_the_row_and_can_be_cancelled() {
    let rig = Rig::new("granted-cancel");
    let pane = asking_pane(&rig);
    *rig.world.consent.lock().expect("lock") = Consent::Granted;
    rig.world.install_holds.store(true, Ordering::SeqCst);
    *rig.world.puts.lock().expect("lock") = vec![(0, 200), (100, 200)];
    let mut holder = Holder::new(&rig.socket(), "b-1");
    until("the bytes are going", || {
        rig.world.count("setup:putting:100/200") == 1
    });
    rig.service.answer_setup(&pane, Answer::Cancel);
    assert_eq!(holder.outcome(), Outcome::FallBack);
    until("the row goes", || rig.world.count("setup:gone") == 1);
    assert_eq!(rig.world.count("setup:asking"), 0, "{:?}", rig.world.log());
    assert_eq!(rig.world.count("stopped"), 1);
    assert_eq!(rig.world.count("install"), 0);
    assert_eq!(rig.world.count("carry"), 0);
}

/// A server this Mac believes bateri is on is looked at once the login is made, before anything
/// is written on the strength of the belief. One that still has bateri is set up with no
/// question, as it always was.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_bateri_is_still_on_is_looked_at_after_the_login_and_set_up_with_no_question() {
    let rig = Rig::new("known-there");
    asking_pane(&rig);
    *rig.world.consent.lock().expect("lock") = Consent::Known;
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    until("the bridge", || rig.world.count("carry") == 1);
    let log = rig.world.log();
    assert_eq!(
        log[..6],
        [
            "pane",
            "route",
            "consent",
            "master",
            "master_made:0",
            "confirmed"
        ],
        "{log:?}"
    );
    assert_eq!(rig.world.count("setup:asking"), 0, "{log:?}");
    assert_eq!(rig.world.count("install"), 1, "{log:?}");
}

/// One bateri was taken off since — from another computer, or through another port of the same
/// account — has nothing of bateri's left: it is a new server, asked about before anything is
/// written, and a *Plain ssh* writes nothing to it.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_bateri_was_taken_off_since_is_asked_about_again_before_anything_is_written() {
    let rig = Rig::new("known-gone");
    let pane = asking_pane(&rig);
    *rig.world.consent.lock().expect("lock") = Consent::Known;
    rig.world.confirmed.store(false, Ordering::SeqCst);
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    until("the question", || rig.world.count("setup:asking") == 1);
    assert_eq!(
        rig.world.log(),
        [
            "pane",
            "route",
            "consent",
            "master",
            "master_made:0",
            "confirmed",
            "setup:asking"
        ]
    );
    rig.service.answer_setup(&pane, Answer::Plain);
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("answered:plain"), 1);
    assert_eq!(rig.world.count("install"), 0);

    // A pane that has no row to be asked in gets the plain `ssh`, and nothing is written.
    rig.world.info.lock().expect("lock").rows = false;
    let mut holder = Holder::new(&rig.socket(), "b-2");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("setup:asking"), 1);
    assert_eq!(rig.world.count("install"), 0);
    assert_eq!(rig.world.count("carry"), 0);
}

/// A server the permission refuses is the plain `ssh`, with no question, no connection and no step.
#[test]
fn a_server_the_setting_refuses_is_the_plain_ssh_with_no_question_and_no_connection() {
    let rig = Rig::new("ask-refused");
    *rig.world.consent.lock().expect("lock") = Consent::Refused;
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.log(), ["pane", "route", "consent"]);
}

/// The pane of a program on a server asked for that program and for no login: where the holder of
/// an ordinary pane is let fall back to the plain `ssh` (the master connection ended some other
/// way), this one ends, and a program that was refused is no `ssh` either.
#[test]
fn the_pane_of_a_program_is_not_let_fall_back_to_the_plain_ssh() {
    let rig = Rig::new("program-master-1");
    rig.world.info.lock().expect("lock").program = Some(vec!["prog".into(), "/srv/a".into()]);
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 1".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    assert_eq!(rig.world.count("carry"), 0);
    drop(rig);

    // The same server and the same ending, for a pane that is not a program's: the plain `ssh`.
    let rig = Rig::new("not-program-master-1");
    *rig.world.master.lock().expect("lock") =
        Some(vec!["/bin/sh".into(), "-c".into(), "exit 1".into()]);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
}

/// The lines a program's pane ends with, as they are written: they are all the person is told.
#[test]
fn the_lines_that_say_why_a_program_has_no_terminal() {
    assert_eq!(
        not_started_line("rasp", true),
        "bateri: could not connect to rasp"
    );
    assert_eq!(
        not_started_line("rasp", false),
        "bateri: could not start the program on rasp"
    );
}

/// A program's pane that is given no terminal says why, with the server as the person wrote it:
/// it has no plain `ssh` that would say it. A server whose numbers are all taken could not start
/// the terminal; a pane of the user's on the same server is the plain `ssh`, with no line.
#[test]
fn the_pane_of_a_program_is_told_that_its_terminal_could_not_be_started() {
    let taken = || {
        let world = Fake::new(Bridge::new(Age::Current));
        world.counts_from(7);
        for number in 7..20 {
            world.bridge().add(&format!("p{number}"), Size::default());
        }
        world
    };
    let world = taken();
    world.info.lock().expect("lock").program = Some(vec!["prog".into(), "/srv/a".into()]);
    let rig = Rig::over("program-not-started", world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    // (After the note of the terminals that run there already, which every new one is given.)
    until("the line shown", || {
        holder
            .shown
            .bytes()
            .ends_with(b"\r\nbateri: could not start the program on rasp\n")
    });
    drop(rig);

    let rig = Rig::over("pane-not-started", taken());
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert!(
        !String::from_utf8_lossy(&holder.shown.bytes()).contains("could not"),
        "the plain `ssh` says what is wrong itself"
    );
}

/// A server that is given up on (the last attempts to reach it failed) is not asked for the
/// terminal of a program: the pane says the server could not be connected to.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn the_pane_of_a_program_is_told_that_its_server_could_not_be_connected_to() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept(
        "program-given-up-1",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);

    // The next bateri finds the account in the ledger and cannot reach its server.
    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let again = Rig::kept(
        "program-given-up-2",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let _resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    let attempts = world.count("carry");
    for attempt in 1..=3 {
        again.service.retry_account("u@rasp:22");
        until("an attempt", || world.count("carry") > attempts + attempt);
    }
    // The click in the pane of that server: a program, in a pane of its own.
    world.info.lock().expect("lock").program = Some(vec!["prog".into(), "/srv/a".into()]);
    let mut program = Holder::new(&again.socket(), "b-2");
    assert_eq!(program.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    until("the line shown", || {
        program.shown.bytes() == b"bateri: could not connect to rasp\n"
    });
    assert!(!world.bridge().has(&SessionId::new("b-2").expect("a name")));
}

#[test]
fn what_is_not_in_a_pane_or_not_a_kablo_call_is_the_plain_ssh() {
    let rig = Rig::new("plain");
    rig.world.pane.store(false, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(
        rig.world.log(),
        ["pane"],
        "nothing else is asked of a stranger"
    );

    rig.world.pane.store(true, Ordering::SeqCst);
    rig.world.kablo.store(false, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-2");
    assert_eq!(holder.outcome(), Outcome::FallBack);
    assert_eq!(rig.world.count("master"), 0);
    assert_eq!(rig.world.count("carry"), 0);

    // The service is not there at all: the same.
    let socket = rig.socket();
    drop(rig);
    let mut holder = Holder::new(&socket, "b-3");
    assert_eq!(holder.outcome(), Outcome::FallBack);
}

#[test]
fn the_next_terminal_of_an_account_rides_the_bridge_that_is_there() {
    let rig = Rig::new("second");
    let mut first = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let mut second = Holder::new(&rig.socket(), "b-2");
    let terminals = rig.terminals(2);
    assert_eq!(rig.world.count("master"), 1, "no second question");
    assert_eq!(rig.world.count("install"), 1);
    assert_eq!(rig.world.count("carry"), 1, "one bridge for the account");
    assert_eq!(rig.world.count("route"), 2, "each call is still decided");

    // Each holder shows its own terminal and types into it.
    rig.world.bridge().write(&terminals[0], b"one");
    rig.world.bridge().write(&terminals[1], b"two");
    until("both shown", || {
        first.shown.bytes() == b"one" && second.shown.bytes() == b"two"
    });
    second.typed.write_all(b"x").expect("typed");
    until("the key at the second", || {
        rig.world.bridge().typed(&terminals[1]) == b"x"
    });
    assert!(rig.world.bridge().typed(&terminals[0]).is_empty());

    rig.world.bridge().exit(&terminals[0], Exit::Code(0));
    rig.world.bridge().exit(&terminals[1], Exit::Code(3));
    assert_eq!(first.outcome(), Outcome::Exit(0));
    assert_eq!(second.outcome(), Outcome::Exit(3));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_broken_bridge_is_made_again_and_the_terminal_goes_on_with_no_byte_twice() {
    let rig = Rig::new("broken");
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    rig.world.break_connection();
    // Written while nobody is attached, kept by the server.
    rig.world.bridge().write(&terminal, b"two");
    until("the bridge is made again", || rig.world.count("carry") == 2);
    until("the missed bytes", || holder.shown.bytes() == b"onetwo");
    rig.world.bridge().write(&terminal, b"three");
    until("the rest", || holder.shown.bytes() == b"onetwothree");

    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bridge_that_cannot_be_started_is_tried_again_and_a_server_that_speaks_no_version_is_given_up()
{
    // The first attempts fail: the terminal waits for the one that works.
    let rig = Rig::new("retry");
    rig.world.carry_fails.store(1, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    assert_eq!(rig.world.count("carry"), 2);
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
    drop(rig);

    // A server whose kablo speaks no version this build speaks: before anything
    // was shown, the plain ssh.
    let world = Fake::new(Bridge::new(Age::Current).speaking(8, 9));
    let rig = Rig::over("incompatible", world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    assert_eq!(holder.outcome(), Outcome::FallBack);
}

#[test]
fn a_holder_asking_for_a_terminal_again_gets_it_and_an_unknown_account_is_refused() {
    let rig = Rig::new("resume");
    let mut first = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"abc");
    until("shown", || first.shown.bytes() == b"abc");

    // The pane's program asks again, from where it was (its connection to the
    // application was lost and made again): the newer holder shows the terminal
    // and the older one is ended.
    let mut again = Holder::start(
        &rig.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    rig.world.bridge().write(&terminal, b"def");
    until("shown again", || again.shown.bytes() == b"def");
    assert_eq!(first.outcome(), Outcome::Exit(1));

    // An account bateri has no client for (it was restarted) cannot be served.
    let mut lost = Holder::start(
        &rig.socket(),
        "b-9",
        Target::Resume {
            account: "u@elsewhere:22".into(),
            offset: Some(0),
        },
    );
    assert_eq!(lost.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(again.outcome(), Outcome::Exit(0));
}

/// A bridge that ends because the far shell could not run kablo (its folder was removed on the
/// server): the next dial writes kablo again before it starts a bridge, and the pane is back. A
/// bridge that ends for the network does not.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_bridge_that_ends_for_a_missing_kablo_has_it_written_again_before_the_next_dial() {
    let rig = Rig::new("missing-kablo");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    assert_eq!(
        rig.world.count("refresh"),
        0,
        "an account that is up is not looked at"
    );

    // The network: the same dial, no renewal.
    rig.world.break_connection();
    until("the network's loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    rig.service.retry_account("u@rasp:22");
    until("the pane back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    assert_eq!(
        rig.world.count("refresh"),
        0,
        "a network is not a missing kablo"
    );

    // The far shell could not run kablo: it is written again first, and the pane is back.
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    rig.service.retry_account("u@rasp:22");
    until("kablo written again", || rig.world.count("refresh") == 1);
    until("the pane back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    rig.world.bridge().write(&terminal, b"two");
    until("the bytes go on", || holder.shown.bytes() == b"onetwo");

    // Mended: the next loss is the network's again.
    *rig.world.eof_cause.lock().expect("lock") = Cause::Dropped;
    rig.world.break_connection();
    rig.service.retry_account("u@rasp:22");
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.world.count("refresh"), 1, "not written over and over");
}

/// A kablo that is gone from a server this Mac keeps no terminal on is not written again where
/// the person is asked before bateri is put on a server: bateri was taken off it elsewhere (from
/// another computer, or through another port of the same account), and mending it would put it
/// back with nobody asked. The account is let go of; the next `ssh` is a first connection.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_kablo_gone_from_a_server_with_no_terminal_of_ours_is_not_written_again() {
    let rig = Rig::new("left-behind");
    let pane = asking_pane(&rig);
    *rig.world.consent.lock().expect("lock") = Consent::Granted;
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));

    // The setting asks, and this Mac believes bateri is there: the bridge's kablo is gone.
    *rig.world.consent.lock().expect("lock") = Consent::Known;
    rig.world.confirmed.store(false, Ordering::SeqCst);
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    let carried = rig.world.count("carry");
    rig.world.break_connection();
    rig.service.retry_account("u@rasp:22");
    until("the dial that would have mended it", || {
        rig.world.count("consent") == 1
    });
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.world.count("refresh"), 0, "nothing is written");
    assert_eq!(rig.world.count("carry"), carried, "and no bridge is made");

    // The account is gone: the next `ssh` is a first connection, looked at and asked about.
    let mut next = Holder::new(&rig.socket(), "b-2");
    until("the question", || rig.world.count("setup:asking") == 1);
    assert_eq!(rig.world.count("confirmed"), 1);
    assert_eq!(
        rig.world.count("install"),
        1,
        "the first one's, and no other"
    );
    rig.service.answer_setup(&pane, Answer::Plain);
    assert_eq!(next.outcome(), Outcome::FallBack);
}

/// A terminal of ours on that server is what a missing kablo is mended for, asked or not: its
/// program runs on, and the bridge is how it is reached.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_kablo_gone_from_a_server_that_keeps_a_terminal_of_ours_is_written_again_where_the_person_is_asked()
 {
    let rig = Rig::new("mended-known");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    *rig.world.consent.lock().expect("lock") = Consent::Known;
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    rig.service.retry_account("u@rasp:22");
    until("kablo written again", || rig.world.count("refresh") == 1);
    until("the pane back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
}

/// The terminals a removal ends cut the account's bridge and the removal deletes the kablo the
/// bridge runs: the dial after that finds no kablo and would write it again over the server
/// bateri is being taken off. Nothing is dialed or written for the account from the question's
/// yes until the removal ends — and a removal that failed leaves the account as any other whose
/// kablo is missing: written again.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_account_bateri_is_being_removed_from_is_not_dialed_or_written_until_the_removal_ends() {
    let rig = Rig::new("removing");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    rig.service.removing("u@rasp:22");
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    rig.service.retry_account("u@rasp:22");
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        rig.world.count("refresh"),
        0,
        "nothing is written to a server that is being taken off"
    );
    assert_eq!(
        rig.world.links().last(),
        Some(&(pane.clone(), PaneLink::Reconnecting)),
        "and no bridge is made"
    );

    // The removal failed half way: the account is served again, and the kablo it lost is written.
    rig.service.removal_failed("u@rasp:22");
    rig.service.retry_account("u@rasp:22");
    until("kablo written again", || rig.world.count("refresh") == 1);
    until("the pane back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
}

/// A pane that asks for a new terminal on a server whose kablo cannot be written is not left
/// waiting: after the dial that wrote it again and found nothing to run it falls back to a plain
/// `ssh`, which says why; the terminal is never made and the ledger has no row for it, and the
/// pane that waits for the terminal it had goes on waiting.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_new_terminal_does_not_wait_for_a_kablo_that_cannot_be_written() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "unwritable",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let kept = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || kept.shown.bytes() == b"one");

    // The folder is gone, and nothing can write it again.
    rig.world.refresh_fails.store(true, Ordering::SeqCst);
    rig.world.carry_fails_with(Some(io::ErrorKind::NotFound));
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });

    // A new terminal waits for the dial that is to mend it.
    let numbered = rig.world.count("number");
    let mut asked = Holder::new(&rig.socket(), "b-2");
    until("the new terminal was numbered", || {
        rig.world.count("number") == numbered + 1
    });
    assert!(
        asked
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "the first miss is mended by the next dial"
    );

    // That dial writes nothing (refused), runs into the same, and the pane is let go.
    rig.service.retry_account("u@rasp:22");
    assert_eq!(asked.outcome(), Outcome::FallBack);
    assert!(rig.world.count("refresh") >= 1);
    assert!(
        !rig.world
            .bridge()
            .has(&SessionId::new("b-2").expect("a name"))
    );
    assert_eq!(
        ledger.terminals_of("u@rasp:22"),
        std::slice::from_ref(&terminal)
    );

    // Another one, asked now, is told at once, not at the next failed attempt.
    let dials = rig.world.count("carry");
    let asked_at = Instant::now();
    let mut later = Holder::new(&rig.socket(), "b-3");
    assert_eq!(later.outcome(), Outcome::FallBack);
    assert!(
        asked_at.elapsed() < Duration::from_millis(1000),
        "{:?}",
        asked_at.elapsed()
    );

    // Being asked is a reason to look again, without waiting for the next attempt: a server that
    // is back serves the `ssh` after this one.
    let looked_by = Instant::now() + Duration::from_millis(800);
    while rig.world.count("carry") == dials && Instant::now() < looked_by {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        rig.world.count("carry") > dials,
        "the server was not looked at"
    );

    // The pane that had a terminal waits for it, as it always did, and has it back when the
    // server can be reached.
    assert!(
        kept.handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "a terminal that exists is waited for"
    );
    rig.world.refresh_fails.store(false, Ordering::SeqCst);
    rig.world.carry_fails_with(None);
    rig.service.retry_account("u@rasp:22");
    until("the pane back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    rig.world.bridge().write(&terminal, b"two");
    until("the bytes go on", || kept.shown.bytes() == b"onetwo");
    assert!(
        !rig.world
            .bridge()
            .has(&SessionId::new("b-2").expect("a name"))
    );
}

/// What a login file prints is not kablo speaking: a server that prints a welcome and then cannot
/// run kablo lets a new terminal go like one that prints nothing.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_login_that_prints_something_does_not_keep_a_new_terminal_waiting_for_a_missing_kablo() {
    let rig = Rig::new("missing-noise");
    let pane = pane_named(&rig.world);
    let kept = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || kept.shown.bytes() == b"one");

    rig.world.refresh_fails.store(true, Ordering::SeqCst);
    rig.world.carry_noise.store(true, Ordering::SeqCst);
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });

    let numbered = rig.world.count("number");
    let mut asked = Holder::new(&rig.socket(), "b-2");
    until("the new terminal was numbered", || {
        rig.world.count("number") == numbered + 1
    });
    rig.service.retry_account("u@rasp:22");
    assert_eq!(asked.outcome(), Outcome::FallBack);
}

/// However long a server could not keep kablo, it is written there at the dial after it can: the
/// pane that waits for its terminal has it back, nobody has to restart anything.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_server_that_could_not_keep_kablo_for_long_gets_it_when_it_can() {
    let rig = Rig::new("missing-long");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    rig.world.refresh_fails.store(true, Ordering::SeqCst);
    rig.world.carry_fails_with(Some(io::ErrorKind::NotFound));
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    until("written at every dial", || {
        rig.service.retry_account("u@rasp:22");
        rig.world.count("refresh") >= 5
    });

    rig.world.refresh_fails.store(false, Ordering::SeqCst);
    rig.world.refresh_mends.store(true, Ordering::SeqCst);
    until("the pane back", || {
        rig.service.retry_account("u@rasp:22");
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    rig.world.bridge().write(&terminal, b"two");
    until("the bytes go on", || holder.shown.bytes() == b"onetwo");
}

/// A server that cannot be reached three times in a row is one a new terminal does not wait
/// for, and one that is only taken up again (a pane that comes back after bateri was
/// restarted) does: the network may come back, and the terminal is there.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_new_terminal_gives_up_after_three_attempts_and_a_terminal_that_exists_does_not() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("three-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);

    // The pane comes back after a restart, with the server out of reach.
    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let attempts = world.count("carry");
    let again = Rig::kept("three-2", world.clone(), ledger.clone(), END_GRACE);
    let resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    let numbered = world.count("number");
    let mut asked = Holder::new(&again.socket(), "b-2");
    until("the new terminal was numbered", || {
        world.count("number") == numbered + 1
    });

    // Two failed attempts are not three.
    until("two attempts", || world.count("carry") >= attempts + 2);
    assert!(
        asked
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "waiting still"
    );
    // The third.
    again.service.retry_account("u@rasp:22");
    until("a third attempt", || world.count("carry") >= attempts + 3);
    assert_eq!(asked.outcome(), Outcome::FallBack);
    assert!(!world.bridge().has(&SessionId::new("b-2").expect("a name")));
    assert_eq!(
        ledger.terminals_of("u@rasp:22"),
        std::slice::from_ref(&terminal)
    );
    let asked_at = Instant::now();
    let mut later = Holder::new(&again.socket(), "b-4");
    assert_eq!(later.outcome(), Outcome::FallBack);
    assert!(
        asked_at.elapsed() < Duration::from_millis(2000),
        "told at once, not at the next attempt: {:?}",
        asked_at.elapsed()
    );

    // The terminal that exists is waited for and is shown when the network is back.
    assert!(
        resumed
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "waiting still"
    );
    world.carry_fails_with(None);
    again.service.retry_account("u@rasp:22");
    world.bridge().write(&terminal, b"def");
    until("the pane is back", || resumed.shown.bytes() == b"def");
    assert!(!world.bridge().has(&SessionId::new("b-2").expect("a name")));
}

/// A kablo that went missing, was written again and ran is a server that is well: when it goes
/// missing again, a new terminal waits for the repair as it did the first time, and is not let
/// go for the sake of the first one.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_kablo_that_goes_missing_again_after_it_was_mended_is_mended_again() {
    let rig = Rig::new("missing-twice");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;

    for round in 1..=2 {
        rig.world.break_connection();
        until("the loss told", || {
            rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
        });
        let mut asked = None;
        if round == 2 {
            let numbered = rig.world.count("number");
            asked = Some(Holder::new(&rig.socket(), "b-2"));
            until("the new terminal was numbered", || {
                rig.world.count("number") == numbered + 1
            });
        }
        rig.service.retry_account("u@rasp:22");
        until("kablo written again", || {
            rig.world.count("refresh") == round
        });
        until("the pane back", || {
            rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
        });
        rig.world.bridge().write(&terminal, b"+");
        until("the bytes go on", || {
            holder.shown.bytes().len() == 3 + round
        });
        if asked.is_some() {
            until("the new terminal exists", || {
                rig.world
                    .bridge()
                    .has(&SessionId::new("b-2").expect("a name"))
            });
        }
    }
}

/// The counter of a server is being asked when the server is given up on: the terminal that was
/// to be made on it is not made after that, the pane is let go at once and not at the next
/// attempt.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_new_terminal_whose_server_is_given_up_on_while_it_is_numbered_is_let_go() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("numbered-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);

    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let again = Rig::kept("numbered-2", world.clone(), ledger.clone(), END_GRACE);
    let _resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    let attempts = world.count("carry");
    *world.number_takes.lock().expect("lock") = Duration::from_millis(2500);
    let numbered = world.count("number");
    let mut asked = Holder::new(&again.socket(), "b-2");
    until("the counter is being asked", || {
        world.count("number") == numbered + 1
    });

    // While it is, the attempts that do not reach the server are three.
    again.service.retry_account("u@rasp:22");
    until("an attempt", || world.count("carry") > attempts + 1);
    again.service.retry_account("u@rasp:22");
    until("an attempt", || world.count("carry") > attempts + 2);
    again.service.retry_account("u@rasp:22");
    until("an attempt", || world.count("carry") > attempts + 3);
    let counted = Instant::now();
    assert_eq!(asked.outcome(), Outcome::FallBack);
    assert!(
        counted.elapsed() < Duration::from_millis(3500),
        "{:?}",
        counted.elapsed()
    );
    assert!(!world.bridge().has(&SessionId::new("b-2").expect("a name")));
    assert_eq!(
        ledger.terminals_of("u@rasp:22"),
        std::slice::from_ref(&terminal)
    );
}

/// A kablo that could not be run, and then a network that is down: the pane that waits is not
/// kept for the first miss for ever (it waited for the dial that would mend it, and that dial
/// found the network down), and what counts is the attempts that did not reach the server, not
/// the connection that was lost to begin with.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_missing_kablo_then_a_network_that_is_down_lets_a_new_terminal_go_after_three_attempts() {
    let rig = Rig::new("missing-then-down");
    let pane = pane_named(&rig.world);
    let kept = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || kept.shown.bytes() == b"one");

    // The far shell could not run kablo, and nothing can be reached for the dials that follow.
    rig.world.refresh_fails.store(true, Ordering::SeqCst);
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    *rig.world.eof_cause.lock().expect("lock") = Cause::Missing;
    rig.world.break_connection();
    until("the loss told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
    });
    let numbered = rig.world.count("number");
    let mut asked = Holder::new(&rig.socket(), "b-2");
    until("the new terminal was numbered", || {
        rig.world.count("number") == numbered + 1
    });

    // The connection that was lost is not an attempt that failed: two dials are not three.
    let attempts = rig.world.count("carry");
    rig.service.retry_account("u@rasp:22");
    until("a first attempt", || rig.world.count("carry") > attempts);
    rig.service.retry_account("u@rasp:22");
    until("a second attempt", || {
        rig.world.count("carry") > attempts + 1
    });
    assert!(
        asked
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "two attempts are not three"
    );
    rig.service.retry_account("u@rasp:22");
    assert_eq!(asked.outcome(), Outcome::FallBack);
    assert!(
        kept.handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished()),
        "a terminal that exists is waited for"
    );
}

/// The account of a ledger (bateri was closed when the folder of kablo was removed) comes back
/// the way an account that was up does: the first dial finds nothing to run, the next writes
/// kablo again, and the pane that waited for its terminal has it.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_account_the_ledger_brings_back_mends_a_missing_kablo_before_its_pane_is_shown() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    pane_named(&world);
    let first = Rig::kept("ledger-missing-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);

    // The folder was removed while bateri was closed; writing kablo again mends it.
    world.carry_fails_with(Some(io::ErrorKind::NotFound));
    world.refresh_mends.store(true, Ordering::SeqCst);
    let again = Rig::kept("ledger-missing-2", world.clone(), ledger.clone(), END_GRACE);
    let resumed = Holder::start(
        &again.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    until("kablo written again", || world.count("refresh") == 1);
    world.bridge().write(&terminal, b"def");
    until("the pane is back", || resumed.shown.bytes() == b"def");
}

#[test]
fn a_terminal_is_taken_up_again_only_by_the_pane_that_showed_it() {
    let rig = Rig::new("owner");
    let pane = pane_named(&rig.world);
    let first = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"abc");
    until("shown", || first.shown.bytes() == b"abc");

    // A process of another pane says the names of this terminal and its account
    // (they are in the process list): it is refused, and the pane that has the
    // terminal still has it.
    let other = PaneUuid::parse("1a2b3c4d-5e6f-4a1b-8c9d-0e1f2a3b4c5d").expect("a canonical uuid");
    rig.world.info.lock().expect("lock").tab = Some(other.clone());
    let mut taker = Holder::start(
        &rig.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    assert_eq!(taker.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    assert!(rig.service.shown(&other).is_none());
    assert_eq!(
        rig.service.shown(&pane).map(|shown| shown.terminal),
        Some(terminal.clone())
    );
    rig.world.bridge().write(&terminal, b"def");
    until("the pane goes on", || first.shown.bytes() == b"abcdef");

    // The pane itself asking again (its connection to the application was made
    // again) is served.
    rig.world.info.lock().expect("lock").tab = Some(pane.clone());
    let mut again = Holder::start(
        &rig.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(6),
        },
    );
    rig.world.bridge().write(&terminal, b"ghi");
    until("shown again", || again.shown.bytes() == b"ghi");
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(again.outcome(), Outcome::Exit(0));
}

/// A terminal the ledger names a pane for is that pane's alone; once the ledger lets go of it
/// (the application does when a person picks it from the list of those nobody shows — the pane
/// the row names may be one that is gone) another pane takes it up.
#[test]
fn a_terminal_the_ledger_let_go_of_is_taken_up_by_another_pane() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "released",
        Fake::new(Bridge::new(Age::Current)),
        Arc::clone(&ledger),
        END_GRACE,
    );
    let _first = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    let gone = PaneUuid::parse("1a2b3c4d-5e6f-4a1b-8c9d-0e1f2a3b4c5d").expect("a canonical uuid");
    ledger.shown(ACCOUNT, &agent, Some(&gone));
    let wants = || Target::Resume {
        account: ACCOUNT.into(),
        offset: Some(0),
    };

    // A pane of another identity is refused while the ledger names the first.
    rig.world.info.lock().expect("lock").tab = Some(pane_named(&rig.world));
    let mut refused = Holder::start(&rig.socket(), "agent-1", wants());
    assert_eq!(refused.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));

    ledger.gone(ACCOUNT, &agent);
    let taker = Holder::start(&rig.socket(), "agent-1", wants());
    rig.world.bridge().write(&agent, b"mine");
    until("the pane that took it is shown it", || {
        String::from_utf8_lossy(&taker.shown.bytes()).contains("mine")
    });
    assert!(
        ledger.pane_of(ACCOUNT, &agent).is_some(),
        "and the ledger names the pane that shows it now"
    );
}

#[test]
fn the_socket_is_the_users_and_goes_with_the_service() {
    let rig = Rig::new("socket");
    let socket = rig.socket();
    let mode = std::fs::metadata(&socket).expect("the socket");
    assert!(std::os::unix::fs::FileTypeExt::is_socket(&mode.file_type()));
    assert!(UnixStream::connect(&socket).is_ok());
    // A directory that is not private is not bound in.
    let open = PathBuf::from(format!("/tmp/bt-svc-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&open);
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(&open)
        .expect("dir");
    assert!(
        Service::start(
            &open,
            Fake::new(Bridge::new(Age::Current)),
            Arc::new(Ledger::memory())
        )
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&open);
    rig.service.stop();
    assert!(!socket.exists());
}

/// A pane's identity for the lookup to answer with.
fn pane_named(world: &Fake) -> PaneUuid {
    let pane = PaneUuid::parse("0f3c1a52-7d0e-4c1b-9b57-2f7a8c4d6e10").expect("a canonical uuid");
    {
        let mut info = world.info.lock().expect("lock");
        info.tab = Some(pane.clone());
        info.rows = true;
    }
    pane
}

fn saying(program: &str) -> kablo_proto::v1::TerminalState {
    let mut state = kablo_proto::v1::TerminalState::default();
    state.program = Some(program.as_bytes().to_vec());
    state
}

#[test]
fn a_pane_is_found_by_the_terminal_it_shows_with_the_program_in_front() {
    let rig = Rig::new("shown");
    let pane = pane_named(&rig.world);
    assert_eq!(rig.service.shown(&pane), None, "nothing is shown yet");
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    let shown = rig.service.shown(&pane).expect("shown");
    assert_eq!(shown.account, "u@rasp:22");
    assert_eq!(shown.host, "rasp");
    assert_eq!(shown.terminal, terminal);
    assert_eq!(shown.running(), None, "no word from the server yet");

    // A program in front, named with the server it runs on.
    rig.world.bridge().set_state(&terminal, saying("npm"));
    until("the program in front", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.running().as_deref() == Some("npm on rasp"))
    });
    // The shell back in front (a login shell is named with a dash).
    rig.world.bridge().set_state(&terminal, saying("-zsh"));
    until("the shell in front", || {
        rig.service.shown(&pane).is_some_and(|shown| {
            shown.program.as_deref() == Some("-zsh") && shown.running().is_none()
        })
    });
    // A pane the service never heard of shows nothing.
    let other = PaneUuid::parse("5a7e9c40-1b2d-4e3f-8a6b-0c9d1e2f3a4b").expect("a uuid");
    assert_eq!(rig.service.shown(&other), None);

    // The terminal ending lets go of the pane.
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
    until("the pane let go of", || rig.service.shown(&pane).is_none());
}

/// The pane's icon is the kind of the program in front, so it is told when the **kind** is
/// another, not when the name is: the server of an older kablo says `2.1.296` for Claude Code, a
/// newer one `claude` (both are in the world), and neither is a reason to redraw when it is the
/// same nothing — and the terminal that appears with a program already in front, or goes, is one.
#[test]
fn a_pane_is_told_when_the_kind_of_the_program_in_front_changes_and_not_its_name() {
    let rig = Rig::new("fronted");
    let pane = pane_named(&rig.world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert_eq!(rig.world.fronted(), 0, "the server has not said");

    // A program the table knows comes in front: the kind is another.
    rig.world.bridge().set_state(&terminal, saying("npm"));
    until("told of npm", || rig.world.fronted() == 1);
    assert_eq!(
        rig.service.shown(&pane).and_then(|shown| shown.kind()),
        Some(Kind::Task)
    );
    // The program Claude Code is, by the name a newer kablo gives it.
    rig.world.bridge().set_state(&terminal, saying("claude"));
    until("told of claude", || rig.world.fronted() == 2);
    assert_eq!(
        rig.service.shown(&pane).and_then(|shown| shown.kind()),
        Some(Kind::Agent(Agent::ClaudeCode))
    );
    // The file's version number is what an older kablo says: no kind, so the server's icon
    // returns — told once, and the next such name is not news.
    rig.world.bridge().set_state(&terminal, saying("2.1.296"));
    until("told of the version", || rig.world.fronted() == 3);
    assert_eq!(rig.service.shown(&pane).and_then(|s| s.kind()), None);
    rig.world.bridge().set_state(&terminal, saying("node"));
    until("the name", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.program.as_deref() == Some("node"))
    });
    // Both are no kind: the second is not news, whatever the first was.
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        rig.world.fronted(),
        3,
        "a name no one knows for one is no news"
    );
    rig.world.bridge().set_state(&terminal, saying("vim"));
    until("told of vim", || rig.world.fronted() == 4);
    rig.world.bridge().set_state(&terminal, saying("-zsh"));
    // The shell back in front is the server's icon as well.
    until("told of the shell", || rig.world.fronted() == 5);

    // A terminal that goes with a program in front is told too: the pane is the server's again.
    rig.world.bridge().set_state(&terminal, saying("htop"));
    until("told of htop", || rig.world.fronted() == 6);
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
    until("told it went", || rig.world.fronted() == 7);
    assert!(rig.service.shown(&pane).is_none());
}

/// The server's first word on what is in front of a terminal is news even for a program no
/// table knows: a pane handed over with a program's view over the terminal waits for it to know
/// whether the program is still there. After it, such a name is no news again.
#[test]
fn a_pane_is_told_the_servers_first_word_on_its_terminal_whatever_the_program() {
    let rig = Rig::new("first-word");
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert_eq!(rig.world.fronted(), 0, "the server has not said");

    rig.world.bridge().set_state(&terminal, saying("dockerpen"));
    until("told of the first word", || rig.world.fronted() == 1);
    assert_eq!(rig.service.shown(&pane).and_then(|s| s.kind()), None);
    rig.world.bridge().set_state(&terminal, saying("node"));
    until("the name", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.program.as_deref() == Some("node"))
    });
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        rig.world.fronted(),
        1,
        "a second name no one knows is no news"
    );
}

#[test]
fn a_program_name_is_shown_without_the_controls_the_server_sent() {
    let rig = Rig::new("clean");
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world
        .bridge()
        .set_state(&terminal, saying("vim\x1b[2J\n"));
    until("the name", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.program.is_some())
    });
    let shown = rig.service.shown(&pane).expect("shown");
    assert_eq!(shown.program.as_deref(), Some("vim[2J"));
}

#[test]
fn closing_a_pane_hangs_its_terminal_up_and_kills_it_when_it_stays() {
    let rig = Rig::graced(
        "end",
        Fake::new(Bridge::new(Age::Current).stubborn()),
        Duration::from_millis(300),
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    rig.service.end(&pane);
    until("the hang-up", || {
        rig.world.bridge().terminated(&terminal) == Some(false)
    });
    // Still there after the grace: the kill follows.
    until("the kill", || {
        rig.world.bridge().terminated(&terminal) == Some(true)
    });
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_that_goes_by_itself_after_the_hang_up_is_not_killed() {
    let rig = Rig::graced(
        "end-went",
        Fake::new(Bridge::new(Age::Current)),
        Duration::from_millis(300),
    );
    let pane = pane_named(&rig.world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    rig.service.end(&pane);
    until("the hang-up", || {
        rig.world.bridge().terminated(&terminal) == Some(false)
    });
    // The shell took the hang-up and went.
    rig.world.bridge().exit(&terminal, Exit::Code(129));
    assert_eq!(holder.outcome(), Outcome::Exit(129));
    thread::sleep(Duration::from_millis(900));
    assert_eq!(
        rig.world.bridge().terminated(&terminal),
        Some(false),
        "nothing was left to kill"
    );
}

#[test]
fn a_pane_that_shows_nothing_ends_nothing_and_a_pane_is_ended_once() {
    let rig = Rig::graced(
        "end-none",
        Fake::new(Bridge::new(Age::Current)),
        Duration::from_secs(60),
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    let other = PaneUuid::parse("5a7e9c40-1b2d-4e3f-8a6b-0c9d1e2f3a4b").expect("a uuid");
    rig.service.end(&other);
    // The loop has seen the first request before the second, and the fake
    // records only the last word about a terminal: ask twice, see one.
    rig.service.end(&pane);
    rig.service.end(&pane);
    until("the hang-up", || {
        rig.world.bridge().terminated(&terminal) == Some(false)
    });
    thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.world.bridge().terminated(&terminal), Some(false));
}

/// Leave Running: the pane closes and the terminal is not asked to end — not at once, not after the
/// grace — and the ledger lets go of it, so that no quit and no launch after a crash ends it; with
/// the pane's holder gone it is in the background, and a pane that shows it again writes it back.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_left_running_is_not_ended_and_the_ledger_forgets_it() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "leave",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        Duration::from_millis(300),
    );
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert!(
        ledger.keeps(ACCOUNT, &terminal),
        "a shown terminal is in the ledger"
    );

    // Said before the pane's program is signalled; then the holder goes with the pane.
    rig.service.leave(&pane);
    until("the ledger lets go", || ledger.terminals().is_empty());
    let Holder { handle, typed, .. } = holder;
    drop(typed);
    until("in the background", || {
        background_names(&rig) == [terminal.as_str().to_owned()]
    });
    if let Some(handle) = handle {
        let _ = handle.join();
    }

    // Past the grace a hang-up would have been followed by a kill: nothing was asked at all.
    thread::sleep(Duration::from_millis(900));
    assert_eq!(rig.world.bridge().terminated(&terminal), None);
    assert!(rig.world.bridge().has(&terminal), "it runs on");
    assert!(ledger.terminals().is_empty(), "and no row names it");

    // Shown by a pane again, it is written back and leaves the background.
    let _again = Holder::start(
        &rig.socket(),
        terminal.as_str(),
        Target::Resume {
            account: ACCOUNT.to_owned(),
            offset: Some(0),
        },
    );
    until("written back", || ledger.keeps(ACCOUNT, &terminal));
    until("out of the background", || {
        rig.service.background(ACCOUNT).is_empty()
    });
}

/// Only the pane that was asked about: another pane's terminal keeps its row, and a pane that
/// shows nothing leaves nothing.
#[test]
fn leaving_a_pane_running_touches_no_other_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "leave-other",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    let other = PaneUuid::parse("5a7e9c40-1b2d-4e3f-8a6b-0c9d1e2f3a4b").expect("a uuid");
    rig.service.leave(&other);
    // The loop has seen the first request before this probe round trip.
    rig.service.refresh_background();
    thread::sleep(Duration::from_millis(200));
    assert!(ledger.keeps(ACCOUNT, &terminal));
    assert!(rig.service.shown(&pane).is_some());
}

#[test]
fn a_new_terminal_starts_in_the_folder_the_pane_lookup_names() {
    let rig = Rig::new("folder");
    pane_named(&rig.world);
    rig.world.info.lock().expect("lock").directory = Some("/srv/app".into());
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    let argv = rig
        .world
        .bridge()
        .argv_of(&terminal)
        .expect("started")
        .to_vec();
    assert_eq!(
        argv[2],
        ssh_wrap::boot_in(Some("/srv/app")).as_bytes(),
        "the bootstrap that goes to /srv/app"
    );
    assert_ne!(argv[2], ssh_wrap::boot_in(None).as_bytes());
}

/// A pane that was opened for a program: its terminal runs those words, and not the bootstrap,
/// and a pane that was not still gets the bootstrap.
#[test]
fn a_new_terminal_of_a_pane_opened_for_a_program_runs_that_program() {
    let words: Vec<String> = [
        "sh",
        "-c",
        "exec \"$0\" \"$@\"",
        "textpen",
        "+12",
        "/srv/app/main.rs",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect();
    let rig = Rig::new("program");
    pane_named(&rig.world);
    {
        let mut info = rig.world.info.lock().expect("lock");
        info.directory = Some("/srv/app".into());
        info.program = Some(words.clone());
    }
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    let argv = rig
        .world
        .bridge()
        .argv_of(&terminal)
        .expect("started")
        .to_vec();
    let expected: Vec<Vec<u8>> = words.iter().map(|word| word.as_bytes().to_vec()).collect();
    assert_eq!(argv, expected);
    // A program's terminal is started again only while the program has said how to be brought
    // back, and then by kablo itself: no shell takes it.
    // The bridge's lock is taken for one look at a time: its threads need it to hear the request.
    until("told how to keep it", || {
        rig.world.bridge().kept(&terminal).is_some()
    });
    let spec = rig.world.bridge().kept(&terminal).cloned().expect("kept");
    assert!(spec.only_resume && !spec.takes_resume, "{spec:?}");
    assert_eq!(spec.program, Some(kablo_proto::v1::ProgramEnd::Closes));
    assert_eq!(spec.cwd, None);
}

/// A saved pane that closes with its terminal does not know whether a shell or a program's own
/// words run there: it says nothing of how to start it again, so what the server was told when
/// the terminal was first shown stands.
#[test]
fn a_pane_that_cannot_say_what_runs_in_it_says_nothing_of_how_to_start_it_again() {
    let rig = Rig::new("keep-unsaid");
    pane_named(&rig.world);
    {
        let mut info = rig.world.info.lock().expect("lock");
        info.program_only = true;
        info.keep_unsaid = true;
    }
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    let unsaid = terminal.clone();
    // A second terminal says it as usual, behind the first on the same hub: once that is heard,
    // the first one's would have been.
    {
        let mut info = rig.world.info.lock().expect("lock");
        info.program_only = false;
        info.keep_unsaid = false;
    }
    let _second = Holder::new(&rig.socket(), "b-2");
    let terminal = rig.terminals(2).remove(1);
    until("told how to keep the second", || {
        rig.world.bridge().kept(&terminal).is_some()
    });
    assert!(rig.world.bridge().kept(&unsaid).is_none());
}

/// The request is the words and the folder, whatever else a pane says of itself.
#[test]
fn a_program_session_is_the_words_and_the_folder() {
    let words = vec!["prog".to_owned(), "/a b".to_owned()];
    let spec = program_session(&words, Some("/srv/app"));
    assert_eq!(spec.argv, [b"prog".to_vec(), b"/a b".to_vec()]);
    assert_eq!(spec.cwd.as_deref(), Some(b"/srv/app".as_slice()));
    assert_eq!(program_session(&words, None).cwd, None);
    // Its first questions are kept for the pane that asked for it.
    assert_eq!(spec.wait_for_client, Some(crate::open_with::CLIENT_WAIT_MS));
    // And a program somebody asked for, which ends with its terminal: kablo looks for it first.
    assert_eq!(spec.program, Some(kablo_proto::v1::ProgramEnd::Closes));
}

/// A plain pane's terminal on a server keeps its first questions for the pane: the shell asks the
/// moment it starts, a round trip before the pane can have attached, and what a terminal nobody is
/// attached to answers is a plainer terminal's.
#[test]
fn a_plain_panes_terminal_keeps_its_first_questions_for_the_pane() {
    let rig = Rig::new("first-questions");
    pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    assert_eq!(
        rig.world.bridge().wait_for_client_of(&terminal),
        Some(crate::open_with::CLIENT_WAIT_MS)
    );
}

/// The dock's tier is the settings' (`[shell] integration`): `"blocks"` reaches a new terminal as
/// `BATERI_DOCK=off` in its environment, the dock leaves the environment as it is — the
/// shells there read it, and `bateri` hands it to the terminals it opens. `completion_list`
/// goes the same way, as `BATERI_COMPLETE=off`.
#[test]
fn a_new_terminal_gets_the_dock_tier_the_settings_say() {
    for (name, dock, list, expected) in [
        ("tier-dock", true, true, Vec::new()),
        ("tier-blocks", false, true, vec![("BATERI_DOCK", "off")]),
        ("tier-list", true, false, vec![("BATERI_COMPLETE", "off")]),
    ] {
        let rig = Rig::new(name);
        pane_named(&rig.world);
        rig.world.dock.store(dock, Ordering::SeqCst);
        rig.world.completion_list.store(list, Ordering::SeqCst);
        let _holder = Holder::new(&rig.socket(), "b-1");
        let terminal = rig.terminals(1).remove(0);
        let env = rig
            .world
            .bridge()
            .env_of(&terminal)
            .expect("started")
            .to_vec();
        let env: Vec<(String, String)> = env
            .into_iter()
            .map(|(name, value)| {
                (
                    String::from_utf8(name).expect("text"),
                    String::from_utf8(value).expect("text"),
                )
            })
            .collect();
        let expected: Vec<(String, String)> = expected
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        assert_eq!(env, expected, "dock: {dock}, list: {list}");
    }
}

/// The panes' connection: told once per change, from a first connection that
/// is not a lost one to a lost one that comes back by a clock the user skips.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_is_told_when_its_connection_goes_and_comes_back_and_not_once_per_attempt() {
    let rig = Rig::new("passive");
    let pane = pane_named(&rig.world);
    // The first connection fails once before it works: the terminal is not
    // shown yet, the pane is waiting for its first connection and is not passive.
    rig.world.carry_fails.store(1, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    until("the pane found live", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link == PaneLink::Live)
    });
    assert_eq!(
        rig.world.links(),
        [],
        "a first connection is not a lost one"
    );
    // A wake from sleep and a ⏎ on a connection that is up change nothing about
    // how the pane looks: the pulse is answered and nobody is told.
    rig.service.wake();
    rig.service.retry(&pane);

    // The network goes with the connection.
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });
    assert_eq!(
        rig.service.shown(&pane).map(|shown| shown.link),
        Some(PaneLink::Reconnecting)
    );
    // The pauses (1 s, 2 s) go by with the attempts failing: no news in them.
    let attempts = rig.world.count("carry");
    until("two more attempts", || {
        rig.world.count("carry") >= attempts + 2
    });
    assert_eq!(rig.world.links().len(), 1, "an attempt is not news");

    // The network is back, and the user does not wait out the next pause (4 s).
    rig.world.carry_fails_with(None);
    let asked = Instant::now();
    rig.service.retry(&pane);
    until("the pane told it is back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "try now skips the pause: {:?}",
        asked.elapsed()
    );
    rig.world.bridge().write(&terminal, b"two");
    until("the bytes go on", || holder.shown.bytes() == b"onetwo");
    assert_eq!(rig.world.links().len(), 2);
    // What a program's view over the pane waits for: one return in all that, not
    // one for every attempt that failed on the way (the pane starts the view
    // again at each told return and at no other word).
    let mut stood = PaneLink::Live;
    let mut returns = 0;
    for (_, told) in rig.world.links() {
        returns += usize::from(stood.comes_back(told));
        stood = told;
    }
    assert_eq!(returns, 1, "the connection came back once");

    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

/// "Live" is the terminal back on the connection and not the connection alone: while the server
/// has not served the terminal the pane stays passive, and what is written the moment it is told
/// otherwise arrives. A program's view is offered to its program at that very moment.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_is_told_its_terminal_is_back_only_when_what_it_writes_arrives() {
    let rig = Rig::new("back");
    let pane = pane_named(&rig.world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found live", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link == PaneLink::Live)
    });

    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });

    // The connection comes back and the server will not serve the terminal yet.
    rig.world.bridge().refuse_attaches(&terminal, 1);
    let attaches = rig.world.bridge().attaches(&terminal).len();
    rig.world.carry_fails_with(None);
    rig.service.retry(&pane);
    until("the attach refused", || {
        rig.world.bridge().attaches(&terminal).len() > attaches
    });
    assert_eq!(
        rig.world.links(),
        [(pane.clone(), PaneLink::Reconnecting)],
        "a connection with the terminal not on it is not a terminal that is back"
    );

    until("the pane told it is back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    assert_eq!(rig.world.links().len(), 2, "one return in all that");
    holder.typed.write_all(b"welcome").expect("typed");
    until("what is written at the edge to arrive", || {
        rig.world.bridge().typed(&terminal) == b"welcome"
    });

    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
}

/// A screen that is back is the one edge a program's view is started again at: from
/// every passive state to live, and from nothing else.
#[test]
fn a_screen_is_back_only_when_a_passive_one_goes_live() {
    use PaneLink::{Connecting, Live, NeedsLogin, Reconnecting, Taken};
    for passive in [Reconnecting, NeedsLogin, Taken] {
        assert!(passive.comes_back(Live), "{passive:?} to live");
        for other in [Reconnecting, NeedsLogin, Taken, Connecting] {
            assert!(!passive.comes_back(other), "{passive:?} to {other:?}");
        }
    }
    // The first connection was never lost, and live to live is no change.
    assert!(!Connecting.comes_back(Live));
    assert!(!Live.comes_back(Live));
    for to in [Reconnecting, NeedsLogin, Taken, Connecting] {
        assert!(!Live.comes_back(to), "live to {to:?}");
    }
}

/// Only the server's own word that the shell is in front lets the pane speak to the shell
/// on its own: not a program, not a name it has not given, not a terminal another computer
/// may have run a program in.
#[test]
fn the_shell_is_spoken_to_on_its_own_only_when_the_server_says_it_is_in_front() {
    let shown = |program: Option<&str>| Shown {
        account: "u@rasp:22".into(),
        host: "rasp".into(),
        argv: vec!["ssh".into(), "rasp".into()],
        terminal: SessionId::new("t35").expect("an id"),
        program: program.map(str::to_owned),
        program_fresh: true,
        link: PaneLink::Live,
        taken_by: None,
    };
    for shell in ["zsh", "-zsh", "bash", "fish"] {
        assert!(shown(Some(shell)).shell_in_front(), "{shell}");
    }
    assert!(
        !Shown {
            program_fresh: false,
            ..shown(Some("bash"))
        }
        .shell_in_front(),
        "said before the connection went: a program may have been started since"
    );
    for other in ["vim", "npm", "python3", "sudo", ""] {
        assert!(!shown(Some(other)).shell_in_front(), "{other:?}");
    }
    assert!(!shown(None).shell_in_front(), "the server has not said");
}

/// The computer waking up is the same as the user asking, for every account.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn waking_dials_the_accounts_that_wait_for_their_pause() {
    let rig = Rig::new("wake");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });
    let attempts = rig.world.count("carry");
    until("two more attempts", || {
        rig.world.count("carry") >= attempts + 2
    });

    rig.world.carry_fails_with(None);
    let woke = Instant::now();
    rig.service.wake();
    until("the pane told it is back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    assert!(
        woke.elapsed() < Duration::from_secs(3),
        "{:?}",
        woke.elapsed()
    );
}

/// A login nobody saved: nothing is tried until the user says so, and the user
/// saying so with the login still missing asks once and waits again.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_login_nobody_saved_waits_for_the_user_and_tries_nothing_meanwhile() {
    let rig = Rig::new("login");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    rig.world
        .carry_fails_with(Some(io::ErrorKind::PermissionDenied));
    rig.world.break_connection();
    until("the pane told it needs a login", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Reconnecting))
            || rig.world.links().last() == Some(&(pane.clone(), PaneLink::NeedsLogin))
    });
    until("it needs a login", || {
        rig.service.shown(&pane).map(|shown| shown.link) == Some(PaneLink::NeedsLogin)
    });
    let attempts = rig.world.count("carry");
    // No clock runs: the pauses of a network that is down would have tried again.
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(
        rig.world.count("carry"),
        attempts,
        "nothing is tried meanwhile"
    );

    // ⏎ without the login in place: one try, and the wait again.
    rig.service.retry(&pane);
    until("the one try", || rig.world.count("carry") == attempts + 1);
    until("waiting again", || {
        rig.service.shown(&pane).map(|shown| shown.link) == Some(PaneLink::NeedsLogin)
    });
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.world.count("carry"), attempts + 1);

    // Logged in (the master is up): the account dials and the pane is live.
    rig.world.carry_fails_with(None);
    rig.service.retry_account("u@rasp:22");
    until("the pane told it is back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    rig.world.bridge().write(&terminal, b"two");
    until("the bytes go on", || holder.shown.bytes() == b"onetwo");
}

/// The bridge's process says why it ended: a refused login is a wait for the
/// user, a key that is not the trusted one ends the terminal's pane for good.
#[test]
fn a_bridge_that_ends_for_its_login_or_its_key_says_so() {
    let rig = Rig::new("cause");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");

    *rig.world.eof_cause.lock().expect("lock") = Cause::LoginNeeded;
    rig.world.break_connection();
    until("it needs a login", || {
        rig.service.shown(&pane).map(|shown| shown.link) == Some(PaneLink::NeedsLogin)
    });
    drop(rig);

    // The key: the pane's terminal is let go of with a line, and a pane that
    // was waiting is not left waiting.
    let rig = Rig::new("key");
    let pane = pane_named(&rig.world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    *rig.world.eof_cause.lock().expect("lock") = Cause::Refused;
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    let outcome = holder.outcome();
    assert!(matches!(outcome, Outcome::Exit(_)), "{outcome:?}");
    until("the pane let go of", || rig.service.shown(&pane).is_none());
    let links = rig.world.links();
    assert!(
        links.last().is_none_or(|(_, link)| *link == PaneLink::Live),
        "{links:?}"
    );
}

/// A pane that goes while it waits is told it waits for nothing.
#[test]
fn a_pane_that_goes_while_it_waits_is_not_left_dimmed() {
    let rig = Rig::new("gone");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });
    // The pane's program goes (its terminal hangs up).
    let Holder { handle, typed, .. } = holder;
    drop(typed);
    until("the pane let go of", || rig.service.shown(&pane).is_none());
    until("told it waits for nothing", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

// ─── what outlives the process ───────────────────────────────────────────

/// A terminal the first bateri made is shown again by the next one, which has nothing but the
/// ledger: no route, no master, no install — only the bridge — and the holder's pane is
/// found by the server's account as it always was.
#[test]
fn a_restarted_bateri_shows_the_terminal_the_one_before_made() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let pane = pane_named(&world);
    let first = Rig::kept("again-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    // The server is told how to start it again, without a directory: it knows its own.
    let kept_and_revived = |terminal: &SessionId| {
        let bridge = world.bridge();
        let spec = bridge.kept(terminal).expect("told how to keep it");
        assert!(spec.cwd.is_none() && !spec.argv.is_empty(), "{spec:?}");
        // Its shell brings back the program that said how.
        assert!(spec.takes_resume && !spec.only_resume, "{spec:?}");
        let (_, view) = bridge.attaches(terminal).pop().expect("an attach");
        assert!(view.expect("a view").revive, "one that sleeps is started");
    };
    kept_and_revived(&terminal);

    // Written down from the request: the account with the way to reach it, the terminal
    // with the pane.
    let known = ledger
        .known("u@rasp:22")
        .expect("the account is remembered");
    assert_eq!(known.argv, ["ssh", "rasp"]);
    assert_eq!(known.version, "0.2.0");
    assert!(ledger.keeps("u@rasp:22", &terminal));
    let shown = first.service.shown(&pane).expect("the pane shows it");
    assert_eq!(
        shown.argv,
        ["ssh", "rasp"],
        "what a restored pane's pipe carries"
    );

    // bateri goes (the holder is kept by its holder process and waits); another one
    // comes with nothing of the first but the ledger.
    first.service.stop();
    drop(first);
    let before = world.log().len();
    let second = Rig::kept("again-2", world.clone(), ledger.clone(), END_GRACE);
    let mut again = Holder::start(
        &second.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("shown again, from where it was", || {
        again.shown.bytes() == b"def"
    });
    // Told and asked again, and it is the one terminal: no second one was made.
    kept_and_revived(&terminal);
    assert_eq!(
        world.log()[before..],
        ["pane", "refresh", "carry"],
        "no route, no master, no install: the ledger knew the server; the one look every \
         connection has is the first dial's"
    );
    assert!(second.service.shown(&pane).is_some());
    world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(again.outcome(), Outcome::Exit(0));
    until("forgotten once it ended", || {
        ledger.known("u@rasp:22").is_none()
    });
}

/// An account the ledger remembers at another release of kablo than the one this
/// computer brings is renewed on the server before its bridge is made, and is known at the
/// new release from then on, in the ledger too — whatever the bridge then does.
fn the_old_release(ledger: &Ledger) {
    ledger.remember(
        &host("u@rasp:22"),
        &Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.1.0".into(),
            path: ".local/share/bateri/kablo/0.1.0/kablo".into(),
            fresh: false,
            census: None,
        },
    );
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_restarted_bateri_renews_the_kablo_its_ledger_remembers_before_it_dials() {
    let ledger = Arc::new(Ledger::memory());
    // The terminal runs under the relay of the release before.
    let world = Fake::new(Bridge::new(Age::Old));
    let first = Rig::kept("renew-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    assert_eq!(
        world.count("refresh"),
        0,
        "an account made now is of today's release"
    );
    first.service.stop();
    drop(first);
    the_old_release(&ledger);

    let before = world.log().len();
    let second = Rig::kept("renew-2", world.clone(), ledger.clone(), END_GRACE);
    let again = Holder::start(
        &second.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("shown again, from where it was", || {
        again.shown.bytes() == b"def"
    });
    assert_eq!(
        world.log()[before..],
        ["pane", "refresh", "carry"],
        "the server is renewed first and no bridge exists until then"
    );
    assert_eq!(world.bridge().age(), Age::Current);
    assert_eq!(
        ledger.known("u@rasp:22").expect("known").version,
        "0.2.0",
        "known at the release it is at"
    );
    // The renewal is told the terminals the ledger has of the account, and no others.
    assert_eq!(world.lives(), ["install:", "refresh:b-1"]);

    // And once: a bridge made again does not renew a server that was.
    world.break_connection();
    until("the bridge is made again", || world.count("carry") == 3);
    assert_eq!(world.count("refresh"), 1);
}

/// A renewal that cannot be made now (no connection, a server that will not take the
/// file) does not stand in the bridge's way and is made at the next dial.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_renewal_that_cannot_be_made_leaves_the_account_as_it_was_until_the_next_dial() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Old));
    let first = Rig::kept("renew-fail-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);
    the_old_release(&ledger);
    world.refresh_fails.store(true, Ordering::SeqCst);

    let before = world.log().len();
    let second = Rig::kept("renew-fail-2", world.clone(), ledger.clone(), END_GRACE);
    let again = Holder::start(
        &second.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("shown, the relay of the release before serving", || {
        again.shown.bytes() == b"def"
    });
    assert_eq!(world.log()[before..], ["pane", "refresh", "carry"]);
    assert_eq!(world.bridge().age(), Age::Old, "nothing was renewed");
    assert_eq!(
        ledger.known("u@rasp:22").expect("known").version,
        "0.1.0",
        "and nothing is written down as if it was"
    );

    // The connection goes and the server can be reached: the dial that follows
    // renews it first, and the bytes go on with none twice.
    world.refresh_fails.store(false, Ordering::SeqCst);
    world.break_connection();
    until("renewed on the next dial", || world.count("refresh") == 2);
    until("and the bridge made", || world.count("carry") == 3);
    world.bridge().write(&terminal, b"ghi");
    until("the bytes go on", || again.shown.bytes() == b"defghi");
    assert_eq!(world.bridge().age(), Age::Current);
    until("known at the new release", || {
        ledger
            .known("u@rasp:22")
            .is_some_and(|known| known.version == "0.2.0")
    });
}

/// What a bateri from before kablo moved wrote: the account's kablo is where it was put then,
/// at the release this computer brings.
fn the_former_root(ledger: &Ledger) {
    ledger.remember(
        &host("u@rasp:22"),
        &Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.2.0".into(),
            path: ".local/share/kablo/0.2.0/kablo".into(),
            fresh: false,
            census: None,
        },
    );
}

/// An account the ledger remembers in the former root is renewed before it is dialed even when
/// the release is the one this computer brings (the renewal is what moves its terminals to the
/// current root), and is known in the current root from then on, in the ledger too.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_account_in_the_former_root_is_renewed_into_the_current_one_before_it_is_dialed() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Old));
    let first = Rig::kept("root-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);
    the_former_root(&ledger);
    assert_eq!(ledger.known("u@rasp:22").expect("known").root, Root::Former);

    let before = world.log().len();
    let second = Rig::kept("root-2", world.clone(), ledger.clone(), END_GRACE);
    let again = Holder::start(
        &second.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("shown again, from where it was", || {
        again.shown.bytes() == b"def"
    });
    assert_eq!(
        world.log()[before..],
        ["pane", "refresh", "carry"],
        "renewed first, though the release is the same"
    );
    // What the renewal answered is what the bridge was made with.
    assert_eq!(
        world.carried_paths().last().map(String::as_str),
        Some(".local/share/bateri/kablo/0.2.0/kablo")
    );
    let known = ledger.known("u@rasp:22").expect("known");
    assert_eq!(known.root, Root::Current);
    assert_eq!(
        known.installed().path,
        ".local/share/bateri/kablo/0.2.0/kablo"
    );
}

/// A renewal that does not come (no room on the server, a failed install) leaves the account in
/// the root its terminals run from: the bridge is made with the former root's path, which is a
/// file that is there, and the ledger does not say otherwise.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_account_in_the_former_root_whose_renewal_does_not_come_is_dialed_in_the_former_root() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Old));
    let first = Rig::kept("root-fail-1", world.clone(), ledger.clone(), END_GRACE);
    let holder = Holder::new(&first.socket(), "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");
    first.service.stop();
    drop(first);
    the_former_root(&ledger);
    world.refresh_fails.store(true, Ordering::SeqCst);

    let before = world.log().len();
    let second = Rig::kept("root-fail-2", world.clone(), ledger.clone(), END_GRACE);
    let again = Holder::start(
        &second.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(3),
        },
    );
    world.bridge().write(&terminal, b"def");
    until("shown, the relay of the root before serving", || {
        again.shown.bytes() == b"def"
    });
    assert_eq!(world.log()[before..], ["pane", "refresh", "carry"]);
    assert_eq!(
        world.carried_paths().last().map(String::as_str),
        Some(".local/share/kablo/0.2.0/kablo"),
        "the terminal runs from the file where it was put"
    );
    assert_eq!(
        ledger.known("u@rasp:22").expect("known").root,
        Root::Former,
        "and nothing is written down as if it moved"
    );
}

/// A holder that was shown a terminal bateri has since been told to end is not shown it
/// again, and an account the ledger never heard of is refused as before.
#[test]
fn a_terminal_marked_to_end_is_not_shown_again() {
    let ledger = Arc::new(Ledger::memory());
    ledger.remember(
        &host("u@rasp:22"),
        &Installed {
            target: kablo_proto::install::Target::LinuxX86_64,
            version: "0.2.0".into(),
            path: ".local/share/bateri/kablo/0.2.0/kablo".into(),
            fresh: false,
            census: None,
        },
    );
    let terminal = SessionId::new("b-1").expect("an id");
    ledger.shown("u@rasp:22", &terminal, None);
    ledger.end("u@rasp:22", &terminal);
    let rig = Rig::kept(
        "marked",
        Fake::new(Bridge::new(Age::Current)),
        ledger,
        END_GRACE,
    );
    let mut holder = Holder::start(
        &rig.socket(),
        "b-1",
        Target::Resume {
            account: "u@rasp:22".into(),
            offset: Some(0),
        },
    );
    assert_eq!(holder.outcome(), Outcome::Exit(crate::hold::EXIT_REFUSED));
    assert!(
        rig.world.log().iter().all(|entry| entry != "carry"),
        "nothing was dialed for it"
    );
}

/// A quit that ends the terminals: asked, waited for, and gone from the ledger.
#[test]
fn a_quit_that_ends_the_terminals_waits_for_them_to_have_ended() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "quit-ends",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    let started = Instant::now();
    rig.service
        .end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "told, not timed out"
    );
    assert_eq!(rig.world.bridge().terminated(&terminal), Some(false));
    assert!(
        ledger.terminals().is_empty(),
        "it ended: nothing to remember"
    );
    assert!(ledger.known("u@rasp:22").is_none());
}

/// bateri was taken off the server: the pane that showed a terminal of it ends with the line, the
/// ledger lets go of the account and a quit that waited for its terminals has nothing to wait for.
#[test]
fn an_account_bateri_was_removed_from_is_let_go_of_with_what_waited_on_it() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "removed",
        Fake::new(Bridge::new(Age::Current).stubborn()),
        ledger.clone(),
        Duration::from_secs(60),
    );
    let pane = pane_named(&rig.world);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert!(ledger.known("u@rasp:22").is_some());

    rig.service.removed("u@rasp:22");
    assert_eq!(holder.outcome(), Outcome::Exit(1));
    assert!(
        String::from_utf8_lossy(&holder.shown.bytes()).contains("was removed from this server"),
        "the pane says why it ends"
    );
    until("the account forgotten", || {
        ledger.known("u@rasp:22").is_none() && rig.service.shown(&pane).is_none()
    });
    assert!(ledger.terminals().is_empty());

    // Another account is not touched, and one that is not there is no trouble.
    rig.service.removed("nobody@nowhere:22");
}

/// A server that does not answer does not hold the quit: the wait is bounded, and the
/// ledger keeps the request for the next connection.
#[test]
fn a_quit_does_not_wait_for_a_server_that_does_not_end_the_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "quit-stubborn",
        Fake::new(Bridge::new(Age::Current).stubborn()),
        ledger.clone(),
        Duration::from_secs(60),
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    let started = Instant::now();
    rig.service.end_all(&[pane], Duration::from_millis(300));
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    assert_eq!(rig.world.bridge().terminated(&terminal), Some(false));
    assert_eq!(ledger.ending("u@rasp:22"), [terminal]);
}

/// Quit and End Programs ends every terminal the ledger keeps, the ones no pane of the quit has
/// too: a terminal that waits for a launch that skipped the restore is one of them.
#[test]
fn quit_and_end_programs_ends_the_terminals_no_pane_has() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "quit-everything",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    rig.service.end_all(&[], Duration::from_secs(10));
    assert_eq!(rig.world.bridge().terminated(&terminal), Some(false));
    until("seen to have ended", || {
        ledger.ending("u@rasp:22").is_empty()
    });
}

/// A pane that shows nothing, and an account whose connection is down, are not waited for.
#[test]
fn a_quit_has_nothing_to_wait_for_when_nothing_can_be_asked() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "quit-none",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    until("the pane found", || rig.service.shown(&pane).is_some());

    // The connection is down: the request waits in the ledger, and nobody waits for it.
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link.is_passive())
    });
    let started = Instant::now();
    rig.service.end_all(&[pane], Duration::from_secs(10));
    assert!(started.elapsed() < Duration::from_secs(5), "not waited for");
    assert_eq!(ledger.ending("u@rasp:22"), std::slice::from_ref(&terminal));

    // The network is back: the first thing the connection does is end the terminal.
    rig.world.carry_fails_with(None);
    rig.service.wake();
    until("the terminal ended at the next connection", || {
        rig.world.bridge().terminated(&terminal) == Some(false)
    });
    until("forgotten once it ended", || ledger.terminals().is_empty());
}

/// A terminal an earlier bateri asked to end on a server it could not reach is ended the
/// first time any pane connects to the account, whichever terminal that pane shows.
#[test]
fn a_terminal_left_to_end_is_ended_by_the_next_connection_to_its_account() {
    let ledger = Arc::new(Ledger::memory());
    let mut bridge = Bridge::new(Age::Current);
    let left = bridge.add(
        "b-left",
        Size {
            cols: 80,
            rows: 24,
            xpixel: 0,
            ypixel: 0,
        },
    );
    ledger.end("u@rasp:22", &left);
    let rig = Rig::kept("left", Fake::new(bridge), ledger.clone(), END_GRACE);
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    until("the left terminal ended", || {
        rig.world.bridge().terminated(&left) == Some(false)
    });
    until("forgotten", || ledger.ending("u@rasp:22").is_empty());
    let kept = SessionId::new("b-1").expect("an id");
    assert_eq!(
        rig.world.bridge().terminated(&kept),
        None,
        "the pane's own terminal is left alone"
    );
    assert!(ledger.keeps("u@rasp:22", &kept));
}

/// The holder of a pane survives the bateri that served it (an update keeps it; so does
/// `"quit"`) and finds the next one at the same place: it asks again by itself, from the byte
/// it was at, and the terminal goes on — nothing twice, nothing missing — with nobody having
/// told the new bateri anything but what the ledger kept.
#[test]
fn the_holder_that_waited_through_a_restart_finds_its_terminal_where_it_left_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let pane = pane_named(&world);
    let first = Rig::kept("wait-1", world.clone(), ledger.clone(), END_GRACE);
    let socket = first.socket();
    let holder = Holder::new(&socket, "b-1");
    let terminal = first.terminals(1).remove(0);
    world.bridge().write(&terminal, b"abc");
    until("shown", || holder.shown.bytes() == b"abc");

    // The bateri goes. The program goes on writing, and the holder waits.
    first.service.stop();
    world.bridge().write(&terminal, b"def");
    thread::sleep(Duration::from_millis(100));
    assert_eq!(holder.shown.bytes(), b"abc");

    // The next bateri binds the same place (the instance's directory is carried over).
    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    world.bridge().write(&terminal, b"ghi");
    until("the rest, once", || holder.shown.bytes() == b"abcdefghi");
    until("the pane found again", || second.shown(&pane).is_some());
    assert_eq!(
        second.shown(&pane).expect("shown").account,
        "u@rasp:22",
        "the account came from the ledger"
    );
    second.stop();
}

/// The pane is told its terminal appeared once, when the holder is admitted —
/// before anything is shown and while its link still reads as live — so the
/// add-ons that wait for "this is a server pane" ask again whichever of the
/// process-table probe and the holder came second; and told again when the
/// terminal goes, so what was started on the server for the pane is taken down
/// even when the pane goes on as a plain `ssh` whose process-table target is the
/// same. A lost connection and a return are not changes.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_pane_is_told_when_the_terminal_it_shows_appears_and_when_it_goes() {
    let rig = Rig::new("changed");
    let pane = pane_named(&rig.world);
    // The first connection is slow: the terminal is not shown yet.
    rig.world.carry_fails.store(1, Ordering::SeqCst);
    let mut holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane told", || rig.world.changed() == [pane.clone()]);
    assert_eq!(
        rig.service.shown(&pane).map(|shown| shown.host),
        Some("rasp".to_owned()),
        "it is shown by the time it is told"
    );
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told it is waiting", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });
    rig.world.carry_fails_with(None);
    rig.service.retry(&pane);
    until("it is back", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
    assert_eq!(rig.world.changed(), std::slice::from_ref(&pane), "once");
    rig.world.bridge().exit(&terminal, Exit::Code(0));
    assert_eq!(holder.outcome(), Outcome::Exit(0));
    until("the pane told it went", || {
        rig.world.changed() == [pane.clone(), pane.clone()]
    });
    assert!(rig.service.shown(&pane).is_none(), "and it is gone by then");
}

/// A terminal serves the remote session of its own server and of no other:
/// the rule every add-on that works on a server asks.
#[test]
fn a_terminal_serves_the_session_to_its_own_server_only() {
    let shown = Shown {
        account: "u@h:22".into(),
        host: "rasp".into(),
        argv: vec!["ssh".into(), "rasp".into()],
        terminal: SessionId::new("b-1").expect("an id"),
        program: None,
        program_fresh: false,
        link: PaneLink::Live,
        taken_by: None,
    };
    let target = |host: &str| RemoteTarget {
        host: host.into(),
        port: None,
        kind: bt_core::RemoteKind::Ssh,
        argv: vec!["ssh".into(), host.into()],
        line: format!("ssh {host}"),
    };
    assert!(shown.serves(&target("rasp")));
    assert!(!shown.serves(&target("prod")));
    assert!(!shown.serves(&target("root@rasp")));
}

// ─── what runs in the background ─────────────────────────────────────────

const ACCOUNT: &str = "u@rasp:22";

fn activity(started: u64, front_started: u64, own: bool, output_at: u64) -> Activity {
    Activity {
        started: Some(started),
        front_started: Some(front_started),
        front_is_own: Some(own),
        output_at: Some(output_at),
    }
}

fn background_names(rig: &Rig) -> Vec<String> {
    rig.service
        .background(ACCOUNT)
        .iter()
        .map(|found| found.terminal.as_str().to_owned())
        .collect()
}

/// The terminals an agent started on the server while the Mac was connected are listed once
/// somebody is about to look, the last to write first, with what the server says of them; the
/// one a pane shows is not among them.
#[test]
fn what_runs_on_the_server_and_no_pane_shows_is_in_the_background_the_last_to_write_first() {
    let rig = Rig::new("background");
    let _holder = Holder::new(&rig.socket(), "b-1");
    let shown = rig.terminals(1).remove(0);
    {
        let mut bridge = rig.world.bridge();
        let quiet = bridge.add("agent-quiet", Size::default());
        let busy = bridge.add("agent-busy", Size::default());
        bridge.set_activity(&quiet, activity(100, 100, true, 200));
        bridge.set_activity(&busy, activity(100, 900, false, 1_000));
        bridge.set_state(&busy, saying("claude"));
        bridge.set_label(&busy, "review");
        bridge.set_activity(&shown, activity(50, 50, true, 5_000));
    }
    rig.service.refresh_background();
    until("both listed", || {
        background_names(&rig) == ["agent-busy", "agent-quiet"]
    });

    let found = rig.service.background(ACCOUNT);
    assert_eq!(found[0].host, "rasp");
    assert_eq!(found[0].account, ACCOUNT);
    assert_eq!(
        found[0].argv,
        ["ssh", "rasp"],
        "what a pane that shows it is started with"
    );
    assert_eq!(found[0].program.as_deref(), Some("claude"));
    assert_eq!(found[0].label.as_deref(), Some("review"));
    assert_eq!(
        (
            found[0].started,
            found[0].front_started,
            found[0].front_is_own,
            found[0].output_at
        ),
        (Some(100), Some(900), Some(false), Some(1_000)),
        "the times of kablo 010 are read"
    );
    assert_eq!(found[1].front_is_own, Some(true));
    assert_eq!(
        rig.service.background_all().len(),
        2,
        "every account's, the same two"
    );
    assert!(
        rig.world.background_told().iter().any(|a| a == ACCOUNT),
        "the application is told the list is not what it was"
    );
}

/// A terminal whose program ended while nobody was attached is still on the server's list, and
/// is neither running nor in the background: the application reads it as one that ended.
#[test]
fn a_terminal_that_ended_unseen_is_exited_and_not_in_the_background() {
    let rig = Rig::new("background-exited");
    let _holder = Holder::new(&rig.socket(), "b-1");
    let shown = rig.terminals(1).remove(0);
    let agent = rig.world.bridge().add("agent", Size::default());
    let done = rig.world.bridge().add("done", Size::default());
    rig.world.bridge().exit(&done, Exit::Code(3));
    rig.service.refresh_background();
    until("listed", || background_names(&rig) == ["agent"]);
    assert_eq!(
        rig.service.exited(ACCOUNT),
        std::slice::from_ref(&done),
        "the ended one, and not the one a pane shows"
    );
    let _ = (shown, agent);
    assert_eq!(
        rig.service.exited("another account"),
        Vec::<SessionId>::new()
    );
}

/// A server is read for what was left for the application once per connection, after it has
/// said what it keeps: the listings that follow do not ask again.
#[test]
fn what_a_server_left_for_the_application_is_read_once_per_connection() {
    let rig = Rig::new("reachable");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    until("told the server can be read", || {
        !rig.world.reached.lock().expect("lock").is_empty()
    });
    rig.service.refresh_background();
    rig.service.refresh_background();
    rig.world.bridge().add("agent", Size::default());
    rig.service.refresh_background();
    until("listed", || background_names(&rig) == ["agent"]);
    assert_eq!(
        *rig.world.reached.lock().expect("lock"),
        [(ACCOUNT.to_owned(), "rasp".to_owned())]
    );
}

/// A terminal a pane lets go of without ending it (the pane's program went; a crash does the
/// same) lives on and is listed; ending it takes it out of the list at once.
#[test]
fn a_terminal_a_pane_lets_go_of_is_in_the_background_until_it_is_ended() {
    let rig = Rig::new("background-let-go");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    assert!(
        rig.service.background(ACCOUNT).is_empty(),
        "the terminal on screen is not in the background"
    );

    let Holder { handle, typed, .. } = holder;
    drop(typed);
    until("the pane let go of", || rig.service.shown(&pane).is_none());
    // No refresh asked: the pane going is what makes the service ask.
    until("in the background", || {
        background_names(&rig) == [terminal.as_str().to_owned()]
    });
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    assert!(rig.world.bridge().has(&terminal), "nothing ended it");

    // Shown again, it leaves the background.
    let _again = Holder::start(
        &rig.socket(),
        terminal.as_str(),
        Target::Resume {
            account: ACCOUNT.to_owned(),
            offset: Some(0),
        },
    );
    until("shown again", || rig.service.shown(&pane).is_some());
    until("out of the background", || {
        rig.service.background(ACCOUNT).is_empty()
    });
}

/// The terminal a user closed is on its way out: the list must not show it for the moment
/// between the hang-up and the server's answer.
#[test]
fn a_terminal_asked_to_end_is_not_in_the_background() {
    let rig = Rig::graced(
        "background-ending",
        Fake::new(Bridge::new(Age::Current).stubborn()),
        Duration::from_millis(300),
    );
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());

    rig.service.end(&pane);
    let Holder { handle, typed, .. } = holder;
    drop(typed);
    until("the hang-up", || {
        rig.world.bridge().terminated(&terminal) == Some(false)
    });
    let lists = |rig: &Rig| {
        rig.world
            .bridge()
            .received
            .iter()
            .filter(|packet| matches!(packet.message, kablo_proto::v1::Message::List))
            .count()
    };
    let before = lists(&rig);
    rig.service.refresh_background();
    until("the server asked again", || lists(&rig) > before);
    // The stubborn program stays on the server and is listed as running; the list hides it
    // until the kill.
    for _ in 0..20 {
        assert!(
            rig.service.background(ACCOUNT).is_empty(),
            "an ending terminal is not offered"
        );
        thread::sleep(Duration::from_millis(5));
    }
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

/// The card's End Terminal: a terminal no pane shows is hung up on the server and is out of the
/// list at once, without a pane in between.
#[test]
fn a_terminal_nobody_shows_is_ended_from_the_list() {
    let rig = Rig::new("background-end-terminal");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent", Size::default());
    let other = rig.world.bridge().add("other", Size::default());
    rig.service.refresh_background();
    until("both listed", || background_names(&rig).len() == 2);

    rig.service.end_terminal(ACCOUNT, &agent);
    until("the hang-up", || {
        rig.world.bridge().terminated(&agent).is_some()
    });
    until("out of the list", || {
        background_names(&rig) == [other.as_str().to_owned()]
    });
    assert_eq!(
        rig.world.bridge().terminated(&other),
        None,
        "only the one that was asked"
    );
}

/// What the server lists is not kept for ever: a terminal that ended while nobody watched is
/// gone from the list at the next answer, and one a connection that is down knew of stays as
/// the last answer said.
#[test]
fn the_next_answer_takes_a_terminal_that_ended_out_of_the_list() {
    let rig = Rig::new("background-ended");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent", Size::default());
    rig.service.refresh_background();
    until("listed", || background_names(&rig) == ["agent"]);

    rig.world.bridge().exit(&agent, Exit::Code(0));
    rig.service.refresh_background();
    until("gone", || rig.service.background(ACCOUNT).is_empty());
}

/// A new terminal on a server that keeps others nobody looks at is told so before the terminal
/// writes, once for these terminals: the next one while the same wait is silent, and the first of
/// an account, made before the server was heard from, says nothing.
#[test]
fn a_new_terminal_is_told_of_those_waiting_in_the_background_once() {
    let rig = Rig::new("background-note");
    let first = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    rig.world.bridge().add("agent-busy", Size::default());
    rig.service.refresh_background();
    until("listed", || background_names(&rig) == ["agent-busy"]);

    let line = "bateri: 1 more terminal is running on rasp; click \u{21c4} rasp below to see it";
    let second = Holder::new(&rig.socket(), "b-2");
    rig.terminals(2);
    until("the second is told", || {
        String::from_utf8_lossy(&second.shown.bytes()).contains(line)
    });
    let shown = String::from_utf8_lossy(&second.shown.bytes()).into_owned();
    assert!(
        shown.starts_with("\x1b[0m\x1b[2m"),
        "dim, before any output"
    );

    // The same wait again: said once. A byte from the third terminal is the point after which
    // a note, had one been sent, would have arrived.
    let third = Holder::new(&rig.socket(), "b-3");
    let terminals_after = rig.terminals(3);
    rig.world.bridge().write(&terminals_after[2], b"hello");
    until("the third shows its terminal", || {
        third.shown.bytes().ends_with(b"hello")
    });
    assert!(
        !String::from_utf8_lossy(&third.shown.bytes()).contains("more terminal"),
        "told once for these"
    );
    assert!(
        !String::from_utf8_lossy(&first.shown.bytes()).contains("more terminal"),
        "nothing was known when the first was made"
    );
}

// ─── terminals that move between Macs ────────────────────────────────────

fn elsewhere_names(rig: &Rig) -> Vec<String> {
    rig.service
        .elsewhere(ACCOUNT)
        .iter()
        .map(|found| found.terminal.as_str().to_owned())
        .collect()
}

/// A terminal another Mac has open is *on another Mac*, named by it, and is no longer in the
/// background — which is the terminals nobody has. An agent's `kablo wait` is attached too, with
/// no name, and the terminal is still nobody's.
#[test]
fn a_terminal_another_mac_has_open_is_on_that_mac_and_not_in_the_background() {
    let rig = Rig::new("elsewhere");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    {
        let mut bridge = rig.world.bridge();
        let open = bridge.add("agent-open", Size::default());
        bridge.set_others(&open, &[Some("iMac"), None]);
        let watched = bridge.add("agent-watched", Size::default());
        bridge.set_others(&watched, &[None]);
        bridge.add("agent-free", Size::default());
    }
    rig.service.refresh_background();
    until("listed", || elsewhere_names(&rig) == ["agent-open"]);
    assert_eq!(
        background_names(&rig).len(),
        2,
        "the one an agent watches and the free one"
    );
    assert!(!background_names(&rig).contains(&"agent-open".to_owned()));
    let found = rig.service.elsewhere(ACCOUNT);
    assert_eq!(found[0].elsewhere(), ["iMac"]);
    assert_eq!(rig.service.elsewhere_all().len(), 1);
    assert!(
        rig.world.background_told().iter().any(|a| a == ACCOUNT),
        "the application is told when either list changes"
    );

    // The Mac lets go of it: the next answer puts it in the background.
    rig.world
        .bridge()
        .set_others(&SessionId::new("agent-open").expect("an id"), &[]);
    rig.service.refresh_background();
    until("in the background", || elsewhere_names(&rig).is_empty());
    assert!(background_names(&rig).contains(&"agent-open".to_owned()));
}

/// A relay from before the names counts its clients and says none: it cannot be told who has the
/// terminal, so nothing is offered to be moved and the terminal stays in the background.
#[test]
fn a_relay_that_names_no_clients_keeps_every_terminal_in_the_background() {
    let rig = Rig::over("elsewhere-old", Fake::new(Bridge::new(Age::Old)));
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    {
        let mut bridge = rig.world.bridge();
        let open = bridge.add("agent-open", Size::default());
        bridge.set_others(&open, &[Some("iMac")]);
    }
    rig.service.refresh_background();
    until("listed", || background_names(&rig) == ["agent-open"]);
    assert!(rig.service.elsewhere(ACCOUNT).is_empty());
}

/// Another Mac takes the terminal a pane shows: the pane keeps its terminal and is told it was
/// taken, and by whom; closing it ends nothing on the server and the ledger does not name the
/// terminal (a quit that ends terminals must not end the other Mac's); ⏎ takes it back.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn a_terminal_another_mac_took_dims_the_pane_and_closing_it_ends_nothing() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "taken",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        Duration::from_millis(300),
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    rig.world.bridge().set_state(&terminal, saying("npm"));
    until("the program known", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.running().is_some())
    });
    assert!(ledger.keeps(ACCOUNT, &terminal));

    rig.world.bridge().take_by(&terminal, "iMac");
    until("the pane told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Taken))
    });
    let shown = rig.service.shown(&pane).expect("still shown");
    assert_eq!(shown.link, PaneLink::Taken);
    assert_eq!(shown.taken_by.as_deref(), Some("iMac"));
    assert_eq!(shown.running(), None, "nothing runs here to ask about");
    until("the ledger lets go", || !ledger.keeps(ACCOUNT, &terminal));
    assert!(
        rig.service.background(ACCOUNT).is_empty() && rig.service.elsewhere(ACCOUNT).is_empty(),
        "a pane still names it: it is on screen"
    );

    // Closing the dimmed pane hangs up nothing, now or after the grace.
    rig.service.end(&pane);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(rig.world.bridge().terminated(&terminal), None);
    assert!(rig.world.bridge().has(&terminal));
}

#[test]
fn bringing_a_taken_terminal_back_attaches_taking_and_writes_the_ledger_again() {
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept(
        "taken-back",
        Fake::new(Bridge::new(Age::Current)),
        ledger.clone(),
        END_GRACE,
    );
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    until("the pane found", || rig.service.shown(&pane).is_some());
    // The other Mac can only take what is attached.
    until("attached", || rig.world.bridge().is_attached(&terminal));
    rig.world.bridge().take_by(&terminal, "iMac");
    until("the pane told", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link == PaneLink::Taken)
    });

    rig.service.bring_back(&pane);
    until("the pane live again", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link == PaneLink::Live && shown.taken_by.is_none())
    });
    until("the ledger names it again", || {
        ledger.keeps(ACCOUNT, &terminal)
    });
    // The pane is live from the asking on; the server hears of it a moment later, and so does
    // the application.
    let last_view = || {
        let attaches = rig.world.bridge().attaches(&terminal);
        attaches.last().and_then(|(_, view)| *view).expect("a view")
    };
    until("taking it back", || last_view().take);
    assert!(last_view().name.is_some(), "under this Mac's name");
    until("the application told", || {
        rig.world.links().last() == Some(&(pane.clone(), PaneLink::Live))
    });
}

/// A terminal moved here from another Mac: said before the pane opens, the pane's first attach
/// takes it and the other Mac is let go; a terminal opened the usual way takes nothing.
#[test]
fn a_terminal_moved_here_is_taken_and_one_opened_the_usual_way_is_not() {
    let rig = Rig::new("move-here");
    let _first = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let (open, usual) = {
        let mut bridge = rig.world.bridge();
        let open = bridge.add("agent-open", Size::default());
        bridge.set_others(&open, &[Some("iMac")]);
        let usual = bridge.add("agent-usual", Size::default());
        bridge.set_others(&usual, &[Some("iMac")]);
        (open, usual)
    };
    rig.service.refresh_background();
    until("both are on the other Mac", || {
        elsewhere_names(&rig).len() == 2
    });

    rig.service.take_over(ACCOUNT, &open);
    let resume = || Target::Resume {
        account: ACCOUNT.to_owned(),
        offset: None,
    };
    let _moved = Holder::start(&rig.socket(), open.as_str(), resume());
    until("the move took it", || {
        rig.world.bridge().others_of(&open).is_empty()
    });
    let attaches = rig.world.bridge().attaches(&open);
    assert!(
        attaches
            .last()
            .and_then(|(_, view)| *view)
            .expect("a view")
            .take
    );

    let _usual = Holder::start(&rig.socket(), usual.as_str(), resume());
    until("the other attached", || {
        !rig.world.bridge().attaches(&usual).is_empty()
    });
    assert!(
        !rig.world.bridge().attaches(&usual)[0]
            .1
            .expect("a view")
            .take
    );
    assert_eq!(
        rig.world.bridge().others_of(&usual),
        [Some("iMac".to_owned())],
        "opened beside, taking nothing"
    );
}

// Mail: what a program on the server says to the application

/// A rig whose application takes mail, with one terminal on the server (so the account's
/// bridge is up and has been told the app takes tickets).
fn mail_rig(name: &str) -> (Rig, Holder, SessionId) {
    let world = Fake::new(Bridge::new(Age::Current));
    world.mail.store(true, Ordering::SeqCst);
    let rig = Rig::over(name, world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    (rig, holder, terminal)
}

/// How many conversations the app has taken so far, as the bridge saw the answers to tickets.
fn taken(rig: &Rig) -> usize {
    rig.world
        .bridge()
        .received_streams
        .iter()
        .filter(|p| matches!(p.message, stream::Message::OpenTicket { .. }))
        .count()
}

/// A program on the server calls the app: the ticket the bridge gave.
fn program_calls(rig: &Rig, from: Option<&SessionId>) -> u32 {
    let mut ticket = None;
    until("the bridge knows the app takes tickets", || {
        ticket = rig.world.bridge().mail(from, 1000);
        ticket.is_some()
    });
    ticket.expect("a ticket")
}

/// A program on the server opens a conversation and the service takes it at once: the app's
/// stream the program talks into.
fn program_opens(rig: &Rig, from: Option<&SessionId>) -> u32 {
    let before = taken(rig);
    program_calls(rig, from);
    until("the conversation is taken", || taken(rig) > before);
    rig.world
        .bridge()
        .received_streams
        .iter()
        .rev()
        .find(|p| matches!(p.message, stream::Message::OpenTicket { .. }))
        .map(|p| p.stream)
        .expect("a stream")
}

#[test]
fn a_letter_is_handed_over_whole_with_the_terminal_it_is_from_and_the_answer_goes_back() {
    let (rig, _holder, terminal) = mail_rig("letter");
    // The conversation is taken at once, before a word of it: the program waits ten seconds
    // for that, and the application as long as it needs for the answer.
    let stream = program_opens(&rig, Some(&terminal));
    rig.world
        .bridge()
        .sender_data(stream, b"place\nterminal t4\n");
    rig.world.bridge().sender_data(stream, b"side below\n");
    assert!(rig.world.letters.lock().expect("lock").is_empty());
    rig.world.bridge().sender_eof(stream);

    let letter = rig.world.letter();
    assert_eq!(letter.account, "u@rasp:22");
    assert_eq!(letter.from, Some(terminal));
    assert_eq!(letter.bytes, b"place\nterminal t4\nside below\n");

    assert_eq!(
        (letter.host.as_str(), letter.argv.as_slice()),
        ("rasp", ["ssh".to_owned(), "rasp".to_owned()].as_slice()),
        "the server the letter came from, as a pane that shows one of its terminals is started"
    );
    letter.answer(b"ok landed as_asked\n".to_vec());
    until("the answer", || {
        rig.world.bridge().said_to_sender(stream) == b"ok landed as_asked\n"
            && rig.world.bridge().app_finished(stream)
    });
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn a_program_in_no_terminal_is_a_letter_from_none() {
    let (rig, _holder, _terminal) = mail_rig("letter-none");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    assert_eq!(letter.from, None);
    assert!(letter.bytes.is_empty());
    letter.answer(Vec::new());
    until("the end", || rig.world.bridge().app_finished(stream));
}

#[test]
fn a_letter_that_is_dropped_hangs_up_so_that_the_program_is_not_left_waiting() {
    let (rig, _holder, _terminal) = mail_rig("letter-dropped");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_data(stream, b"ls\n");
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    drop(letter);
    until("the hang up", || rig.world.bridge().app_closed(stream));
}

#[test]
fn the_conversation_of_a_letter_is_over_when_the_program_hangs_up_on_it() {
    let (rig, _holder, _terminal) = mail_rig("letter-gone");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_data(stream, b"wait p9@prod\n");
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    let (over, hears) = std::sync::mpsc::channel();
    letter.gone().when_over(move || {
        let _ = over.send(());
    });
    assert!(
        hears.recv_timeout(Duration::from_millis(300)).is_err(),
        "the program is still waiting for its answer"
    );
    // The program is ended (`^C`) while the application works on the answer.
    rig.world.bridge().sender_close(stream);
    hears
        .recv_timeout(Duration::from_secs(10))
        .expect("what waits for the end of the conversation is told");
    // Told of a conversation that is over already, at once.
    let (late, hears) = std::sync::mpsc::channel();
    letter.gone().when_over(move || {
        let _ = late.send(());
    });
    assert!(hears.try_recv().is_ok());
    letter.answer(b"too late\n".to_vec());
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn a_letter_says_a_part_at_a_time_and_the_conversation_stays_open_until_it_is_answered() {
    let (rig, _holder, _terminal) = mail_rig("letter-say");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_data(stream, b"events\n");
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    letter.say(b"one\n".to_vec(), b"bye\n".to_vec());
    until("the first part", || {
        rig.world.bridge().said_to_sender(stream) == b"one\n"
    });
    letter.say(b"two\n".to_vec(), b"bye\n".to_vec());
    until("the second part", || {
        rig.world.bridge().said_to_sender(stream) == b"one\ntwo\n"
    });
    assert!(
        !rig.world.bridge().app_finished(stream),
        "nothing ended the conversation"
    );
    assert!(!letter.gone().is_over());
    letter.answer(b"three\n".to_vec());
    until("the end", || {
        rig.world.bridge().said_to_sender(stream) == b"one\ntwo\nthree\n"
            && rig.world.bridge().app_finished(stream)
    });
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn what_is_said_past_the_backlog_is_a_farewell_and_the_end_of_the_conversation() {
    let (rig, _holder, _terminal) = mail_rig("letter-backlog");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    let (over, hears) = std::sync::mpsc::channel();
    letter.gone().when_over(move || {
        let _ = over.send(());
    });
    letter.say(b"before\n".to_vec(), b"too slow\n".to_vec());
    until("what went before", || {
        rig.world.bridge().said_to_sender(stream) == b"before\n"
    });
    letter.say(vec![b'x'; SAY_BACKLOG + 1], b"too slow\n".to_vec());
    hears
        .recv_timeout(Duration::from_secs(10))
        .expect("the conversation is over");
    // What the program has not taken is not said: the farewell is, on a line of its own.
    until("the farewell is all it was told after that", || {
        rig.world.bridge().said_to_sender(stream) == b"before\n\ntoo slow\n"
            && rig.world.bridge().app_finished(stream)
    });
    // Let go of after that, the letter hangs up on nothing: the farewell is not cut off.
    drop(letter);
    assert!(!rig.world.bridge().app_closed(stream));
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn a_letter_that_is_said_to_after_the_program_hung_up_says_nothing_and_leaves_no_hang_up() {
    let (rig, _holder, _terminal) = mail_rig("letter-say-gone");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    let (over, hears) = std::sync::mpsc::channel();
    letter.gone().when_over(move || {
        let _ = over.send(());
    });
    rig.world.bridge().sender_close(stream);
    hears
        .recv_timeout(Duration::from_secs(10))
        .expect("the program is gone");
    assert!(letter.gone().is_over());
    letter.say(b"late\n".to_vec(), b"bye\n".to_vec());
    drop(letter);
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn the_conversation_of_a_letter_is_over_when_it_is_answered_or_given_up() {
    let (rig, _holder, _terminal) = mail_rig("letter-answered");
    let told = |letter: &Letter| {
        let (over, hears) = std::sync::mpsc::channel();
        letter.gone().when_over(move || {
            let _ = over.send(());
        });
        hears
    };
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    let hears = told(&letter);
    letter.answer(b"ok\n".to_vec());
    hears
        .recv_timeout(Duration::from_secs(10))
        .expect("answered");

    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    let hears = told(&letter);
    drop(letter);
    hears
        .recv_timeout(Duration::from_secs(10))
        .expect("given up");
    until("the hang up", || rig.world.bridge().app_closed(stream));
}

#[test]
fn a_letter_can_be_answered_from_another_thread() {
    fn is_send<T: Send>() {}
    is_send::<Letter>();
}

#[test]
fn a_program_that_gives_up_before_it_has_said_all_it_had_hands_nothing_over() {
    let (rig, _holder, _terminal) = mail_rig("letter-gave-up");
    let first = program_opens(&rig, None);
    rig.world.bridge().sender_data(first, b"place\n");
    rig.world.bridge().sender_close(first);
    // A second conversation after it, so that the end of the first is known to have been seen.
    let second = program_opens(&rig, None);
    rig.world.bridge().sender_eof(second);
    let letter = rig.world.letter();
    assert!(letter.bytes.is_empty(), "{:?}", letter.bytes);
    assert!(rig.world.letters.lock().expect("lock").is_empty());
    drop(letter);
}

#[test]
fn a_program_that_says_more_than_a_request_is_ever_hung_up_on() {
    let (rig, _holder, _terminal) = mail_rig("letter-long");
    let stream = program_opens(&rig, None);
    let chunk = vec![b'x'; 16 * 1024];
    let mut sent = 0u32;
    while sent as usize <= LETTER_LIMIT && !rig.world.bridge().app_closed(stream) {
        rig.world.bridge().sender_data(stream, &chunk);
        sent += chunk.len() as u32;
        // The window the app gave is a bounded one: wait for it to be credited back.
        until("the bytes credited", || {
            rig.world.bridge().credited_by_app(stream) >= sent
                || rig.world.bridge().app_closed(stream)
        });
    }
    until("the hang up", || rig.world.bridge().app_closed(stream));
    rig.world.bridge().sender_eof(stream);
    assert!(rig.world.letters.lock().expect("lock").is_empty());
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn an_application_that_takes_no_mail_is_given_none_and_a_ticket_that_comes_anyway_is_declined() {
    // It says nothing of tickets, so the bridge has none to give.
    let rig = Rig::new("no-mail");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    assert_eq!(rig.world.bridge().mail(None, 100), None);
    drop(rig);

    // It took mail when the account was made and does not now: the ticket is declined, in words.
    let (rig, _holder, _terminal) = mail_rig("mail-off");
    rig.world.mail.store(false, Ordering::SeqCst);
    let ticket = program_calls(&rig, None);
    until("the decline", || !rig.world.bridge().declined().is_empty());
    assert_eq!(
        rig.world.bridge().declined(),
        [(
            ticket,
            "bateri is not taking requests from programs now".to_owned()
        )]
    );
    assert!(rig.world.letters.lock().expect("lock").is_empty());
}

#[test]
fn a_ticket_that_comes_when_all_the_streams_are_in_use_is_declined_in_words() {
    let (rig, _holder, _terminal) = mail_rig("mail-full");
    let held: Vec<_> = (0..kablo_proto::v1::stream::MAX_STREAMS)
        .map(|_| {
            rig.service
                .streams()
                .command(ACCOUNT, running(&["sleep", "100"]), Duration::from_secs(20))
                .expect("a program")
        })
        .collect();
    let ticket = program_calls(&rig, None);
    until("the decline", || !rig.world.bridge().declined().is_empty());
    assert_eq!(
        rig.world.bridge().declined(),
        [(
            ticket,
            "bateri has too many requests going on now".to_owned()
        )]
    );
    drop(held);
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_answer_to_a_letter_of_a_connection_that_went_is_not_said_on_the_next() {
    let (rig, _holder, _terminal) = mail_rig("letter-stale");
    let stream = program_opens(&rig, None);
    rig.world.bridge().sender_eof(stream);
    let old = rig.world.letter();

    rig.world.break_connection();
    until("the bridge is made again", || rig.world.count("carry") == 2);
    // The new connection numbers its streams from 1 again, as the old one did.
    let again = program_opens(&rig, None);
    assert_eq!(again, stream);
    old.answer(b"too late\n".to_vec());
    rig.world.bridge().sender_eof(again);
    let new = rig.world.letter();
    new.answer(b"ok\n".to_vec());
    until("the new conversation's answer", || {
        rig.world.bridge().app_finished(again)
    });
    assert_eq!(rig.world.bridge().said_to_sender(again), b"ok\n");
}

// Picture: the screen of a terminal no pane shows, read without attaching to it

/// The answer to a picture, once it comes.
fn pictured(rig: &Rig, account: &str, terminal: &SessionId) -> Option<Screen> {
    let (tx, rx) = mpsc::channel();
    rig.service.picture(account, terminal, move |screen| {
        let _ = tx.send(screen);
    });
    rx.recv_timeout(Duration::from_secs(15)).expect("a picture")
}

#[test]
fn a_terminal_no_pane_shows_is_read_as_a_picture_and_left_as_it_was() {
    let rig = Rig::new("picture");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let left = rig.world.bridge().add("left", Size::default());
    rig.world.bridge().write(&left, b"hello");
    let screen = pictured(&rig, ACCOUNT, &left).expect("the screen");
    assert_eq!(screen.bytes, Bridge::picture_of(5));
    assert_eq!(screen.offset, 5);
    assert_eq!(rig.world.bridge().pictures_read(&left), 1);
    // **Read, not attached**: the server counted no client and the terminal's size is its own.
    assert!(!rig.world.bridge().is_attached(&left));
    assert!(rig.world.bridge().attaches(&left).is_empty());
    assert_eq!(rig.world.bridge().size_of(&left), Some(Size::default()));
}

#[test]
fn a_picture_of_a_terminal_the_server_does_not_have_is_none_and_one_of_no_account_is_at_once() {
    let rig = Rig::new("picture-none");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let gone = SessionId::new("gone").expect("an id");
    assert_eq!(pictured(&rig, ACCOUNT, &gone), None);
    assert_eq!(pictured(&rig, "nobody@nowhere:22", &gone), None);
}

#[test]
fn many_who_ask_for_one_picture_share_one_question() {
    let rig = Rig::new("picture-shared");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let left = rig.world.bridge().add("left", Size::default());
    let (tx, rx) = mpsc::channel();
    for _ in 0..3 {
        let tx = tx.clone();
        rig.service.picture(ACCOUNT, &left, move |screen| {
            let _ = tx.send(screen);
        });
    }
    for _ in 0..3 {
        let screen = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("an answer")
            .expect("the screen");
        assert_eq!(screen.bytes, Bridge::picture_of(0));
    }
    assert_eq!(rig.world.bridge().pictures_read(&left), 1);
}

// Survey: every terminal of an account as the server has it now, with who opened each

/// The answer to a survey, once it comes.
fn surveyed(rig: &Rig, account: &str) -> Survey {
    let (tx, rx) = mpsc::channel();
    rig.service.survey(account, move |survey| {
        let _ = tx.send(survey);
    });
    rx.recv_timeout(Duration::from_secs(15)).expect("a survey")
}

#[test]
fn a_survey_is_the_servers_list_asked_for_now_with_the_records_read_beside_it() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.records.lock().expect("lock").push((
        crate::agent::Terminal(1),
        crate::agent::notes::Record {
            opener: crate::agent::Anchor::parse("t4"),
            keep_open: true,
        },
    ));
    let rig = Rig::over("survey", world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    let terminals = rig.terminals(1);
    let survey = surveyed(&rig, "u@rasp:22");
    let list = survey.terminals.expect("the server's list");
    assert_eq!(
        list.iter()
            .map(|status| status.id.clone())
            .collect::<Vec<_>>(),
        terminals
    );
    assert_eq!(survey.records.len(), 1);
    assert!(survey.records[0].1.keep_open);
    assert_eq!(rig.world.count("records"), 1);
    // A terminal that came after is in the next one: the list is asked for, not remembered.
    let _second = Holder::new(&rig.socket(), "b-2");
    rig.terminals(2);
    let list = surveyed(&rig, "u@rasp:22").terminals.expect("a list");
    assert_eq!(list.len(), 2);
}

/// What `ls` writes is read from the survey's `known`: every terminal of the list with what the
/// stream says of its program, cleaned, the shown one too.
#[test]
fn a_survey_carries_what_the_cache_took_of_the_list_with_the_records_of_each_program() {
    let rig = Rig::new("survey-known");
    let _holder = Holder::new(&rig.socket(), "b-1");
    let shown = rig.terminals(1).remove(0);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![working_record()])));
    rig.service.refresh_background();
    until("the cache has the agent", || {
        records_of(&rig, "agent-1").is_some()
    });
    let survey = surveyed(&rig, ACCOUNT);
    assert_eq!(
        survey
            .known
            .iter()
            .map(|known| known.terminal.clone())
            .collect::<Vec<_>>(),
        [agent.clone(), shown.clone()]
    );
    let known = |name: &SessionId| {
        survey
            .known
            .iter()
            .find(|known| known.terminal == *name)
            .expect("listed")
    };
    assert_eq!(known(&agent).records(), Some(&[working_record()][..]));
    assert!(known(&agent).running);
    // The terminal a pane shows is in it too, as the list said it.
    assert!(known(&shown).running);
    // The status that is written from it is the server's own words about the terminal.
    let status = known(&agent).status();
    assert_eq!(status.program.as_deref(), Some(&b"claude"[..]));
    assert_eq!(
        status.activity.and_then(|said| said.records),
        Some(vec![working_record()])
    );
}

/// The machines are the accounts the service has a bridge for, by the server each is on.
#[test]
fn the_machines_are_the_accounts_with_their_servers_and_what_the_cache_knows_of_each() {
    let rig = Rig::new("machines");
    let _holder = Holder::new(&rig.socket(), "b-1");
    let shown = rig.terminals(1).remove(0);
    until("the cache has the terminal", || {
        rig.service.machines().iter().any(|machine| {
            machine
                .terminals
                .iter()
                .any(|known| known.terminal == shown)
        })
    });
    let machines = rig.service.machines();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].account, ACCOUNT);
    assert_eq!(machines[0].host, "rasp");
}

#[test]
fn a_survey_of_an_account_that_is_not_connected_is_answered_at_once_with_nothing() {
    let rig = Rig::new("survey-none");
    let survey = surveyed(&rig, "nobody@nowhere:22");
    assert!(survey.terminals.is_none() && survey.records.is_empty());
    assert_eq!(rig.world.count("records"), 0, "nothing is read for it");
}

#[test]
fn a_survey_whose_records_are_slow_waits_for_them() {
    let world = Fake::new(Bridge::new(Age::Current));
    *world.records_take.lock().expect("lock") = Duration::from_millis(300);
    world.records.lock().expect("lock").push((
        crate::agent::Terminal(1),
        crate::agent::notes::Record {
            opener: None,
            keep_open: false,
        },
    ));
    let rig = Rig::over("survey-slow", world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let started = Instant::now();
    let survey = surveyed(&rig, "u@rasp:22");
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "the records were waited for"
    );
    assert!(survey.terminals.is_some());
    assert_eq!(survey.records.len(), 1);
}

// ─── this Mac's account ──────────────────────────────────────────────────

/// Asks for the account of this Mac and waits for what is told.
fn open_here(service: &Service) -> Result<String, Refusal> {
    let (tx, told) = mpsc::channel();
    service.open_here(move |outcome| {
        let _ = tx.send(outcome);
    });
    told.recv_timeout(Duration::from_secs(15)).expect("told")
}

#[test]
fn this_macs_account_is_made_once_dialed_like_any_other_and_written_in_the_ledger() {
    let ledger = Arc::new(Ledger::memory());
    // A terminal an earlier run of bateri left: the one a new kablo would renew.
    ledger.shown(
        local::ACCOUNT,
        &SessionId::new("t1").expect("an id"),
        Some(&PaneUuid::parse("0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0").expect("a pane")),
    );
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("here", world.clone(), ledger.clone(), END_GRACE);

    assert_eq!(open_here(&rig.service), Ok(local::ACCOUNT.to_owned()));
    until("the bridge", || world.count("carry") == 1);
    // kablo was looked for once, told the terminals of this account and no other, and nothing of
    // a server's was asked: there is no connection to make, no counter, no file to write.
    assert_eq!(world.count("install"), 1);
    assert_eq!(world.lives(), ["install:t1"]);
    for server_only in ["master", "files", "number", "records"] {
        assert_eq!(world.count(server_only), 0, "{server_only}");
    }
    let known = ledger.known(local::ACCOUNT).expect("in the ledger");
    assert!(known.is_local());
    assert_eq!(known.version, "0.2.0");

    // Asked again, it is told at once and kablo is not looked for again.
    assert_eq!(open_here(&rig.service), Ok(local::ACCOUNT.to_owned()));
    assert_eq!(world.count("install"), 1);
    assert_eq!(world.count("carry"), 1);
}

#[test]
fn an_account_of_this_mac_that_cannot_be_made_is_told_and_leaves_nothing_behind() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    let rig = Rig::kept("here-refused", world.clone(), ledger.clone(), END_GRACE);

    assert_eq!(open_here(&rig.service), Err(Refusal::plain()));
    assert!(ledger.known(local::ACCOUNT).is_none());
    assert_eq!(
        world.count("carry"),
        0,
        "no bridge for an account that is not there"
    );

    // The next request tries again, and this time kablo is there.
    world.install_refuses.store(false, Ordering::SeqCst);
    assert_eq!(open_here(&rig.service), Ok(local::ACCOUNT.to_owned()));
    until("the bridge", || world.count("carry") == 1);
}

/// A launch on a machine too busy to make this Mac's account in a moment: the panes are born at
/// once, none waits for it, and none is an ordinary shell for it — the account is made and every
/// pane, the ones that asked while it was being made and the one after, is given its terminal
/// (before, a pane that gave up on the wait made every pane for a minute after it an ordinary
/// shell, and the programs the terminals of a quit kept were shown by none of them).
#[test]
fn a_slow_account_does_not_make_any_pane_an_ordinary_one() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(1500, Ordering::SeqCst);
    let rig = Rig::kept("here-slow", world.clone(), ledger.clone(), END_GRACE);

    let asked = Instant::now();
    let streams: Vec<Stream> = (0..3).map(|_| ask_local(&rig, &a_pane())).collect();
    assert!(
        asked.elapsed() < Duration::from_millis(1000),
        "the panes were born without waiting for the account: {:?}",
        asked.elapsed()
    );
    assert!(streams.iter().all(|stream| stream.pid.get().is_none()));
    for stream in &streams {
        until("the terminal's process id", || stream.pid.get().is_some());
        assert!(!stream.status.is_ordinary());
        assert!(stream.silence.is_none());
    }
    // The one after it, with the account made, is a terminal too.
    let after = ask_local(&rig, &a_pane());
    until("its process id", || after.pid.get().is_some());
    assert!(!after.status.is_ordinary());
    assert_eq!(world.count("install"), 1);
    assert_eq!(ledger.terminals_of(local::ACCOUNT).len(), 4);
    assert!(
        world.lines.lock().expect("lock").is_empty(),
        "no refusal, no line"
    );
}

/// The seconds a step of a line about a wait says it took (`account 0.6 s`).
fn took(line: &str, step: &str) -> f64 {
    let after = line
        .split(&format!("{step} "))
        .nth(1)
        .unwrap_or_else(|| panic!("{step} in {line}"));
    after
        .split(' ')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("a number after {step} in {line}"))
}

#[test]
fn a_terminal_that_came_slowly_is_told_in_the_log_with_the_steps_it_waited_in() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(700, Ordering::SeqCst);
    world.next_number.store(7, Ordering::SeqCst);
    *world.number_takes.lock().expect("lock") = Duration::from_millis(300);
    world.slow_open_millis.store(500, Ordering::SeqCst);
    let rig = Rig::kept("local-slow-line", world.clone(), ledger, END_GRACE);
    let pane = a_pane();

    let _stream = open_local(&rig, &pane).expect("a terminal");
    let lines = world.lines.lock().expect("lock").clone();
    assert_eq!(lines.len(), 1, "one line for the wait: {lines:?}");
    let line = &lines[0];
    assert!(line.contains(pane.as_str()), "{line}");
    assert!(line.contains("(new) came after"), "{line}");
    // Where the time went: the account, then the number, and not the loop or the start.
    assert!(took(line, "account") >= 0.6, "{line}");
    assert!(took(line, "number") >= 0.2, "{line}");
    assert!(took(line, "queue") < 0.3, "{line}");
    assert!(took(line, "start") < 0.3, "{line}");
    let order: Vec<usize> = ["queue", "account", "number", "start", "server"]
        .iter()
        .map(|step| {
            line.find(step)
                .unwrap_or_else(|| panic!("{step} in {line}"))
        })
        .collect();
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{line}");

    // The next one finds the account made and is not told: it was not slow (the counter is not
    // either, or the threshold would need a margin the parallel gate does not give).
    *world.number_takes.lock().expect("lock") = Duration::ZERO;
    let before = world.lines.lock().expect("lock").len();
    let _second = open_local(&rig, &a_pane()).expect("a terminal");
    assert_eq!(world.lines.lock().expect("lock").len(), before);
}

/// A terminal that never comes is written nowhere else: the pane, when it says it is still
/// waiting (the wait line of its screen), has the service write one line with the step the wait is
/// in — the server's here, which was asked and has not said — and the steps it has been through.
/// A pane whose terminal has come says nothing.
#[test]
fn a_pane_that_says_it_still_waits_has_the_step_it_is_stuck_in_written_to_the_log() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-still-waiting",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    world.bridge().hold_created();
    let pane = a_pane();
    let stream = ask_local(&rig, &pane);
    // The loop has started the terminal on the bridge and waits for the server's word.
    until("the terminal asked for", || {
        ledger
            .local_terminal_of(&pane)
            .is_some_and(|terminal| world.bridge().has(&terminal))
    });
    stream.ops.still_waiting();
    let lines = world.lines.lock().expect("lock").clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(pane.as_str()), "{}", lines[0]);
    assert!(lines[0].contains("still has no terminal"), "{}", lines[0]);
    assert!(lines[0].contains("in `server`"), "{}", lines[0]);

    // The terminal comes: the wait is over, and a pane that says it waits (the line was due
    // when it came) writes nothing.
    world.bridge().release_created();
    until("the pid", || stream.pid.is_settled());
    let before = world.lines.lock().expect("lock").len();
    stream.ops.still_waiting();
    assert_eq!(world.lines.lock().expect("lock").len(), before);
}

/// The same line for a wait that is in the account: the step is the one named, with its time.
#[test]
fn a_pane_that_waits_for_the_account_says_so_in_the_log() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(600, Ordering::SeqCst);
    let rig = Rig::over("local-still-account", world.clone());
    let stream = ask_local(&rig, &a_pane());
    // The account is being made (the step is entered before the install is asked), and it takes
    // longer than this test needs.
    until("the account is being made", || world.count("install") >= 1);
    stream.ops.still_waiting();
    let lines = world.lines.lock().expect("lock").clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("in `account`"), "{}", lines[0]);
    until("the terminal", || stream.pid.is_settled());
}

#[test]
fn a_pane_that_is_not_given_a_terminal_is_told_in_the_log_with_why() {
    // A refusal the service gives says why, and no step.
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    let rig = Rig::kept(
        "local-refused-line-2",
        world.clone(),
        Arc::new(Ledger::memory()),
        END_GRACE,
    );
    let pane = a_pane();
    assert_eq!(open_local(&rig, &pane).err(), Some(Refusal::plain()));
    let lines = world.lines.lock().expect("lock").clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(pane.as_str()), "{}", lines[0]);
    assert!(
        lines[0].contains("the account of this Mac was refused"),
        "{}",
        lines[0]
    );
    assert!(!lines[0].contains("the wait was in"), "{}", lines[0]);
    // The same refusal, a moment later, is kept and says so.
    let again = a_pane();
    assert!(open_local(&rig, &again).is_err());
    let lines = world.lines.lock().expect("lock").clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("was refused 0."), "{}", lines[1]);
}

#[test]
fn a_terminal_is_this_macs_by_its_account_alone() {
    let shown = |account: &str| Shown {
        account: account.to_owned(),
        host: String::new(),
        argv: Vec::new(),
        terminal: SessionId::new("t1").expect("an id"),
        program: None,
        program_fresh: false,
        link: PaneLink::Live,
        taken_by: None,
    };
    assert!(shown(local::ACCOUNT).is_local());
    assert!(!shown("u@rasp:22").is_local());
    // A host that is empty is not what says it: the account is.
    assert!(
        !Shown {
            host: String::new(),
            ..shown("u@rasp:22")
        }
        .is_local()
    );
}

// ─── the panes of this Mac ───────────────────────────────────────────────

fn a_pane() -> PaneUuid {
    PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0").expect("a pane")
}

const MAC: Size = Size {
    cols: 100,
    rows: 30,
    xpixel: 800,
    ypixel: 600,
};

/// What the pane asks for: a shell under the identity bateri gives, with ten thousand rows.
fn a_shell() -> NewSession {
    let mut spec = NewSession::default();
    spec.argv = vec![b"/bin/zsh".to_vec(), b"-l".to_vec()];
    spec.env = vec![(b"TERM_PROGRAM".to_vec(), b"bateri".to_vec())];
    spec.cwd = Some(b"/tmp".to_vec());
    spec.history = Some(10_000);
    spec
}

/// The stream's ends as a pane's session has them, blocking and with a bound on a wait.
struct Pane {
    master: UnixStream,
    exit: UnixStream,
    status: Arc<StreamExit>,
    ops: Arc<dyn PtyOps>,
    pid: u32,
    silence: Option<Arc<bt_core::Silence>>,
}

impl Pane {
    fn of(stream: Stream) -> Pane {
        let master = UnixStream::from(stream.master);
        master.set_nonblocking(false).expect("blocking");
        master
            .set_read_timeout(Some(Duration::from_secs(15)))
            .expect("timeout");
        let exit = UnixStream::from(stream.exit);
        exit.set_read_timeout(Some(Duration::from_secs(15)))
            .expect("timeout");
        Pane {
            master,
            exit,
            status: stream.status,
            ops: stream.ops,
            pid: stream.pid.get().unwrap_or(0),
            silence: stream.silence,
        }
    }

    /// Reads until `bytes` has appeared in what was read.
    fn reads(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut read = Vec::new();
        let mut chunk = [0u8; 4096];
        while !read.windows(bytes.len()).any(|window| window == bytes) {
            let n = self.master.read(&mut chunk).unwrap_or_else(|error| {
                panic!(
                    "waiting for {:?}, read {:?}: {error}",
                    String::from_utf8_lossy(bytes),
                    String::from_utf8_lossy(&read)
                )
            });
            assert_ne!(n, 0, "the stream ended: {read:?}");
            read.extend_from_slice(&chunk[..n]);
        }
        read
    }
}

fn open_local(rig: &Rig, pane: &PaneUuid) -> Result<Stream, Refusal> {
    rig.service
        .open_local_wait(pane, a_shell(), MAC, Duration::from_secs(15))
}

/// What an ordinary shell for a pane is started with.
fn a_launch() -> bt_core::ChildLaunch {
    bt_core::ChildLaunch {
        argv: vec!["/bin/sh".to_owned()],
        env: vec![("TERM".to_owned(), "xterm-256color".to_owned())],
        cwd: None,
        size: PtySize {
            cols: 100,
            rows: 30,
            cell_width: 8,
            cell_height: 16,
        },
    }
}

/// A pane's request as the pane makes it: the stream is the pane's from this moment, and the
/// service answers when it can.
fn ask_local(rig: &Rig, pane: &PaneUuid) -> Stream {
    let (stream, ask) = LocalAsk::new(
        pane,
        a_shell(),
        MAC,
        a_launch(),
        rig.service.found_again(pane),
    )
    .expect("a request");
    rig.service.submit_local(ask);
    stream
}

#[test]
fn a_program_of_a_pane_of_this_mac_is_kept_only_while_it_said_how_to_come_back() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-program-kept",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let pane = a_pane();
    let mut spec = a_shell();
    crate::open_with::ask_for_program(&mut spec);
    spec.cwd = Some(b"/srv/app".to_vec());
    spec.env.push((b"PWD".to_vec(), b"/srv/app".to_vec()));
    // What the person's shell has goes to the program and is not written down with it.
    let persons = [("GITHUB_TOKEN".to_owned(), "a-secret".to_owned())];
    spec.env
        .insert(0, (b"GITHUB_TOKEN".to_vec(), b"a-secret".to_vec()));
    let _stream = rig
        .service
        .open_local_asked(&pane, spec, MAC, Duration::from_secs(15), |ask| {
            ask.kept_from(KeptFrom::Program { persons: &persons }, 1000)
        })
        .expect("a terminal");
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    until("told how to keep it", || world.bridge().kept(&id).is_some());
    let spec = world.bridge().kept(&id).cloned().expect("kept");
    assert!(spec.only_resume && !spec.takes_resume, "{spec:?}");
    assert_eq!(spec.program, Some(kablo_proto::v1::ProgramEnd::Closes));
    assert!(spec.cwd.is_none(), "{spec:?}");
    assert!(spec.env.iter().all(|(name, _)| name != b"PWD"), "{spec:?}");
    assert!(
        spec.env.iter().all(|(name, _)| name != b"GITHUB_TOKEN"),
        "{spec:?}"
    );
    assert!(
        spec.env.iter().any(|(name, _)| name == b"TERM_PROGRAM"),
        "{spec:?}"
    );
}

#[test]
fn a_shell_of_this_mac_is_kept_saying_that_it_brings_programs_back() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-shell-kept", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let _stream = rig
        .service
        .open_local_asked(&pane, a_shell(), MAC, Duration::from_secs(15), |ask| {
            ask.kept_from(KeptFrom::Shell { resumes: true }, 1000)
        })
        .expect("a terminal");
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    until("told how to keep it", || world.bridge().kept(&id).is_some());
    let spec = world.bridge().kept(&id).cloned().expect("kept");
    assert!(spec.takes_resume && !spec.only_resume, "{spec:?}");
    assert_eq!(spec.program, None);
}

#[test]
fn a_pane_of_this_mac_reads_its_terminals_bytes_as_they_are_and_types_into_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-pane", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();

    let stream = open_local(&rig, &pane).expect("a terminal");
    let mut mac = Pane::of(stream);
    // The terminal is there, started as asked, at the size asked, under the Mac's account.
    let terminals = ledger.terminals_of(local::ACCOUNT);
    assert_eq!(terminals.len(), 1, "{terminals:?}");
    let id = terminals[0].clone();
    assert!(id.as_str().starts_with("b-"));
    assert!(world.bridge().has(&id));
    assert_eq!(
        world.bridge().argv_of(&id),
        Some(&[b"/bin/zsh".to_vec(), b"-l".to_vec()][..])
    );
    assert_eq!(world.bridge().size_of(&id), Some(MAC));
    assert_eq!(ledger.pane_of(local::ACCOUNT, &id), Some(pane.clone()));
    // Kablo was put on this Mac once, and nothing of a server's was asked; the counter was, for
    // a number (there is none to give here: the terminal keeps the name it was made with).
    assert_eq!(world.count("install"), 1);
    assert_eq!(world.count("number"), 1);
    for server_only in ["master", "files", "records"] {
        assert_eq!(world.count(server_only), 0, "{server_only}");
    }

    // What the program writes is what the pane reads: no frame, every byte.
    let mut output = b"ready\r\n\x1b[31mred\x1b[0m".to_vec();
    output.extend(0..=255u8);
    world.bridge().write(&id, &output);
    let read = mac.reads(&output);
    assert!(read.ends_with(&output), "{read:?}");
    // What the pane types is what the program is typed.
    mac.master.write_all(b"ls -la\r").expect("typed");
    until("the keys typed", || {
        world.bridge().typed(&id) == b"ls -la\r"
    });
    // Its size is the terminal's, in the pixels the program is told.
    mac.ops.resize(
        mac.master.as_fd(),
        PtySize {
            cols: 120,
            rows: 40,
            cell_width: 8,
            cell_height: 16,
        },
    );
    until("the size", || {
        world.bridge().size_of(&id)
            == Some(Size {
                cols: 120,
                rows: 40,
                xpixel: 960,
                ypixel: 640,
            })
    });

    // It is not a server's pane: nothing that asks for a server's terminal finds it.
    assert!(rig.service.shown(&pane).is_none());
    assert!(rig.service.background(local::ACCOUNT).is_empty());
    assert!(rig.service.background_all().is_empty());
    assert!(world.changed().is_empty() && world.links().is_empty());
}

/// What is in front of the terminal of a pane of this Mac is news to the pane, once per change: a
/// program's view that waits behind a card goes when its program does, and a pane with no
/// connection of a server's has no other word of it.
#[test]
fn a_pane_of_this_mac_is_told_once_when_the_program_in_front_of_its_terminal_changes() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-news", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let _mac = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    assert_eq!(world.fronted(), 0, "nothing is in front yet");

    world.bridge().set_state(&id, saying("zsh"));
    until("told of the shell", || world.fronted() == 1);
    // Another program comes in front of the first: one piece of news, not two.
    world.bridge().set_state(&id, saying("demopen"));
    until("told of the program", || world.fronted() >= 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(world.fronted(), 2, "once for the change");
    // The same word again is no news.
    world.bridge().set_state(&id, saying("demopen"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(world.fronted(), 2, "the same program is no news");
    // The shell back in front is: that is the program's end.
    world.bridge().set_state(&id, saying("zsh"));
    until("told it is the shell again", || world.fronted() >= 3);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(world.fronted(), 3);
}

#[test]
fn the_end_of_the_program_reaches_the_pane_after_its_last_byte_with_the_status() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-exit", world.clone(), ledger.clone(), END_GRACE);
    let mut mac = Pane::of(open_local(&rig, &a_pane()).expect("a terminal"));
    // The process id the terminal's program has is the stream's.
    assert_eq!(mac.pid, crate::kablo::fake::FAKE_PID);
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);

    world.bridge().write(&id, b"goodbye\r\n");
    world.bridge().exit(&id, Exit::Code(7));
    // The pane's connection closes when the program has ended and everything it wrote is in the
    // socket; the status is written before the exit signal.
    let mut rest = Vec::new();
    mac.master.read_to_end(&mut rest).expect("to the end");
    assert_eq!(rest, b"goodbye\r\n");
    let mut signal = Vec::new();
    mac.exit.read_to_end(&mut signal).expect("the signal");
    assert_eq!(
        mac.status.status().and_then(|status| status.code()),
        Some(7)
    );
    // The ledger forgot the terminal, and so did the pane.
    until("the ledger", || {
        ledger.terminals_of(local::ACCOUNT).is_empty()
    });

    // A signal is no code.
    let mut other = Pane::of(open_local(&rig, &a_pane()).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    world.bridge().exit(&id, Exit::Signal(9));
    let mut signal = Vec::new();
    other.exit.read_to_end(&mut signal).expect("the signal");
    let status = other.status.status().expect("a status");
    assert_eq!(status.code(), None);
}

#[test]
fn letting_go_of_the_stream_leaves_the_terminal_running_and_only_a_request_ends_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-hangup", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let mac = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    assert_eq!(world.bridge().terminated(&id), None);

    // The session's end: the stream closes, and the terminal is the next bateri's to find — it
    // is not asked to end, and the ledger still has it for the pane.
    let Pane { ops, master, .. } = mac;
    ops.hangup(Some(0), master.as_fd());
    drop(master);
    rig.service.refresh_background();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(world.bridge().terminated(&id), None);
    assert!(world.bridge().has(&id));
    assert_eq!(ledger.local_terminal_of(&pane), Some(id.clone()));

    // The user's close says so first, and then the stream goes.
    let closing = PaneUuid::parse("6b2f3e4d-5c6b-4a89-9ea0-b6c5d4e3f201").expect("a pane");
    let other = Pane::of(open_local(&rig, &closing).expect("a terminal"));
    let other_id = ledger.local_terminal_of(&closing).expect("its terminal");
    rig.service.end(&closing);
    drop(other);
    until("the hang-up", || {
        world.bridge().terminated(&other_id) == Some(false)
    });
}

#[test]
fn a_pane_that_let_go_of_its_stream_while_its_terminal_was_on_the_way_leaves_no_terminal_behind() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-gave-up", world.clone(), ledger.clone(), END_GRACE);
    // The account is made, and the server is slow to say it made the next terminal.
    let first = ask_local(&rig, &a_pane());
    until("the first terminal", || first.pid.get().is_some());
    let before = ledger.terminals_of(local::ACCOUNT);
    world.bridge().hold_created();

    let stream = ask_local(&rig, &a_pane());
    until("the terminal asked for", || {
        ledger.terminals_of(local::ACCOUNT).len() == before.len() + 1
    });
    let id = ledger
        .terminals_of(local::ACCOUNT)
        .into_iter()
        .find(|id| !before.contains(id))
        .expect("the new terminal");
    // The pane lets go of its stream (its session ends) before the terminal has come.
    stream.ops.hangup(None, stream.master.as_fd());
    drop(stream);
    world.bridge().release_created();
    // It is made all the same, and ended as it comes: nobody will show it.
    until("the terminal ended", || {
        world.bridge().terminated(&id) == Some(false)
    });
    assert_eq!(world.bridge().terminated(&before[0]), None);
}

/// What a pane types and the size it says before its terminal is there is not lost: it waits in
/// the stream, in order, and reaches the terminal once it takes input — and the pane did not wait
/// to say it.
#[test]
fn what_a_pane_types_and_sizes_before_its_terminal_comes_reaches_it_in_order() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(800, Ordering::SeqCst);
    let rig = Rig::kept("local-early", world.clone(), ledger.clone(), END_GRACE);

    let mut mac = Pane::of(ask_local(&rig, &a_pane()));
    // The account is still being made: nothing has a terminal, and the pane types at once.
    mac.master.write_all(b"early one, ").expect("typed");
    mac.ops.resize(
        mac.master.as_fd(),
        PtySize {
            cols: 120,
            rows: 40,
            cell_width: 8,
            cell_height: 16,
        },
    );
    mac.master.write_all(b"early two\r").expect("typed");
    until("the terminal asked for", || {
        !ledger.terminals_of(local::ACCOUNT).is_empty()
    });
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    until("what was typed", || {
        world.bridge().typed(&id) == b"early one, early two\r"
    });
    until("the size", || {
        world.bridge().size_of(&id)
            == Some(Size {
                cols: 120,
                rows: 40,
                xpixel: 960,
                ypixel: 640,
            })
    });
    // And the pane that typed it is not told off for it: nothing was rung or dropped.
    world.bridge().write(&id, b"echoed\r\n");
    mac.reads(b"echoed");
}

/// A new pane whose terminal is on its way: its close ends the terminal when it comes, a quit that
/// ends the programs does not wait for what the server has not said and ends it too, and a quit
/// that keeps the programs leaves nothing of it for the pane that is gone.
#[test]
fn closing_a_new_pane_before_its_terminal_comes_ends_the_terminal_when_it_does() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-close-coming",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let first = ask_local(&rig, &a_pane());
    until("the first terminal", || first.pid.get().is_some());
    world.bridge().hold_created();

    let (closed, quit) = (
        PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
        PaneUuid::parse("7C3A4F5E-6D7C-8B9A-A9B8-C7D6E5F4A3B2").expect("a pane"),
    );
    let before = ledger.terminals_of(local::ACCOUNT);
    let closed_stream = ask_local(&rig, &closed);
    let quit_stream = ask_local(&rig, &quit);
    until("both terminals asked for", || {
        ledger.terminals_of(local::ACCOUNT).len() == before.len() + 2
    });
    let ids = |pane: &PaneUuid| {
        ledger
            .terminals_of(local::ACCOUNT)
            .into_iter()
            .find(|id| ledger.pane_of(local::ACCOUNT, id).as_ref() == Some(pane))
            .expect("the pane's terminal")
    };
    let (closed_id, quit_id) = (ids(&closed), ids(&quit));

    // The user closes the first pane: the stream is let go of after the close was said.
    rig.service.end(&closed);
    // The quit that ends the programs does not wait for a terminal that has not come.
    let asked = Instant::now();
    rig.service
        .end_all(std::slice::from_ref(&quit), Duration::from_secs(5));
    assert!(
        asked.elapsed() < Duration::from_secs(4),
        "{:?}",
        asked.elapsed()
    );
    world.bridge().release_created();
    until("both ended as they came", || {
        world.bridge().terminated(&closed_id) == Some(false)
            && world.bridge().terminated(&quit_id) == Some(false)
    });
    until("the other pane's ends too, whoever asked", || {
        world.bridge().terminated(&before[0]) == Some(false)
    });
    drop((closed_stream, quit_stream));
}

/// The terminal of a pane that was found again, whose process id has not come: the pane behaves
/// like the terminal it shows — its close closes it.
#[test]
fn the_close_of_a_pane_that_waits_for_a_found_terminal_closes_the_terminal() {
    let back = Comeback::leaves("local-found-close", b"x\r\n");
    let second = back.arrives();
    let found = {
        let (stream, ask) =
            LocalAsk::new(&back.pane, a_shell(), MAC, a_launch(), true).expect("a request");
        second.submit_local(ask);
        stream
    };
    assert!(found.silence.is_some(), "it starts with a past");
    // The user closes the pane before anything came: the close is said, and then the session lets
    // go of its stream.
    second.end(&back.pane);
    found.ops.hangup(None, found.master.as_fd());
    drop(found);
    until("the terminal ended", || {
        back.world.bridge().terminated(&back.terminal) == Some(false)
    });
    assert!(
        back.ledger.local_terminal_of(&back.pane).is_none(),
        "and it is not shown again"
    );
    second.stop();
}

/// A terminal that is refused: the pane is given an ordinary shell of this process behind its
/// stream and is told in a dim line why. The shell works — what is typed reaches it and what it
/// writes is read — its process id is its own, and the ledger has nothing for the pane.
#[test]
fn a_pane_that_is_refused_its_terminal_has_an_ordinary_shell_and_is_told_why() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    let rig = Rig::kept("local-ordinary", world.clone(), ledger.clone(), END_GRACE);

    let stream = ask_local(&rig, &a_pane());
    until("the shell", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    let shell = stream.pid.get().expect("the shell's process id");
    assert_ne!(Some(shell), Some(crate::kablo::fake::FAKE_PID));
    let mut mac = Pane::of(stream);
    let told = String::from_utf8_lossy(&mac.reads(b"ordinary shell")).into_owned();
    assert!(
        told.contains("the account of this Mac was refused"),
        "{told}"
    );
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"shell_said_42")).into_owned();
    assert!(read.contains("shell_said_42"), "{read}");
    assert!(ledger.terminals_of(local::ACCOUNT).is_empty());
    assert_eq!(world.count("carry"), 0);
}

/// The size a pane says while its terminal is on the way is the size of the ordinary shell it is
/// given instead: the shell is started with it, not with the size the pane was born with.
#[test]
fn the_ordinary_shell_of_a_refused_pane_has_the_size_the_pane_said_while_it_waited() {
    use std::os::fd::AsFd as _;
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    world.install_millis.store(500, Ordering::SeqCst);
    let rig = Rig::over("local-ordinary-size", world.clone());

    let stream = ask_local(&rig, &a_pane());
    stream.ops.resize(
        stream.master.as_fd(),
        PtySize {
            cols: 91,
            rows: 33,
            cell_width: 8,
            cell_height: 16,
        },
    );
    until("the shell", || stream.pid.get().is_some());
    let mut mac = Pane::of(stream);
    mac.master.write_all(b"stty size\n").expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"33 91")).into_owned();
    assert!(read.contains("33 91"), "{read}");
}

/// A pane that types before its terminal has come, and whose terminal then floods while the pane
/// reads nothing: it is let go of, the pane beside it goes on, and what the pane typed — before
/// the terminal came and after it was let go of — arrives in order, with ⌃C behind it.
#[test]
fn a_pane_that_typed_before_its_terminal_came_and_never_reads_is_let_go_of_and_still_types() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-early-flood",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let side_uuid = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1B1").expect("a pane");
    let mut side = Pane::of(open_local(&rig, &side_uuid).expect("a terminal"));
    let side_id = ledger.terminals_of(local::ACCOUNT).remove(0);

    world.bridge().hold_created();
    let stuck_uuid = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1B2").expect("a pane");
    let mut stuck = Pane::of(ask_local(&rig, &stuck_uuid));
    stuck.master.write_all(b"typed first, ").expect("typed");
    until("its terminal asked for", || {
        ledger.terminals_of(local::ACCOUNT).len() == 2
    });
    let stuck_id = ledger
        .terminals_of(local::ACCOUNT)
        .into_iter()
        .find(|id| *id != side_id)
        .expect("the pane's terminal");
    world.bridge().release_created();
    until("it streams to the pane", || {
        world.bridge().is_attached(&stuck_id)
    });
    // It floods, and the pane reads nothing.
    for number in 0..3 * HIGH_WATER / 1024 {
        world.bridge().write(&stuck_id, &kib_line(number));
    }
    until("the pane let go of", || {
        !world.bridge().is_attached(&stuck_id)
    });
    // The pane beside it goes on.
    world.bridge().write(&side_id, b"beside_flows\r\n");
    side.reads(b"beside_flows");
    // What was typed first is there, what is typed now follows it, and ⌃C is behind them.
    until("what was typed first", || {
        world.bridge().typed(&stuck_id) == b"typed first, "
    });
    stuck.master.write_all(b"typed later, ").expect("typed");
    until("what was typed later", || {
        world.bridge().typed(&stuck_id) == b"typed first, typed later, "
    });
    stuck.master.write_all(&[0x03]).expect("typed");
    until("⌃C behind it", || {
        world.bridge().typed(&stuck_id) == b"typed first, typed later, \x03"
    });
}

/// A pane whose terminal has not come when the layout is saved, or when bateri is lost, is not
/// lost and is not an ordinary shell on reopening — the terminal is the ledger's already (and is
/// found again), whichever kind it was.
#[test]
fn a_pane_without_its_terminal_when_the_layout_is_saved_comes_back_as_the_terminal_it_asked_for() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(300, Ordering::SeqCst);
    let first = Rig::kept("local-saved", world.clone(), ledger.clone(), END_GRACE);
    let (new_pane, found_pane) = (
        a_pane(),
        PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
    );

    // A terminal the ledger has for the second pane already, from an earlier bateri.
    let earlier = {
        let before = Rig::kept(
            "local-saved-before",
            world.clone(),
            ledger.clone(),
            END_GRACE,
        );
        let mac = Pane::of(open_local(&before, &found_pane).expect("a terminal"));
        let id = ledger.terminals_of(local::ACCOUNT).remove(0);
        drop(mac);
        before.service.stop();
        id
    };
    // Both ask, and neither has its terminal when the bateri is lost.
    world.install_millis.store(5000, Ordering::SeqCst);
    let second = Rig::kept(
        "local-saved-after",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let new_stream = ask_local(&second, &new_pane);
    let found_stream = ask_local(&second, &found_pane);
    assert!(new_stream.pid.get().is_none() && found_stream.pid.get().is_none());
    assert!(found_stream.silence.is_some() && new_stream.silence.is_none());
    // The layout is saved as it is: what the ledger keeps for the panes is not an ordinary
    // shell's — the found pane's terminal is the ledger's, and the new pane has no row at all
    // yet (its terminal was not asked for), which is what a pane that was never given one has.
    assert_eq!(ledger.local_terminal_of(&found_pane), Some(earlier.clone()));
    second.service.stop();
    drop((new_stream, found_stream));
    world.install_millis.store(0, Ordering::SeqCst);

    // The next bateri finds the found pane's terminal where it was, and asks again for the new.
    let third = Service::start_with(&second.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a service");
    let again = third
        .open_local_wait(&found_pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("its terminal again");
    assert!(again.silence.is_some(), "found again, past and all");
    assert_eq!(ledger.local_terminal_of(&found_pane), Some(earlier));
    let fresh = third
        .open_local_wait(&new_pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    assert!(!fresh.status.is_ordinary());
    third.stop();
    first.service.stop();
}

#[test]
fn where_kablo_cannot_be_put_the_pane_is_an_ordinary_one_and_the_step_is_not_repeated_at_once() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    let rig = Rig::over("local-refused", world.clone());

    assert_eq!(open_local(&rig, &a_pane()).err(), Some(Refusal::plain()));
    assert_eq!(open_local(&rig, &a_pane()).err(), Some(Refusal::plain()));
    assert_eq!(world.count("install"), 1, "the failed step is not repeated");
    assert_eq!(world.count("carry"), 0);
}

/// Runs until `ready`, asking for the next dial of this Mac's account as soon as the pause the
/// last failed one left would end — a bridge that cannot be reached is tried again after a pause
/// that doubles, and these tests are about the attempts, not the pauses.
fn redial_until(rig: &Rig, message: &str, mut ready: impl FnMut() -> bool) {
    let mut asked = Instant::now();
    until(message, || {
        if ready() {
            return true;
        }
        if asked.elapsed() >= Duration::from_millis(25) {
            asked = Instant::now();
            rig.service.retry_account(local::ACCOUNT);
        }
        false
    });
}

/// kablo that cannot be reached for the third attempt in a row is a pane that waits for nothing:
/// the new terminal it asked for is not coming, and it is given an ordinary shell with the reason
/// said in its own line — the same ending a server pane has, which is a plain `ssh` that says what
/// is the matter. Before, the pane of this Mac stayed on "Starting the terminal…" for as long as
/// kablo did not come, with nothing to say why (the hub let go of the panes of servers only).
#[test]
fn a_new_pane_whose_kablo_cannot_be_reached_is_an_ordinary_shell_that_says_why() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let rig = Rig::kept("local-unreached", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();

    let stream = ask_local(&rig, &pane);
    // Two failed attempts are not three.
    until("two attempts", || world.count("carry") >= 2);
    assert!(!stream.pid.is_settled(), "waiting still");
    redial_until(&rig, "a shell instead", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    assert!(
        world.count("carry") >= 3,
        "{} attempts",
        world.count("carry")
    );
    let mut mac = Pane::of(stream);
    let told = String::from_utf8_lossy(&mac.reads(b"ordinary shell")).into_owned();
    assert!(
        told.contains("kablo on this Mac could not be reached"),
        "{told}"
    );
    assert!(told.contains("attempts in a row"), "{told}");
    // The shell works, and no terminal is kept for the pane.
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    assert!(String::from_utf8_lossy(&mac.reads(b"shell_said_42")).contains("shell_said_42"));
    assert_eq!(ledger.local_terminal_of(&pane), None);
    // The log has the step the wait was in, as for every refusal.
    let lines = world.lines.lock().expect("lock").clone();
    assert!(
        lines.iter().any(
            |line| line.contains("is an ordinary one") && line.contains("could not be reached")
        ),
        "{lines:?}"
    );
}

/// A kablo that is not allowed to run (the bridge cannot be started for want of permission) is not
/// one that waits for a person to log in — the account of this Mac has none — and not one that
/// comes with time: the pane is given an ordinary shell at once, and says why, and the pane after
/// it is given its terminal when the kablo can be run again.
#[test]
fn a_new_pane_whose_kablo_is_not_allowed_to_run_is_an_ordinary_shell_that_says_why() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.carry_fails_with(Some(io::ErrorKind::PermissionDenied));
    let rig = Rig::kept(
        "local-denied",
        world.clone(),
        Arc::new(Ledger::memory()),
        END_GRACE,
    );

    let stream = ask_local(&rig, &a_pane());
    until("a shell instead", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    let mut mac = Pane::of(stream);
    let told = String::from_utf8_lossy(&mac.reads(b"ordinary shell")).into_owned();
    assert!(
        told.contains("kablo on this Mac could not be run"),
        "{told}"
    );
    drop(mac);

    // The next pane asks again, and is let go of in its turn while kablo cannot be run.
    let second = ask_local(
        &rig,
        &PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
    );
    until("a shell instead", || second.pid.get().is_some());
    assert!(second.status.is_ordinary());

    // kablo can be run again: the next one is given its terminal.
    world.carry_fails_with(None);
    let third = ask_local(
        &rig,
        &PaneUuid::parse("7C3A4F5E-6D7C-8B9A-A9B8-C7D6E5F4A3B2").expect("a pane"),
    );
    until("its terminal", || third.pid.get().is_some());
    assert!(!third.status.is_ordinary());
    assert_eq!(third.pid.get(), Some(crate::kablo::fake::FAKE_PID));
}

/// A pane that was let go of because kablo could not be reached has asked for a terminal that
/// may have been made: when the server's word comes late, or the connection that comes up finds
/// it, it is ended, and the ledger has no row for it — no shell runs where nobody sees it.
#[test]
fn a_terminal_that_comes_after_its_pane_was_let_go_of_is_ended_and_leaves_no_row() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-late", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    world.bridge().hold_created();
    let stream = ask_local(&rig, &pane);
    until("the terminal asked for", || {
        ledger
            .local_terminal_of(&pane)
            .is_some_and(|terminal| world.bridge().has(&terminal))
    });
    let id = ledger.local_terminal_of(&pane).expect("the terminal");

    // The connection goes and kablo cannot be reached: the pane is let go of.
    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    world.break_connection();
    redial_until(&rig, "a shell instead", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    assert_eq!(ledger.local_terminal_of(&pane), None);

    // kablo is back, and the server's word of the terminal comes late.
    world.carry_fails_with(None);
    world.bridge().release_created();
    redial_until(&rig, "the terminal ended", || {
        world.bridge().terminated(&id) == Some(false)
    });
    until("no row for it", || {
        !ledger.terminals_of(local::ACCOUNT).contains(&id)
    });
    drop(stream);
}

/// A connection that broke once, or a kablo that could not be run once, is not a kablo that is not
/// coming: the pane that waits is given its terminal, as it is where nothing breaks.
#[test]
fn a_pane_that_waits_through_one_broken_connection_or_one_missing_kablo_is_given_its_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-once", world.clone(), ledger.clone(), END_GRACE);
    let first = ask_local(&rig, &a_pane());
    until("the first terminal", || first.pid.get().is_some());

    // The connection breaks while the next terminal is on its way.
    world.bridge().hold_created();
    let pane = PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane");
    let stream = ask_local(&rig, &pane);
    until("asked", || {
        ledger
            .local_terminal_of(&pane)
            .is_some_and(|terminal| world.bridge().has(&terminal))
    });
    world.break_connection();
    redial_until(&rig, "dialed again", || world.count("carry") >= 2);
    world.bridge().release_created();
    redial_until(&rig, "the terminal", || stream.pid.get().is_some());
    assert!(!stream.status.is_ordinary());

    // The kablo cannot be run once.
    world.carry_fails_with(Some(io::ErrorKind::NotFound));
    world.break_connection();
    let third = PaneUuid::parse("7C3A4F5E-6D7C-8B9A-A9B8-C7D6E5F4A3B2").expect("a pane");
    let stream = ask_local(&rig, &third);
    let dials = world.count("carry");
    // Not asked to dial faster: a second kablo that cannot be run in a row is a pane let go of.
    until("the missing kablo", || world.count("carry") > dials);
    assert!(!stream.pid.is_settled(), "waiting still");
    world.carry_fails_with(None);
    redial_until(&rig, "the terminal", || stream.pid.get().is_some());
    assert!(!stream.status.is_ordinary());
}

/// When kablo is mended the next new pane is given its terminal: the attempt that fails does not
/// make the panes after it ordinary for a while, and a pane that is asked for while the account
/// waits out the pause of its last failed attempt makes that attempt at once.
#[test]
fn the_pane_after_a_kablo_that_could_not_be_reached_is_given_its_terminal_when_it_is_mended() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let rig = Rig::kept(
        "local-mended",
        world.clone(),
        Arc::new(Ledger::memory()),
        END_GRACE,
    );
    let first = ask_local(&rig, &a_pane());
    redial_until(&rig, "a shell instead", || first.pid.get().is_some());
    assert!(first.status.is_ordinary());

    // The pause the account waits out now is long; kablo is mended in the middle of it.
    world.carry_fails_with(None);
    let asked = Instant::now();
    let second = ask_local(
        &rig,
        &PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
    );
    until("its terminal", || second.pid.get().is_some());
    assert!(!second.status.is_ordinary());
    assert_eq!(second.pid.get(), Some(crate::kablo::fake::FAKE_PID));
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "dialed at once, not after the pause: {:?}",
        asked.elapsed()
    );
}

/// A terminal found again is told the process id of its program by the terminal itself, and not
/// only by kablo's list of the machine's terminals, which waits for every relay to answer: one that
/// is slow held back the pid of every pane, and one that did not answer it at all was listed with
/// no pid, which settled its pane with none — the pane never knew what ran in it. Such a row is no
/// answer: the pane waits, and is told when the terminal's relay answers.
#[test]
fn a_terminal_found_again_is_told_its_pid_by_itself_and_a_row_that_has_none_is_no_answer() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let first = Rig::kept("local-own-status", world.clone(), ledger.clone(), END_GRACE);
    // Two panes, each with its terminal; the second's relay will not answer.
    let (pane, other_pane) = (
        a_pane(),
        PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
    );
    let one = open_local(&first, &pane).expect("a terminal");
    let two = open_local(&first, &other_pane).expect("a terminal");
    let other = ledger.local_terminal_of(&other_pane).expect("its terminal");
    drop((one, two));
    first.service.stop();
    world.bridge().hold_lists();
    world.bridge().unanswering(&other);

    let second = Service::start_with(&first.dir, world.clone(), ledger.clone(), END_GRACE)
        .expect("a second service");
    let ask = |pane: &PaneUuid| {
        let (stream, ask) =
            LocalAsk::new(pane, a_shell(), MAC, a_launch(), second.found_again(pane))
                .expect("a request");
        second.submit_local(ask);
        stream
    };
    let stream = ask(&pane);
    let unanswered = ask(&other_pane);
    // The list waits; the terminal says its pid itself.
    until("the pid, from the terminal", || {
        stream.pid.get() == Some(crate::kablo::fake::FAKE_PID)
    });
    until("the other asked", || world.bridge().unanswered(&other) > 0);
    assert!(!unanswered.pid.is_settled(), "its relay has not answered");

    // The list comes, with a row that says nothing of the other's program, and then its relay
    // answers: in that order, on the one connection.
    {
        let mut bridge = world.bridge();
        bridge.release_lists();
        bridge.answers(&other);
    }
    until("the other's pid, when its relay answers", || {
        unanswered.pid.get() == Some(crate::kablo::fake::FAKE_PID)
    });
    assert!(!unanswered.status.is_ordinary());
    assert_eq!(ledger.local_terminal_of(&other_pane), Some(other));
    second.stop();
}

/// A terminal found again may have a program that lives: it is waited for however long kablo does
/// not come, and is neither ended nor made an ordinary shell for the reason a new one is.
#[test]
fn a_terminal_found_again_is_waited_for_while_kablo_cannot_be_reached() {
    let back = Comeback::leaves("local-found-unreached", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    let mut asked = Instant::now();
    until("four attempts", || {
        if asked.elapsed() >= Duration::from_millis(25) {
            asked = Instant::now();
            second.retry_account(local::ACCOUNT);
        }
        back.world.count("carry") >= carries + 4
    });
    assert!(!stream.status.is_ordinary());
    assert!(!stream.pid.is_settled(), "waiting still");
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone())
    );
    // The connection comes, and the terminal is shown with what it wrote meanwhile.
    back.world.carry_fails_with(None);
    let mut asked = Instant::now();
    until("the terminal is back", || {
        if asked.elapsed() >= Duration::from_millis(25) {
            asked = Instant::now();
            second.retry_account(local::ACCOUNT);
        }
        stream.pid.get() == Some(crate::kablo::fake::FAKE_PID)
    });
    assert!(!stream.status.is_ordinary());
}

#[test]
fn a_pane_of_this_mac_that_the_counter_numbers_is_started_under_its_number() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(5);
    let rig = Rig::kept("local-numbered", world.clone(), ledger.clone(), END_GRACE);
    let (first, second) = (
        a_pane(),
        PaneUuid::parse("6B2F3E4D-5C6B-7A89-98A7-B6C5D4E3F2A1").expect("a pane"),
    );

    let _one = open_local(&rig, &first).expect("a terminal");
    let _two = open_local(&rig, &second).expect("a terminal");
    // The number the command and the Mac share (`p5`), and the next, never twice.
    let mut terminals: Vec<String> = ledger
        .terminals_of(local::ACCOUNT)
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    terminals.sort();
    assert_eq!(terminals, ["p5", "p6"]);
    let id = SessionId::new("p5").expect("an id");
    assert_eq!(ledger.pane_of(local::ACCOUNT, &id), Some(first));
    assert!(world.bridge().has(&id));
}

#[test]
fn a_pane_a_program_gave_a_number_to_is_started_under_that_number_and_not_counted_again() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(9);
    let rig = Rig::kept("local-named", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let name = SessionId::new("p3").expect("an id");

    rig.service.expect_name(&pane, name.clone());
    let _stream = open_local(&rig, &pane).expect("a terminal");
    assert_eq!(
        ledger.terminals_of(local::ACCOUNT),
        std::slice::from_ref(&name)
    );
    assert_eq!(ledger.pane_of(local::ACCOUNT, &name), Some(pane));
    assert!(world.bridge().has(&name));
    assert_eq!(world.count("number"), 0, "the number was given already");
}

#[test]
fn a_pane_written_in_the_ledger_before_it_exists_is_shown_the_terminal_a_program_started() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.counts_from(9);
    let rig = Rig::kept("local-registered", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    // `bateri split -- htop`: the script started `p3`, and the Mac wrote which pane shows it
    // before the pane was made.
    let program = world.bridge().add("p3", MAC);
    ledger.shown(local::ACCOUNT, &program, Some(&pane));
    world.bridge().write(&program, b"htop's screen");

    let mut mac = Pane::of(open_local(&rig, &pane).expect("its terminal"));
    assert_eq!(
        ledger.terminals_of(local::ACCOUNT),
        std::slice::from_ref(&program)
    );
    mac.reads(b"htop's screen");
    mac.master.write_all(b"q").expect("typed");
    until("the key typed", || world.bridge().typed(&program) == b"q");
    assert_eq!(
        world.count("number"),
        0,
        "no terminal was made, none is numbered"
    );
}

#[test]
fn the_files_of_this_mac_are_written_again_when_its_level_changes() {
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::new("local-files");
    // Nothing is made yet: nothing to write, and the account will write them as it is made.
    rig.service.rewrite_files(local::ACCOUNT);
    let rig = Rig::over("local-files-account", world.clone());
    let _mac = Pane::of(open_local(&rig, &a_pane()).expect("a terminal"));
    assert_eq!(world.count("files"), 0);
    rig.service.rewrite_files(local::ACCOUNT);
    until("the files written", || world.count("files") == 1);
}

/// A setting that every machine's files hold (an agent's hook) is written to the accounts that are
/// connected — and to no server that is not: a connection is not made for a file. What is not
/// written now is written by the first new terminal's step, since the account's files are asked
/// for again either way.
#[test]
fn a_setting_every_machine_has_is_written_to_the_connected_accounts_only() {
    let rig = Rig::new("rewrite-all");
    let pane = pane_named(&rig.world);
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    until("the pane found live", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.link == PaneLink::Live)
    });
    rig.service.rewrite_all_files();
    until("the connected account's files written", || {
        rig.world.count("files") == 1
    });

    // The network goes with the connection: the account is there, nobody is connected to it.
    rig.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    rig.world.break_connection();
    until("the pane told", || {
        rig.world.links() == [(pane.clone(), PaneLink::Reconnecting)]
    });
    rig.service.rewrite_all_files();
    // Asked for by name, which does not look at the connection: it is written, the one for all
    // is not.
    rig.service.rewrite_files("u@rasp:22");
    until("the file asked for by name", || {
        rig.world.count("files") >= 2
    });
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        rig.world.count("files"),
        2,
        "no write for a server that is not connected"
    );
}

/// Two writes of one account's files end in the order they were asked for, whatever each takes:
/// the last reads the setting last, so a hook switched on and off in a moment is not left behind.
#[test]
fn the_files_of_an_account_are_written_one_at_a_time() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.files_millis.store(150, Ordering::SeqCst);
    let rig = Rig::over("local-files-order", world.clone());
    let _mac = Pane::of(open_local(&rig, &a_pane()).expect("a terminal"));
    for _ in 0..3 {
        rig.service.rewrite_files(local::ACCOUNT);
    }
    until("three writes", || world.count("files") == 3);
    assert_eq!(world.most_at_once.load(Ordering::SeqCst), 1);
}

#[test]
fn a_program_on_this_mac_that_calls_the_app_is_taken_like_one_on_a_server() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.mail.store(true, Ordering::SeqCst);
    let ledger = Arc::new(Ledger::memory());
    let rig = Rig::kept("local-mail", world, ledger.clone(), END_GRACE);
    let pane = a_pane();
    let _mac = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let terminal = ledger.terminals_of(local::ACCOUNT).remove(0);

    let stream = program_opens(&rig, Some(&terminal));
    rig.world.bridge().sender_data(stream, b"bateri 2\nls\n");
    rig.world.bridge().sender_eof(stream);
    let letter = rig.world.letter();
    // This Mac's account, no host to name, the terminal kablo says it is from.
    assert_eq!(letter.account, local::ACCOUNT);
    assert_eq!((letter.host.as_str(), letter.argv.len()), ("", 0));
    assert_eq!(letter.from, Some(terminal));
    assert_eq!(letter.bytes, b"bateri 2\nls\n");
}

#[test]
fn panes_that_wait_for_the_account_of_this_mac_share_the_making_of_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-two", world.clone(), ledger.clone(), END_GRACE);

    let panes: Vec<Stream> = (0..3).map(|_| ask_local(&rig, &a_pane())).collect();
    for stream in &panes {
        until("the terminal's process id", || stream.pid.get().is_some());
        assert!(!stream.status.is_ordinary());
        assert_eq!(stream.pid.get(), Some(crate::kablo::fake::FAKE_PID));
    }
    assert_eq!(world.count("install"), 1);
    assert_eq!(world.count("carry"), 1);
    assert_eq!(ledger.terminals_of(local::ACCOUNT).len(), 3);
}

// ─── panes that take nothing, or little ────────────────────────────────

/// A line of 1 KiB that says which it is.
fn kib_line(number: usize) -> Vec<u8> {
    let mut line = format!("{number:08}").into_bytes();
    line.resize(1023, b'x');
    line.push(b'\n');
    line
}

/// Reads lines of [`kib_line`] from `pane` until `last` has come, each the one after the one
/// before; returns when it has.
fn reads_kib_lines(pane: &mut Pane, first: usize, last: usize) {
    let mut next = first;
    let mut partial = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    while next <= last {
        let n = pane.master.read(&mut chunk).expect("the terminal's bytes");
        assert_ne!(n, 0, "the stream ended before line {next}");
        partial.extend_from_slice(&chunk[..n]);
        while partial.len() >= 1024 {
            let line: Vec<u8> = partial.drain(..1024).collect();
            assert_eq!(&line[..8], format!("{next:08}").as_bytes(), "line {next}");
            next += 1;
        }
    }
}

/// A pane that takes nothing of what its terminal wrote stands in the way of every terminal of
/// the account, the answer to a new one with them (every pane of this Mac shares the bridge's
/// stream): once it has taken nothing for [`HOLD_STALL`] it is let go of — its terminal's stream
/// is stopped, the server keeping what the program writes — and the panes beside it go on and a
/// terminal asked for is made. When it reads, it is given what it was owed first and then what
/// the terminal wrote since, in order and none twice, and how the program ended.
#[test]
fn a_pane_that_takes_nothing_is_let_go_of_so_the_ones_beside_it_go_on_and_it_is_given_the_rest() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-stuck", world.clone(), ledger.clone(), END_GRACE);
    let stuck_pane = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1B7").expect("a pane");
    let mut stuck = Pane::of(open_local(&rig, &stuck_pane).expect("a terminal"));
    let mut beside = Pane::of(open_local(&rig, &a_pane()).expect("a terminal"));
    let terminals = ledger.terminals_of(local::ACCOUNT);
    let (stuck_id, beside_id) = (terminals[0].clone(), terminals[1].clone());

    // Its program writes three times what the bridge lets wait, and the pane reads none of it.
    let lines = 3 * HIGH_WATER / 1024;
    for number in 0..lines {
        world.bridge().write(&stuck_id, &kib_line(number));
    }
    let began = Instant::now();
    while rig.service.queued(local::ACCOUNT).unwrap_or(0) <= HIGH_WATER {
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "the queue never rose"
        );
        thread::sleep(Duration::from_millis(2));
    }

    // The pane beside it is told what its terminal wrote, and a third terminal is made.
    world.bridge().write(&beside_id, b"beside\r\n");
    beside.reads(b"beside\r\n");
    let third = open_local(&rig, &a_pane()).expect("a terminal while the first is stuck");
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "the panes beside it were held back for {:?}",
        began.elapsed()
    );
    assert_eq!(ledger.terminals_of(local::ACCOUNT).len(), 3);
    assert!(
        rig.service.queued(local::ACCOUNT).unwrap_or(0) < HIGH_WATER,
        "what it is owed still counts: {:?}",
        rig.service.queued(local::ACCOUNT)
    );
    assert!(
        world.bridge().attaches(&stuck_id).len() == 1,
        "its stream was stopped and the server was asked for no more than the one attach yet"
    );
    // The log says which pane, what it showed and how much it was owed — once.
    let said = let_go_lines(&world);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(stuck_pane.as_str()), "{}", said[0]);
    assert!(said[0].contains("showing a plain terminal"), "{}", said[0]);
    assert!(owed_in(&said[0]) > 0, "{}", said[0]);

    // The program goes on writing and ends while the pane takes nothing.
    for number in lines..lines + 100 {
        world.bridge().write(&stuck_id, &kib_line(number));
    }
    world.bridge().exit(&stuck_id, Exit::Code(3));

    // It reads: everything, in order, and then the end.
    reads_kib_lines(&mut stuck, 0, lines + 99);
    let mut end = [0u8; 1];
    assert_eq!(stuck.master.read(&mut end).expect("the end"), 0);
    assert_eq!(
        stuck.status.status().and_then(|status| status.code()),
        Some(3)
    );
    let attaches = world.bridge().attaches(&stuck_id);
    assert_eq!(attaches.len(), 2, "{attaches:?}");
    // And how long it was let go of, when it reads again — one line for the pair.
    until("the line of its return", || {
        !taken_back_lines(&world).is_empty()
    });
    let back = taken_back_lines(&world);
    assert_eq!(back.len(), 1, "{back:?}");
    assert!(back[0].contains(stuck_pane.as_str()), "{}", back[0]);
    assert!(back[0].contains("let go of for "), "{}", back[0]);
    assert_eq!(let_go_lines(&world).len(), 1, "no second line for it");
    // From the byte after the last it was given (some of what its terminal wrote was not
    // taken from the server when it was let go of), and not from the start.
    let given = attaches[1].0;
    assert!(
        given > 0 && given < (lines * 1024) as u64,
        "it was attached again from byte {given}"
    );
    drop(third);
}

/// The lines of a pane that is let go of and of its return say what the pane shows from what the
/// service was told, and read nothing of the ledger's file: the loop would read and parse it under
/// the ledger's lock for every such line, while the panes it is for wait.
#[test]
fn the_lines_of_a_pane_let_go_of_and_of_its_return_read_nothing_of_the_ledgers_file() {
    let dir = scratch("local-stuck-file");
    let ledger = Arc::new(Ledger::open(dir.join("ledger")));
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-stuck-file-svc",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let pane = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1B8").expect("a pane");
    let mut stuck = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    // A program in it opened a view: the application writes it in the ledger for the next
    // bateri, and tells the service.
    ledger.set_view(local::ACCOUNT, &id, true, Some("demo"));
    rig.service.view_changed(&id, true, Some("demo"));

    let lines = 3 * HIGH_WATER / 1024;
    for number in 0..lines {
        world.bridge().write(&id, &kib_line(number));
    }
    let read_before = ledger.loads();
    until("the line of the pane let go of", || {
        !let_go_lines(&world).is_empty()
    });
    let said = let_go_lines(&world);
    assert!(
        said[0].contains("showing the view of the program \"demo\""),
        "{}",
        said[0]
    );
    reads_kib_lines(&mut stuck, 0, lines - 1);
    until("the line of its return", || {
        !taken_back_lines(&world).is_empty()
    });
    assert!(
        taken_back_lines(&world)[0].contains("the view of the program \"demo\""),
        "{:?}",
        taken_back_lines(&world)
    );
    assert_eq!(
        ledger.loads(),
        read_before,
        "the ledger's file was read for the lines"
    );
    // The view closes: the next line says a plain terminal.
    rig.service.view_changed(&id, false, None);
    drop(stuck);
    rig.service.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the loop keeps of a program's view in a terminal of this Mac goes with the terminal: when
/// its program ends, and when the terminal found again is not there and the pane is given a new
/// one.
#[test]
fn the_view_kept_for_a_terminal_goes_when_the_terminal_does() {
    let dir = scratch("local-view-forgotten");
    let ledger = Arc::new(Ledger::open(dir.join("ledger")));
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-view-forgotten-svc",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let pane = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1C9").expect("a pane");
    let stream = open_local(&rig, &pane).expect("a terminal");
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    rig.service.view_changed(&id, true, Some("demo"));
    until("the view kept", || rig.service.kept_counts().views == 1);
    world.bridge().exit(&id, Exit::Code(0));
    until("the terminal gone from the ledger", || {
        ledger.local_terminal_of(&pane).is_none()
    });
    assert_eq!(
        rig.service.kept_counts().views,
        0,
        "the ended terminal's view"
    );
    drop(stream);
    rig.service.stop();
    let _ = std::fs::remove_dir_all(&dir);

    // Found again with a view the ledger had for it, and not there: the pane's new terminal has
    // no view, and nothing is kept of the old one's.
    let back = Comeback::leaves("local-view-found-gone", b"x\r\n");
    back.ledger
        .set_view(local::ACCOUNT, &back.terminal, true, Some("pen"));
    back.world.bridge().exit(&back.terminal, Exit::Code(0));
    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    assert_ne!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone()),
        "a new terminal"
    );
    assert_eq!(
        second.kept_counts().views,
        0,
        "the view of the one not there"
    );
    drop(stream);
    second.stop();
}

/// A terminal found again whose pane had a program's view open, as the bateri before wrote it in
/// the ledger: the line of the pane that is let go of names that program, though the application
/// has not said anything of a view yet.
#[test]
fn the_line_of_a_pane_let_go_of_names_the_view_the_ledger_had_for_its_terminal_found_again() {
    let back = Comeback::leaves("local-stuck-found-view", b"x\r\n");
    back.ledger
        .set_view(local::ACCOUNT, &back.terminal, true, Some("pen"));
    let second = back.arrives();
    let stuck = Pane::of(
        second
            .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
            .expect("its terminal"),
    );
    until("its terminal streams to it", || {
        back.world.bridge().is_attached(&back.terminal)
    });
    for number in 0..3 * HIGH_WATER / 1024 {
        back.world.bridge().write(&back.terminal, &kib_line(number));
    }
    until("the line of the pane let go of", || {
        !let_go_lines(&back.world).is_empty()
    });
    let said = let_go_lines(&back.world);
    assert!(
        said[0].contains("showing the view of the program \"pen\""),
        "{}",
        said[0]
    );
    drop(stuck);
    second.stop();
}

/// The lines of the log that say a pane was let go of.
fn let_go_lines(world: &Fake) -> Vec<String> {
    let lines = world.lines.lock().expect("lock");
    lines
        .iter()
        .filter(|line| line.contains("took nothing of what its terminal wrote"))
        .cloned()
        .collect()
}

/// The lines of the log that say a pane that was let go of is streamed to again.
fn taken_back_lines(world: &Fake) -> Vec<String> {
    let lines = world.lines.lock().expect("lock");
    lines
        .iter()
        .filter(|line| line.contains("was let go of for "))
        .cloned()
        .collect()
}

/// The bytes a line of a pane let go of says it was owed (`(3145728 bytes owed)`).
fn owed_in(line: &str) -> usize {
    let before = line.split(" bytes owed)").next().expect("a line");
    before
        .rsplit('(')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("no bytes owed in {line}"))
}

/// A pane of this Mac, `uuid`, that took nothing of what its terminal wrote (three times what the
/// bridge lets wait) and has been let go of for it: its terminal's stream is stopped. Returns the
/// pane and its terminal.
fn a_pane_let_go_of(rig: &Rig, ledger: &Ledger, uuid: &str) -> (Pane, PaneUuid, SessionId) {
    a_pane_let_go_of_showing(rig, ledger, uuid, None)
}

/// [`a_pane_let_go_of`] for a pane whose terminal's record has a view of `program` open.
fn a_pane_let_go_of_showing(
    rig: &Rig,
    ledger: &Ledger,
    uuid: &str,
    view: Option<&str>,
) -> (Pane, PaneUuid, SessionId) {
    let pane = PaneUuid::parse(uuid).expect("a pane");
    let stuck = Pane::of(open_local(rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    // A program's view in it: the application writes it in the ledger and tells the service, as
    // `hold_service::view_changed` does.
    if let Some(program) = view {
        ledger.set_view(local::ACCOUNT, &id, true, Some(program));
        rig.service.view_changed(&id, true, Some(program));
    }
    until("its terminal streams to it", || {
        rig.world.bridge().is_attached(&id)
    });
    for number in 0..3 * HIGH_WATER / 1024 {
        rig.world.bridge().write(&id, &kib_line(number));
    }
    until("the pane let go of", || {
        !rig.world.bridge().is_attached(&id)
    });
    (stuck, pane, id)
}

/// Waits until the terminal is let go of again after something said to it brought its stream
/// back: what was said has been served, which only an attached terminal does.
fn let_go_of_again(rig: &Rig, id: &SessionId) {
    until("let go of again", || !rig.world.bridge().is_attached(id));
}

/// A pane that is let go of for not reading what its terminal wrote is not one that has nothing
/// to say: its keys, its size, the request to clear its past and to drop what its program left
/// unread, and its closing all reach the terminal — which only a terminal that streams is told
/// of — however long it takes nothing. The stream comes back for each, with the view the first
/// attach had and none of what only a first attach does, and stops again when the pane is still
/// taking nothing.
#[test]
fn a_pane_that_is_let_go_of_still_types_sizes_and_asks_of_its_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-let-go-says",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let (stuck, pane, id) = a_pane_let_go_of(&rig, &ledger, "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A1");
    let mut master = stuck.master.try_clone().expect("a clone");
    let said = world.lines.lock().expect("lock").len();

    // ⌃C: typed to the terminal, in a stream that comes back for it, with the view it had.
    master.write_all(&[0x03]).expect("typed");
    until("⌃C typed", || world.bridge().typed(&id) == [0x03]);
    let attaches = world.bridge().attaches(&id);
    assert_eq!(attaches.len(), 2, "{attaches:?}");
    let (first, again) = (
        attaches[0].1.expect("a view"),
        attaches[1].1.expect("a view"),
    );
    assert!(
        first.every_byte,
        "the premise: the pane asks for every byte"
    );
    let mut sent_again = first;
    sent_again.picture = false;
    sent_again.take = false;
    assert_eq!(
        again, sent_again,
        "the view it had, field by field, as it was sent"
    );
    let_go_of_again(&rig, &id);

    // Its size.
    stuck.ops.resize(
        stuck.master.as_fd(),
        PtySize {
            cols: 120,
            rows: 40,
            cell_width: 8,
            cell_height: 16,
        },
    );
    until("the size", || {
        world.bridge().size_of(&id)
            == Some(Size {
                cols: 120,
                rows: 40,
                xpixel: 960,
                ypixel: 640,
            })
    });
    let_go_of_again(&rig, &id);

    // Clearing its history, and what its program left unread.
    rig.service.forget_past(&pane);
    until("the past forgotten", || world.bridge().forgotten(&id) == 1);
    // What the person cleared goes from what is kept on disk too.
    assert_eq!(world.bridge().forgot_memory_only(&id), Some(false));
    let_go_of_again(&rig, &id);
    stuck.ops.drop_input(false);
    until("the input dropped", || {
        world.bridge().input_dropped(&id).len() == 1
    });
    let_go_of_again(&rig, &id);
    assert_eq!(world.bridge().typed(&id), [0x03], "nothing else was typed");
    // What it says to its terminal is no news: no line for each key, size and request.
    assert_eq!(
        world.lines.lock().expect("lock").len(),
        said,
        "{:?}",
        world.lines.lock().expect("lock")
    );

    // Closing it ends its terminal, and it is told that it has: it streams for that.
    rig.service.end(&pane);
    until("the hang-up", || {
        world.bridge().terminated(&id) == Some(false)
    });
    until("the terminal forgotten once it ended", || {
        ledger.terminals_of(local::ACCOUNT).is_empty()
    });
}

/// A pane that shows the view of a program says so in the line that tells it was let go of, with
/// the name the program gave itself: the log tells a pane that waits on a page from one that
/// waits on a shell.
#[test]
fn the_log_says_which_program_the_view_of_a_pane_that_is_let_go_of_belongs_to() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-let-go-view",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let (_stuck, _pane, _id) = a_pane_let_go_of_showing(
        &rig,
        &ledger,
        "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A3",
        Some("pen"),
    );
    let said = let_go_lines(&world);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("showing the view of the program \"pen\""),
        "{}",
        said[0]
    );
}

/// A quit that ends the programs ends the terminal of a pane that is let go of and waits to be
/// told that it has; one that keeps them leaves it running, in the ledger for the next launch.
#[test]
fn a_quit_ends_the_terminal_of_a_pane_that_is_let_go_of_and_the_one_that_keeps_leaves_it() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-let-go-quits",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let (_ended, ends, ending) =
        a_pane_let_go_of(&rig, &ledger, "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A2");
    let started = Instant::now();
    rig.service
        .end_all(std::slice::from_ref(&ends), Duration::from_secs(10));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "it was told that its terminal ended, and did not wait out the quit's time"
    );
    assert_eq!(world.bridge().terminated(&ending), Some(false));
    assert!(ledger.terminals_of(local::ACCOUNT).is_empty());

    // The quit that keeps the programs asks nothing of the terminal of a pane that is let go of.
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-let-go-keeps",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let (_kept, _pane, kept) =
        a_pane_let_go_of(&rig, &ledger, "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A3");
    rig.service.stop();
    assert_eq!(world.bridge().terminated(&kept), None);
    assert!(world.bridge().has(&kept));
    assert_eq!(ledger.terminals_of(local::ACCOUNT), [kept]);
}

/// A paste that is more than the window of what the server holds for a terminal goes into a
/// pane that is let go of whole and in order: the stream comes back for the first of it, the
/// server's answers that open the window are taken while the stream is stopped and bring it back
/// for the next, however many times that takes.
#[test]
fn a_paste_that_is_more_than_the_window_goes_whole_into_a_pane_that_is_let_go_of() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-let-go-paste",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let (stuck, _pane, id) =
        a_pane_let_go_of(&rig, &ledger, "5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1A4");
    let paste: Vec<u8> = (0..2 * 1024 * 1024usize)
        .map(|at| u8::try_from(at % 251 + 1).expect("a byte"))
        .collect();
    let writer = {
        let mut master = stuck.master.try_clone().expect("a clone");
        let paste = paste.clone();
        thread::spawn(move || master.write_all(&paste).expect("pasted"))
    };
    let began = Instant::now();
    while world.bridge().typed(&id).len() < paste.len() {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "only {} of {} bytes came",
            world.bridge().typed(&id).len(),
            paste.len()
        );
        thread::sleep(Duration::from_millis(20));
    }
    writer.join().expect("the writer");
    assert!(
        world.bridge().typed(&id) == paste,
        "what came is not what was pasted"
    );
    eprintln!(
        "MEASURE paste: {} bytes into a pane that takes nothing, in {:?}, {} attaches",
        paste.len(),
        began.elapsed(),
        world.bridge().attaches(&id).len()
    );
}

/// An account whose panes cannot be let go of runs no clock while it is held back: the reader of
/// its bridge waits for the count to go down and nothing looks again and again at what it cannot
/// change. This Mac's account runs one.
#[test]
fn an_account_whose_panes_cannot_be_let_go_of_has_no_clock_while_it_is_held_back() {
    let queue = Arc::new(Queue::new(false));
    queue.raise(HIGH_WATER + 1);
    let (told, heard) = mpsc::channel();
    let waiting = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            let _ = told.send(matches!(queue.wait(), Waited::Open));
        })
    };
    assert!(
        heard.recv_timeout(3 * HOLD_STALL).is_err(),
        "it said something before the count went down"
    );
    queue.lower(2);
    assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(true));
    waiting.join().expect("the waiter");

    // And the service's stopping ends the wait: nobody is left to be told.
    let queue = Arc::new(Queue::new(false));
    queue.raise(HIGH_WATER + 1);
    let (told, heard) = mpsc::channel();
    let waiting = {
        let queue = Arc::clone(&queue);
        thread::spawn(move || {
            let _ = told.send(matches!(queue.wait(), Waited::Closed));
        })
    };
    assert!(heard.recv_timeout(HOLD_STALL).is_err());
    queue.close();
    assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(true));
    waiting.join().expect("the waiter");

    // Which account's is which.
    let rig = Rig::new("clocks");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let ledger = Arc::new(Ledger::memory());
    let here = Rig::kept(
        "clocks-here",
        Fake::new(Bridge::new(Age::Current)),
        ledger,
        END_GRACE,
    );
    let _mac = open_local(&here, &a_pane()).expect("a terminal");
    let queues = |rig: &Rig, account: &str| {
        let queues = rig
            .service
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queues.get(account).map(|queue| queue.stallable)
    };
    assert_eq!(queues(&here, local::ACCOUNT), Some(true));
    assert_eq!(queues(&rig, "u@rasp:22"), Some(false));
}

/// The relay of a terminal stops waiting for a client that stands still after a second
/// (`STALL_LIMIT` in kablo's `relay.rs`), and what this takes to let go of a pane that takes
/// nothing must come well before that ([`HOLD_STALL`]'s documentation): the stuck pane's terminal
/// and the slow one beside it share the bridge, which stands still while the stuck one is not
/// let go of. The limit is read from kablo's source at the revision bateri pins; that this finds
/// nothing, or a limit this is not well under, fails, so that a kablo that changes it does not
/// pass unseen.
#[test]
fn the_time_a_pane_may_take_nothing_is_well_under_the_time_the_relay_waits_for_a_client() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = std::fs::read_to_string(manifest.join("../../Cargo.toml")).expect("Cargo.toml");
    let rev = workspace
        .lines()
        .find(|line| line.starts_with("kablo-proto"))
        .and_then(|line| line.split("rev = \"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .expect("the revision of kablo that bateri pins");
    let cargo_home = std::env::var_os("CARGO_HOME").map_or_else(
        || std::path::PathBuf::from(std::env::var_os("HOME").expect("a home")).join(".cargo"),
        std::path::PathBuf::from,
    );
    let mut sources = Vec::new();
    if let Ok(checkouts) = std::fs::read_dir(cargo_home.join("git/checkouts")) {
        for repository in checkouts.flatten() {
            if repository
                .file_name()
                .to_string_lossy()
                .starts_with("kablo-")
                && let Ok(revisions) = std::fs::read_dir(repository.path())
            {
                for checkout in revisions.flatten() {
                    if rev.starts_with(&*checkout.file_name().to_string_lossy()) {
                        sources.push(checkout.path().join("crates/kablo/src/relay.rs"));
                    }
                }
            }
        }
    }
    let relay = sources
        .iter()
        .find(|path| path.exists())
        .unwrap_or_else(|| panic!("kablo's relay.rs at {rev} is in none of {sources:?}"));
    let text = std::fs::read_to_string(relay).expect("relay.rs");
    let limit = text
        .lines()
        .find(|line| line.starts_with("const STALL_LIMIT: Duration"))
        .unwrap_or_else(|| panic!("{} names no STALL_LIMIT", relay.display()));
    let number = |after: &str| {
        limit
            .split(after)
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .and_then(|digits| digits.trim().parse::<u64>().ok())
    };
    let limit = number("from_secs(")
        .map(Duration::from_secs)
        .or_else(|| number("from_millis(").map(Duration::from_millis))
        .unwrap_or_else(|| panic!("a STALL_LIMIT this cannot read: {limit}"));
    // The limit is read from the source at the pinned revision; the relay that runs in the heavy
    // tests is the release the sibling repository built. Said to be one and the same, or said
    // not to have been compared.
    let source_version = relay
        .ancestors()
        .nth(4)
        .and_then(|root| std::fs::read_to_string(root.join("Cargo.toml")).ok())
        .and_then(|manifest| {
            let package = manifest.split("[workspace.package]").nth(1)?;
            let version = package.lines().find(|line| line.starts_with("version"))?;
            Some(version.split('"').nth(1)?.to_owned())
        })
        .expect("the version of the kablo at the pinned revision");
    let dist = std::env::var_os("KABLO_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../../kablo/dist"));
    match crate::kablo::install::Bundle::open(&dist) {
        // A release of kablo is its source's version. A development release, which `make
        // kablo-bump` builds at a commit that is not one (`make dist`), is that version, `-dev`
        // and, after a `+`, the commit it was built at: the one this tree pins.
        Ok(bundle) => {
            let version = bundle.version();
            let development = version
                .strip_prefix(&format!("{source_version}-dev+"))
                .is_some_and(|built| !built.is_empty() && rev.starts_with(built));
            assert!(
                version == source_version || development,
                "the relay the heavy tests run ({version}) is not the one whose STALL_LIMIT was read ({source_version} at {rev})"
            );
        }
        Err(_) => eprintln!(
            "NOT COMPARED: no kablo release to run ({}); the limit was read from the source of {source_version}",
            dist.display()
        ),
    }
    assert!(
        3 * HOLD_STALL <= limit,
        "HOLD_STALL is {HOLD_STALL:?} and kablo's relay waits for a client {limit:?}: at 1.1 s against a second the slow pane beside a stuck one was given a picture three times in three"
    );
}

#[test]
fn the_bridge_is_held_while_what_is_queued_is_past_the_mark_and_a_clock_runs_only_then() {
    let queue = Queue::new(true);
    // Below the mark nothing is waited for and nothing is timed.
    assert!(matches!(queue.wait(), Waited::Open));
    // Past it, the wait ends when what is queued goes down...
    queue.arrive(HIGH_WATER + 1);
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(50));
            queue.settled(HIGH_WATER + 1);
        });
        assert!(matches!(queue.wait(), Waited::Open));
    });
    // ...and when it does not, it says so after [`HOLD_STALL`], however much goes down in
    // between and stays past the mark: one pane taking a little does not say that the one beside
    // it does.
    queue.raise(HIGH_WATER + 5 * 16 * 1024);
    let started = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..4 {
                thread::sleep(Duration::from_millis(100));
                queue.lower(16 * 1024);
            }
        });
        assert!(matches!(queue.wait(), Waited::Stalled));
    });
    assert!(started.elapsed() >= HOLD_STALL, "{:?}", started.elapsed());
    assert!(
        started.elapsed() < 3 * HOLD_STALL,
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn what_a_holder_is_owed_counts_until_it_is_let_go_of_and_what_it_takes_moves_it() {
    let queue = Arc::new(Queue::default());
    let load = Load::new();
    load.add(100, &queue);
    assert_eq!(queue.bytes(), 100);
    // It has taken nothing for longer than the limit: stalled. A limit well above what a thread
    // that is not run for a moment loses, and the wait is what makes the next assertion say
    // something: a write that did not move the holder would leave it stalled.
    let limit = Duration::from_millis(300);
    thread::sleep(limit + Duration::from_millis(150));
    assert!(load.stalled(Instant::now(), limit));
    // It takes some: that is moving, however little.
    assert!(!load.wrote(40));
    assert_eq!(queue.bytes(), 60);
    let now = Instant::now();
    assert!(!load.stalled(now, limit));
    assert!(load.stalled(now + Duration::from_secs(2), limit));
    // Let go of: what it is owed stops counting, and it is told when it has taken all.
    load.uncount();
    assert_eq!(queue.bytes(), 0);
    assert!(!load.stalled(now + Duration::from_secs(2), limit));
    load.add(10, &queue);
    assert_eq!(queue.bytes(), 0);
    assert!(!load.wrote(60));
    assert!(load.wrote(10));
    load.recount();
    load.add(5, &queue);
    assert_eq!(queue.bytes(), 5);
    assert!(!load.wrote(5));
    assert_eq!(queue.bytes(), 0);

    // The writer takes the last of it while the holder is being let go of: it said nothing, as it
    // does not of a holder that is counted, and letting go says that nothing is owed.
    load.add(7, &queue);
    assert!(!load.wrote(7));
    assert!(load.uncount());
}

// ─── a pane that comes back to its terminal ─────────────────────────────

/// A launch after the bateri that showed `pane` was gone: the first service stopped, the program
/// went on writing, and a second one binds the same place over the same ledger and server.
struct Comeback {
    ledger: Arc<Ledger>,
    world: Arc<Fake>,
    first: Rig,
    pane: PaneUuid,
    terminal: SessionId,
}

impl Comeback {
    /// A pane with a terminal that has written `before`; then the bateri goes.
    fn leaves(name: &str, before: &[u8]) -> Comeback {
        let ledger = Arc::new(Ledger::memory());
        let world = Fake::new(Bridge::new(Age::Current));
        let first = Rig::kept(name, world.clone(), ledger.clone(), END_GRACE);
        let pane = a_pane();
        let mut mac = Pane::of(open_local(&first, &pane).expect("a terminal"));
        let terminal = ledger.terminals_of(local::ACCOUNT).remove(0);
        world.bridge().write(&terminal, before);
        mac.reads(before);
        drop(mac);
        first.service.stop();
        Comeback {
            ledger,
            world,
            first,
            pane,
            terminal,
        }
    }

    /// The next bateri.
    fn arrives(&self) -> Service {
        Service::start_with(
            &self.first.dir,
            self.world.clone(),
            self.ledger.clone(),
            END_GRACE,
        )
        .expect("a second service")
    }
}

/// A terminal that comes back with a past larger than what the bridge lets wait for slow panes
/// ([`HIGH_WATER`]): the pane does not read it before it is given its stream, and it is given its
/// stream only once the server's list says the terminal is still there. Counted with what the
/// account's panes have not taken, that past stopped the bridge before the list could come, the
/// pane gave up and was an ordinary shell — and so was every pane after it, the bridge never
/// moving again. The pane is given its terminal and reads the whole of its past.
#[test]
fn a_terminal_with_a_past_larger_than_the_bridge_holds_back_is_shown_again() {
    let back = Comeback::leaves("local-large-past", b"one\r\n");
    let id = back.terminal.clone();
    let line = [b'x'; 1023];
    for _ in 0..(3 * HIGH_WATER / 1024) {
        back.world.bridge().write(&id, &line);
        back.world.bridge().write(&id, b"\n");
    }
    back.world.bridge().write(&id, b"last\r\n");

    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(10))
        .expect("its terminal, past and all");
    assert_eq!(stream.pid.get(), Some(crate::kablo::fake::FAKE_PID));
    let mut mac = Pane::of(stream);
    // Read to the end of the past, looking only at what came last.
    let mut read = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    while !read.ends_with(b"last\r\n") {
        let n = mac.master.read(&mut chunk).expect("the terminal's bytes");
        assert_ne!(n, 0, "the stream ended after {} bytes", read.len());
        read.extend_from_slice(&chunk[..n]);
    }
    assert!(read.starts_with(b"one\r\n"));
    assert!(read.len() > 3 * HIGH_WATER, "{}", read.len());
    second.stop();
}

#[test]
fn a_pane_that_comes_back_is_shown_its_terminal_from_the_first_byte_and_told_how_far_that_is_the_past()
 {
    let back = Comeback::leaves("local-back", b"one\r\n");
    let id = back.terminal.clone();
    // The program goes on while nobody reads; the server answered the questions up to byte 7,
    // which is inside the second line.
    back.world.bridge().write(&id, b"two\r\n");
    back.world.bridge().answer_until(&id, 7);
    back.world.bridge().write(&id, b"three\r\n");

    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("its terminal");
    // The terminal is the one the pane had, not a new one, and its program's process id comes
    // with the server's word.
    assert_eq!(
        back.ledger.terminals_of(local::ACCOUNT),
        std::slice::from_ref(&id)
    );
    assert_eq!(stream.pid.get(), Some(crate::kablo::fake::FAKE_PID));
    let mut mac = Pane::of(stream);
    let past = mac.silence.clone().expect("a terminal that has a past");
    // Everything the server has, from the first byte.
    assert_eq!(mac.reads(b"three"), b"one\r\ntwo\r\nthree\r\n");
    let (offset, view) = back.world.bridge().attaches(&id).pop().expect("an attach");
    assert_eq!(offset, 0);
    let view = view.expect("a view");
    assert!(
        !view.picture_if_answered,
        "the pane holds the answers back itself: bytes, not a picture in their place"
    );
    // The past is the part the questions of which were answered, and it is complete.
    until("the past said", || past.is_closed());
    assert_eq!(past.reach(), 7);
    // The pane that comes back is the terminal's holder: what it types reaches the program.
    mac.master.write_all(b"typed\r").expect("typed");
    until("the keys typed", || {
        back.world.bridge().typed(&id) == b"typed\r"
    });
    second.stop();
}

#[test]
fn a_terminal_whose_start_the_server_no_longer_has_is_shown_as_a_picture_that_is_all_past() {
    let back = Comeback::leaves("local-back-picture", b"aaaa\r\n");
    let id = back.terminal.clone();
    back.world.bridge().write(&id, b"bbbb\r\ncccc\r\n");
    back.world.bridge().retain_last(&id, 6);
    back.world.bridge().answer_until(&id, 18);

    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("its terminal");
    let mut mac = Pane::of(stream);
    let past = mac.silence.clone().expect("a past");
    let picture = Bridge::picture_of(18);
    let read = mac.reads(&picture);
    until("the past said", || past.is_closed());
    // The picture's bytes — the reset in front and the screen — are the past, and the stream goes
    // on from the picture's end with nothing owed.
    assert_eq!(past.reach(), read.len() as u64);
    second.stop();
}

#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn after_a_launch_that_did_not_settle_a_pane_is_shown_a_picture_that_is_all_past_and_the_past_is_forgotten()
 {
    let back = Comeback::leaves("local-back-unsettled", b"one\r\n");
    let id = back.terminal.clone();
    back.world.bridge().write(&id, b"two\r\n");
    back.world.bridge().answer_until(&id, 7);
    back.world.past.store(false, Ordering::SeqCst);

    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("its terminal");
    assert_eq!(
        back.ledger.terminals_of(local::ACCOUNT),
        std::slice::from_ref(&id)
    );
    let mut mac = Pane::of(stream);
    let past = mac.silence.clone().expect("a terminal shown again");
    // A picture of the screen from now on, and none of the bytes it was made of.
    let picture = Bridge::picture_of(10);
    let read = mac.reads(&picture);
    assert!(!read.windows(3).any(|bytes| bytes == b"one"), "{read:?}");
    let (offset, view) = back.world.bridge().attaches(&id).pop().expect("an attach");
    assert_eq!(offset, kablo_proto::v1::OFFSET_END);
    assert!(view.expect("a view").picture);
    // The picture is the past, although the server had answered the questions only up to a byte
    // before it: it is read muted, all of it.
    until("the past said", || past.is_closed());
    assert_eq!(past.reach(), read.len() as u64);
    // And the server forgets what came before it, so the bateri after this one is not given those
    // bytes either.
    until("the past forgotten", || {
        back.world.bridge().forgotten(&id) == 1
    });
    // Only the running terminal's: what is kept of it on disk stays.
    assert_eq!(back.world.bridge().forgot_memory_only(&id), Some(true));
    drop(mac);
    second.stop();

    back.world.past.store(true, Ordering::SeqCst);
    let third = back.arrives();
    let mut mac = Pane::of(
        third
            .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
            .expect("its terminal"),
    );
    let read = mac.reads(&picture);
    assert!(!read.windows(3).any(|bytes| bytes == b"one"), "{read:?}");
    let (offset, _) = back.world.bridge().attaches(&id).pop().expect("an attach");
    assert_eq!(
        offset, 0,
        "from the first byte, which the server no longer has"
    );
    third.stop();
}

#[test]
fn a_terminal_the_server_does_not_have_is_made_again_for_the_pane_and_the_old_one_is_let_go_of() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-back-gone", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    // The ledger has a terminal for the pane that the server (a Mac that restarted) does not.
    let lost = SessionId::new("b-00000000000000000000000000000001").expect("a name");
    ledger.remember(
        &local::host(),
        &Installed {
            target: kablo_proto::install::Target::MacosAarch64,
            version: "0.2.0".to_owned(),
            path: String::new(),
            fresh: false,
            census: None,
        },
    );
    ledger.shown(local::ACCOUNT, &lost, Some(&pane));

    let stream = open_local(&rig, &pane).expect("a terminal all the same");
    // The pane was born over a past (the ledger had a terminal for it), and the past is empty.
    let past = stream.silence.clone().expect("a stream with a past");
    assert!(past.is_closed() && past.reach() == 0, "no past to read");
    let made = ledger
        .local_terminal_of(&pane)
        .expect("the pane's terminal");
    assert_ne!(made, lost);
    assert!(world.bridge().has(&made));
    // The one that is not there is not found again: marked to end, and forgotten once the server
    // says, to the question the pane asked the terminal itself, that it does not have it.
    until("the one that is not there forgotten", || {
        !ledger.terminals_of(local::ACCOUNT).contains(&lost)
    });
    assert!(!ledger.ending(local::ACCOUNT).contains(&lost));
}

/// A list without a terminal is no word that it is gone: kablo reads its sockets before its
/// sleeping terminals, so one started again as the list is read is in neither half. The pane has
/// its terminal all the same, and the ledger keeps it as it was.
#[test]
fn a_list_without_a_terminal_that_is_there_does_not_end_it() {
    let back = Comeback::leaves("local-back-unlisted", b"x\r\n");
    back.world.bridge().unlisted(&back.terminal);
    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone())
    );
    assert!(!back.ledger.ending(local::ACCOUNT).contains(&back.terminal));
    drop(stream);
    second.stop();
}

/// kablo dies under a running bateri and the program cannot be started again: the pane keeps its
/// stream and is given a new shell on it, under a line that says why, and the terminal it was
/// showing keeps its row, for a later launch to try.
#[test]
fn a_shown_terminal_that_cannot_be_started_again_leaves_the_pane_a_new_shell() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-unrevived", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let mut mac = Pane::of(
        rig.service
            .open_local_kept_wait(&pane, a_shell(), MAC, Duration::from_secs(15))
            .expect("a terminal"),
    );
    let first = ledger.terminals_of(local::ACCOUNT).remove(0);
    world.bridge().write(&first, b"x\r\n");
    mac.reads(b"x\r\n");

    world.bridge().fails_to_revive(&first);
    world.break_connection();
    mac.reads(b"could not be started again (no such program)");
    until("the pane's new terminal", || {
        ledger
            .local_terminal_of(&pane)
            .is_some_and(|terminal| terminal != first)
    });
    let second = ledger.local_terminal_of(&pane).expect("a terminal");
    // The ledger names it before the server is asked for it.
    until("the server has it", || world.bridge().has(&second));
    world.bridge().write(&second, b"back\r\n");
    mac.reads(b"back\r\n");
    mac.master.write_all(b"ls\r").expect("typed");
    until("what is typed reaching the new terminal", || {
        world.bridge().typed(&second) == b"ls\r"
    });
    assert!(ledger.terminals_of(local::ACCOUNT).contains(&first));
    assert!(!ledger.ending(local::ACCOUNT).contains(&first));
    assert!(rig.service.unshown_local(&[]).iter().all(|id| *id != first));
    rig.service.stop();
}

#[test]
fn a_terminal_whose_program_ended_while_the_bateri_was_away_is_made_again_for_the_pane() {
    let back = Comeback::leaves("local-back-ended", b"x\r\n");
    back.world.bridge().exit(&back.terminal, Exit::Code(0));
    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    let past = stream.silence.clone().expect("a stream with a past");
    assert!(
        past.is_closed() && past.reach() == 0,
        "the pane is given a new terminal, whichever of the list and the end came first"
    );
    let made = back
        .ledger
        .local_terminal_of(&back.pane)
        .expect("a terminal");
    assert_ne!(made, back.terminal);
    assert!(back.ledger.ending(local::ACCOUNT).contains(&back.terminal));
    second.stop();
}

/// The pane's request as a program's pane makes it ([`LocalAsk::goes_with_its_terminal`]). The
/// pane's ends are set up before the request is handed over: a stream whose far end is shut
/// refuses the socket's options.
fn ask_for_a_program(service: &Service, pane: &PaneUuid, shown_again: bool) -> Pane {
    let (stream, mut ask) =
        LocalAsk::new(pane, a_shell(), MAC, a_launch(), shown_again).expect("a request");
    ask.goes_with_its_terminal();
    let mac = Pane::of(stream);
    service.submit_local(ask);
    mac
}

/// The pane's stream ends — its bytes, then its exit signal — as a pane's whose program ended.
fn ends(mac: &mut Pane) {
    let mut rest = Vec::new();
    mac.master
        .read_to_end(&mut rest)
        .expect("the stream ends, and is not given a terminal");
    let mut signal = Vec::new();
    mac.exit.read_to_end(&mut signal).expect("the exit signal");
    assert!(!mac.status.is_ordinary(), "no ordinary shell either");
}

/// The twin of the one above for a program's pane (`bateri split -- ls`): the program ended
/// before the pane came for its terminal, and the pane goes with it — it is not given a new
/// terminal, which would be a shell nobody asked for under a number that is not the one the
/// command said.
#[test]
fn a_programs_pane_whose_terminal_ended_before_it_came_goes_with_it_and_gets_no_shell() {
    let back = Comeback::leaves("local-program-ended", b"x\r\n");
    back.world.bridge().exit(&back.terminal, Exit::Code(3));
    let second = back.arrives();
    let mut mac = ask_for_a_program(&second, &back.pane, second.found_again(&back.pane));
    ends(&mut mac);
    // How the program ended, where the server said it before the pane asked.
    let code = mac.status.status().and_then(|status| status.code());
    assert!(matches!(code, None | Some(3)), "{code:?}");
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        None,
        "no terminal is made for the pane"
    );
    assert!(back.ledger.ending(local::ACCOUNT).contains(&back.terminal));
    second.stop();
}

/// The same when the ledger let go of the terminal before the request was taken up: the pane
/// was born to show a terminal (its stream has a past), and finds none.
#[test]
fn a_programs_pane_born_for_a_terminal_the_ledger_no_longer_has_goes_and_gets_no_shell() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-program-forgot",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let pane = a_pane();
    let mut mac = ask_for_a_program(&rig.service, &pane, true);
    ends(&mut mac);
    assert!(ledger.terminals_of(local::ACCOUNT).is_empty(), "none made");
}

/// A program's pane that was born for a new terminal (a path opened with a click, whose program
/// the pane starts itself) has no terminal to miss: it is given its terminal as any pane is.
#[test]
fn a_programs_pane_born_for_a_new_terminal_is_given_one() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept(
        "local-program-new",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let pane = a_pane();
    let mac = ask_for_a_program(&rig.service, &pane, false);
    until("its terminal, made", || {
        ledger
            .local_terminal_of(&pane)
            .is_some_and(|made| world.bridge().has(&made))
    });
    drop(mac);
}

/// What a pane types while the terminal it shows again is not yet known to be there goes to the
/// terminal it is given in its place, and none of it to the one the server does not have.
#[test]
fn what_a_pane_types_before_the_server_says_its_terminal_is_gone_goes_to_the_new_one() {
    let back = Comeback::leaves("local-back-typed", b"x\r\n");
    back.world.bridge().exit(&back.terminal, Exit::Code(0));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let mut mac = Pane::of(stream);
    mac.master.write_all(b"typed_early\n").expect("typed");
    until("a new terminal for the pane", || {
        back.ledger
            .local_terminal_of(&back.pane)
            .is_some_and(|made| made != back.terminal)
    });
    let made = back
        .ledger
        .local_terminal_of(&back.pane)
        .expect("a terminal");
    until("what was typed", || {
        back.world.bridge().typed(&made) == b"typed_early\n"
    });
    assert!(back.world.bridge().typed(&back.terminal).is_empty());
    second.stop();
}

/// A pane's terminal, on its way, and the person chose an ordinary shell instead: the pane has the
/// shell at once and is told it was the choice, what is typed reaches it, and the terminal that was
/// asked for is ended when it comes — nobody would show it, and it leaves no row.
#[test]
fn an_ordinary_shell_chosen_for_a_new_terminal_on_its_way_ends_the_terminal_when_it_comes() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-chose-new", world.clone(), ledger.clone(), END_GRACE);
    world.bridge().hold_created();
    let stream = ask_local(&rig, &a_pane());
    until("its terminal asked for", || {
        ledger.terminals_of(local::ACCOUNT).len() == 1
    });
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    assert!(!stream.pid.is_settled(), "waiting");

    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    assert_ne!(stream.pid.get(), Some(crate::kablo::fake::FAKE_PID));
    let mut mac = Pane::of(stream);
    let told = String::from_utf8_lossy(&mac.reads(b"ordinary shell")).into_owned();
    assert!(told.contains("you chose it"), "{told}");
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"shell_said_42")).into_owned();
    assert!(read.contains("shell_said_42"), "{read}");

    // The terminal comes to nobody: it is ended, and no row is left for it.
    world.bridge().release_created();
    until("the terminal ended as it came", || {
        world.bridge().terminated(&id) == Some(false)
    });
    // Nobody shows it: the ledger no longer has it for the pane (it is marked to end).
    assert_eq!(ledger.local_terminal_of(&a_pane()), None);
    assert!(
        world.bridge().typed(&id).is_empty(),
        "what the pane typed went to the shell and not to the terminal"
    );
    // The holder the terminal was asked through is gone, and the loop keeps no pane for it.
    until("no pane kept for a holder that is gone", || {
        rig.service.kept_counts().panes == 0
    });
}

/// The choice is made while the account of this Mac is still being made — nothing has been asked of
/// the server: the pane has its shell at once, and no terminal is started when the account comes.
#[test]
fn an_ordinary_shell_chosen_while_the_account_is_made_is_given_at_once_and_no_terminal_follows() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_millis.store(1500, Ordering::SeqCst);
    let rig = Rig::kept(
        "local-chose-early",
        world.clone(),
        ledger.clone(),
        END_GRACE,
    );
    let stream = ask_local(&rig, &a_pane());
    thread::sleep(Duration::from_millis(100));
    stream.ops.ordinary_instead();
    let began = Instant::now();
    until("the shell", || stream.pid.get().is_some());
    assert!(
        began.elapsed() < Duration::from_millis(1000),
        "the choice waited for the account: {:?}",
        began.elapsed()
    );
    assert!(stream.status.is_ordinary());
    // The account comes, and starts nothing for the pane.
    thread::sleep(Duration::from_millis(1800));
    assert!(ledger.terminals_of(local::ACCOUNT).is_empty());
}

/// A terminal found again whose list does not come: the pane has an ordinary shell instead, and
/// the terminal — its program may live — is not ended, and stays in the ledger with the pane. The
/// pane's close ends it, as the close of any pane ends the pane's terminal; so does a quit that
/// ends the programs.
#[test]
fn an_ordinary_shell_chosen_for_a_terminal_found_again_leaves_the_terminal_running_until_the_pane_closes()
 {
    let back = Comeback::leaves("local-chose-found", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    until("an attempt", || back.world.count("carry") > carries);
    assert!(!stream.pid.is_settled(), "waiting for the terminal");

    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    let mut mac = Pane::of(stream);
    let told = String::from_utf8_lossy(&mac.reads(b"ordinary shell")).into_owned();
    assert!(told.contains("you chose it"), "{told}");
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"shell_said_42")).into_owned();
    assert!(read.contains("shell_said_42"), "{read}");

    // The terminal is left as it was: in the ledger with its pane, asked nothing.
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone())
    );
    assert_eq!(back.world.bridge().terminated(&back.terminal), None);
    // Closing the pane that has the shell ends the terminal it left running too: nothing of the
    // pane is left for a quit, a launch or the list to find.
    drop(mac);
    second.end(&back.pane);
    until("marked to end", || {
        back.ledger.local_terminal_of(&back.pane).is_none()
    });
    assert!(!second.left_running(&back.pane));
    // Whenever the connection comes, it is ended.
    back.world.carry_fails_with(None);
    let mut asked = Instant::now();
    until("the terminal ended", || {
        if asked.elapsed() >= Duration::from_millis(25) {
            asked = Instant::now();
            second.retry_account(local::ACCOUNT);
        }
        back.world.bridge().terminated(&back.terminal).is_some()
    });
    second.stop();
}

/// A quit that ends the programs ends a terminal found again that the pane left running for a
/// shell of its own choosing: the quit asked for no program to outlive it.
#[test]
fn a_quit_that_ends_the_programs_ends_the_terminal_a_pane_left_running_for_an_ordinary_shell() {
    let back = Comeback::leaves("local-chose-found-quit", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    until("an attempt", || back.world.count("carry") > carries);
    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());

    second.end_all(std::slice::from_ref(&back.pane), Duration::from_millis(300));
    assert!(
        back.ledger.local_terminal_of(&back.pane).is_none(),
        "marked to end"
    );
    // Whenever the connection comes, it is ended.
    back.world.carry_fails_with(None);
    let mut asked = Instant::now();
    until("the terminal ended", || {
        if asked.elapsed() >= Duration::from_millis(25) {
            asked = Instant::now();
            second.retry_account(local::ACCOUNT);
        }
        back.world.bridge().terminated(&back.terminal).is_some()
    });
    drop(stream);
    second.stop();
}

/// The terminal a pane was to be shown again is not on the server, and the new one made instead is
/// on its way: the choice gives the pane a shell on the stream a holder carries already, and the
/// new terminal is ended when it comes.
#[test]
fn an_ordinary_shell_chosen_for_the_new_terminal_that_took_the_place_of_a_found_one_ends_it_when_it_comes()
 {
    let back = Comeback::leaves("local-chose-gone", b"x\r\n");
    back.world.bridge().exit(&back.terminal, Exit::Code(0));
    back.world.bridge().hold_created();
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    until("a new terminal asked for the pane", || {
        back.ledger
            .local_terminal_of(&back.pane)
            .is_some_and(|made| made != back.terminal)
    });
    let made = back
        .ledger
        .local_terminal_of(&back.pane)
        .expect("a terminal");
    assert!(!stream.pid.is_settled(), "waiting for it");

    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    let mut mac = Pane::of(stream);
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"shell_said_42")).into_owned();
    assert!(read.contains("shell_said_42"), "{read}");

    back.world.bridge().release_created();
    until("the new terminal ended as it came", || {
        back.world.bridge().terminated(&made) == Some(false)
    });
    assert!(back.world.bridge().typed(&made).is_empty());
    second.stop();
}

/// The lines of the log that say a pane is an ordinary one: one per wait that ended so.
fn ordinary_lines(world: &Fake) -> Vec<String> {
    let lines = world.lines.lock().expect("lock");
    lines
        .iter()
        .filter(|line| line.contains("is an ordinary one"))
        .cloned()
        .collect()
}

/// The choice is made while a new terminal is on its way: its row is ended at once, so that a
/// bateri that is gone before the terminal comes leaves no row a pane would find again, and the
/// server's refusal of it that comes after the choice says nothing more — the wait ended with the
/// person's choice, once.
#[test]
fn an_ordinary_shell_chosen_for_a_new_terminal_ends_its_row_at_once_and_a_refusal_after_it_is_no_second_line()
 {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-chose-row", world.clone(), ledger.clone(), END_GRACE);
    world.bridge().hold_created();
    let stream = ask_local(&rig, &a_pane());
    until("its terminal asked for", || {
        ledger.terminals_of(local::ACCOUNT).len() == 1
    });
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert_eq!(
        ledger.local_terminal_of(&a_pane()),
        None,
        "the row stays until the terminal comes"
    );
    assert_eq!(ordinary_lines(&world).len(), 1);

    // The server says it could not start the terminal.
    world.bridge().inject(&kablo_proto::v1::Packet::about(
        id.clone(),
        kablo_proto::v1::Message::Error {
            code: kablo_proto::v1::ErrorCode::BAD_REQUEST,
            text: "no such shell".to_owned(),
        },
    ));
    thread::sleep(Duration::from_millis(400));
    let said = ordinary_lines(&world);
    assert_eq!(said.len(), 1, "{said:?}");
    // The holder the terminal was asked through is gone with the refusal, and the loop keeps no
    // pane for it.
    until("no pane kept for a holder that is gone", || {
        rig.service.kept_counts().panes == 0
    });
    let mut mac = Pane::of(stream);
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    mac.reads(b"shell_said_42");
    rig.service.stop();
}

/// The choice is made while the account of this Mac is still being made, for a pane that was to
/// find its terminal again: the terminal stays in the ledger for the next launch, and is neither
/// shown in a tab of its own when the account is there nor said to be the pane's.
#[test]
fn a_terminal_left_running_while_the_account_was_made_is_not_shown_in_a_tab_nor_named_for_the_pane()
{
    let back = Comeback::leaves("local-chose-found-early", b"x\r\n");
    back.world.install_millis.store(1500, Ordering::SeqCst);
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    thread::sleep(Duration::from_millis(100));
    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert!(stream.status.is_ordinary());
    // The account comes.
    let ready = Arc::new(AtomicBool::new(false));
    second.when_local({
        let ready = Arc::clone(&ready);
        move |made| ready.store(made, Ordering::SeqCst)
    });
    until("the account of this Mac", || ready.load(Ordering::SeqCst));
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone()),
        "kept for the next launch"
    );
    assert_eq!(
        second.unshown_local(&[]),
        Vec::<SessionId>::new(),
        "shown in a tab of its own beside the pane"
    );
    assert_eq!(
        second.local_terminal(&back.pane),
        None,
        "the pane is named by the terminal it does not show"
    );
    assert_eq!(back.world.bridge().terminated(&back.terminal), None);
    drop(stream);
    second.stop();
}

/// A terminal found again that the pane left running for an ordinary shell is not the pane's to
/// anything that asks the application about the pane: a program's `send` and `capture` do not
/// reach it through the pane, and the pane is not named by it.
#[test]
fn a_terminal_found_again_and_left_running_is_not_named_for_the_pane_that_has_a_shell() {
    let back = Comeback::leaves("local-chose-found-named", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    until("an attempt", || back.world.count("carry") > carries);
    assert_eq!(
        second.local_terminal(&back.pane),
        Some(back.terminal.clone()),
        "the pane's while it waits for it"
    );
    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    assert_eq!(second.local_terminal(&back.pane), None);
    assert_eq!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone())
    );
    drop(stream);
    second.stop();
}

/// The terminal found again is attached, and the server has not said what runs in it yet, when
/// the person's choice comes: it has come, and the choice is not taken — what was typed before it
/// went to the terminal, which is not hidden behind a shell; what is typed after goes there too.
/// The click ends the pane's wait all the same, at once: the line goes, and the pid comes when the
/// server says it.
#[test]
fn a_choice_that_comes_after_the_terminal_found_again_was_attached_is_not_taken() {
    let back = Comeback::leaves("local-chose-late", b"x\r\n");
    back.world.bridge().hold_lists();
    back.world.bridge().hold_statuses();
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    until("the terminal attached", || {
        back.world.bridge().is_attached(&back.terminal)
    });
    assert!(!stream.pid.is_settled(), "the server has not said it");
    let pid = stream.pid.clone();
    // What the pane does when its wait is over: the line goes.
    let wait_over = Arc::new(AtomicBool::new(false));
    pid.when_settled({
        let wait_over = Arc::clone(&wait_over);
        move || wait_over.store(true, Ordering::SeqCst)
    });
    let status = Arc::clone(&stream.status);
    let ops = Arc::clone(&stream.ops);
    let mut mac = Pane::of(stream);
    mac.master.write_all(b"before\r").expect("typed");
    until("typed into the terminal", || {
        back.world.bridge().typed(&back.terminal) == b"before\r"
    });

    ops.ordinary_instead();
    // The loop has heard the choice before the list comes, whatever the machine's load.
    until("the choice heard and not taken", || {
        back.world
            .lines
            .lock()
            .expect("lock")
            .iter()
            .any(|line| line.contains("chose an ordinary shell after its terminal had come"))
    });
    // The click did something the person sees: the pane's wait is over before the list comes,
    // and the pid is still the list's to say.
    until("the pane's wait over at the click", || {
        wait_over.load(Ordering::SeqCst)
    });
    assert!(!pid.is_settled(), "the server has not said it");
    assert_eq!(pid.get(), None);
    back.world.bridge().release_lists();
    back.world.bridge().release_statuses();
    until("the terminal's program", || pid.get().is_some());
    assert!(!status.is_ordinary(), "a shell took the pane");
    assert_eq!(pid.get(), Some(crate::kablo::fake::FAKE_PID));
    mac.master.write_all(b"after\r").expect("typed");
    until("typed into the terminal after the click", || {
        back.world.bridge().typed(&back.terminal) == b"before\rafter\r"
    });
    assert_eq!(
        second.local_terminal(&back.pane),
        Some(back.terminal.clone())
    );
    drop(mac);
    second.stop();
}

/// The person's choice came after the terminal found again was attached and was not taken, and
/// then the server says the terminal is gone: the pane is given a new one and waits for it again,
/// and says so — its wait begins again, as it began when the pane was born, link and all — and a
/// second choice is taken: the pane has an ordinary shell, and the new terminal is ended as it
/// comes.
#[test]
fn a_choice_not_taken_is_offered_again_when_the_terminal_found_again_is_gone_after_all() {
    let back = Comeback::leaves("local-chose-late-gone", b"x\r\n");
    back.world.bridge().hold_lists();
    back.world.bridge().hold_statuses();
    back.world.bridge().hold_created();
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    until("the terminal attached", || {
        back.world.bridge().is_attached(&back.terminal)
    });
    let pid = stream.pid.clone();
    let wait_over = Arc::new(AtomicUsize::new(0));
    let wait_again = Arc::new(AtomicUsize::new(0));
    pid.when_settled({
        let wait_over = Arc::clone(&wait_over);
        move || {
            wait_over.fetch_add(1, Ordering::SeqCst);
        }
    });
    pid.when_waiting_again({
        let wait_again = Arc::clone(&wait_again);
        move || {
            wait_again.fetch_add(1, Ordering::SeqCst);
        }
    });
    let status = Arc::clone(&stream.status);
    let ops = Arc::clone(&stream.ops);
    let mut mac = Pane::of(stream);
    // The terminal has come as far as the pane: what is typed reaches it.
    mac.master.write_all(b"before\r").expect("typed");
    until("typed into the terminal", || {
        back.world.bridge().typed(&back.terminal) == b"before\r"
    });

    ops.ordinary_instead();
    until("the choice heard and not taken", || {
        back.world
            .lines
            .lock()
            .expect("lock")
            .iter()
            .any(|line| line.contains("chose an ordinary shell after its terminal had come"))
    });
    until("the pane's wait over at the click", || {
        wait_over.load(Ordering::SeqCst) == 1
    });
    // The terminal is gone after all: its program ended before the server said what it was.
    back.world.bridge().exit(&back.terminal, Exit::Code(0));
    back.world.bridge().release_lists();
    back.world.bridge().release_statuses();
    until("a new terminal asked for the pane", || {
        back.ledger
            .local_terminal_of(&back.pane)
            .is_some_and(|made| made != back.terminal)
    });
    let made = back
        .ledger
        .local_terminal_of(&back.pane)
        .expect("a terminal");
    until("the pane's wait begins again", || {
        wait_again.load(Ordering::SeqCst) == 1
    });
    assert!(!pid.is_settled(), "waiting for the new terminal");
    let wait_over_again = Arc::new(AtomicBool::new(false));
    pid.when_settled({
        let wait_over_again = Arc::clone(&wait_over_again);
        move || wait_over_again.store(true, Ordering::SeqCst)
    });
    assert!(!wait_over_again.load(Ordering::SeqCst), "the wait is on");

    // The second choice is taken.
    ops.ordinary_instead();
    until("the shell", || pid.get().is_some());
    assert!(status.is_ordinary());
    assert!(wait_over_again.load(Ordering::SeqCst));
    mac.master
        .write_all(b"echo shell_said_$((6*7))\n")
        .expect("typed");
    let read = String::from_utf8_lossy(&mac.reads(b"shell_said_42")).into_owned();
    assert!(read.contains("shell_said_42"), "{read}");
    back.world.bridge().release_created();
    until("the new terminal ended as it came", || {
        back.world.bridge().terminated(&made) == Some(false)
    });
    drop(mac);
    second.stop();
}

/// A shell that takes over a stream a holder carries sets the pane's terminal back to a new
/// terminal's modes before anything else: whatever the pane was shown, it is not left on the
/// alternate screen, reporting the mouse or wrapping pastes.
#[test]
fn an_ordinary_shell_that_takes_over_a_carried_stream_sets_the_modes_back_first() {
    let back = Comeback::leaves("local-chose-modes", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    until("an attempt", || back.world.count("carry") > carries);
    // Typed while it waits: the shell has it.
    let ops = Arc::clone(&stream.ops);
    let mut mac = Pane::of(stream);
    mac.master
        .write_all(b"echo early_$((2*3))\n")
        .expect("typed");
    ops.ordinary_instead();
    let told = mac.reads(b"ordinary shell");
    let line = told
        .windows(b"ordinary shell".len())
        .position(|window| window == b"ordinary shell")
        .expect("the line");
    let before = &told[..line];
    for mode in [
        &b"\x1b[?1049l"[..],
        b"\x1b[?1000l",
        b"\x1b[?1006l",
        b"\x1b[?2004l",
    ] {
        assert!(
            before.windows(mode.len()).any(|window| window == mode),
            "{} is not set back before the line: {:?}",
            String::from_utf8_lossy(mode),
            String::from_utf8_lossy(before)
        );
    }
    mac.reads(b"early_6");
    assert!(back.world.bridge().typed(&back.terminal).is_empty());
    second.stop();
}

/// The shell carried over a holder's stream writes no faster than its pane reads: what it has
/// written and the pane has not taken is bounded, and the shell waits for the pane, as a program
/// waits for a pane that reads slowly anywhere. Then every byte comes, in order.
#[test]
#[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
fn an_ordinary_shell_over_a_carried_stream_waits_for_a_pane_that_reads_nothing() {
    let back = Comeback::leaves("local-chose-flood", b"x\r\n");
    back.world
        .carry_fails_with(Some(io::ErrorKind::ConnectionRefused));
    let second = back.arrives();
    let (stream, ask) = LocalAsk::new(
        &back.pane,
        a_shell(),
        MAC,
        a_launch(),
        second.found_again(&back.pane),
    )
    .expect("a request");
    second.submit_local(ask);
    let carries = back.world.count("carry");
    until("an attempt", || back.world.count("carry") > carries);
    stream.ops.ordinary_instead();
    until("the shell", || stream.pid.get().is_some());
    let mut mac = Pane::of(stream);
    mac.reads(b"ordinary shell");
    let dir = scratch("local-chose-flood-marks");
    let done = dir.join("done");
    // Far more than a pane is let fall behind by, and then a mark that it was all written.
    let total: usize = 48 << 20;
    mac.master
        .write_all(
            format!(
                "head -c {total} /dev/zero | tr '\\0' x; echo; echo wrote > {}; echo ALL_$((1+1))\n",
                done.display()
            )
            .as_bytes(),
        )
        .expect("typed");
    // The pane reads nothing for a while: the shell cannot have written it all.
    thread::sleep(Duration::from_secs(3));
    assert!(
        !done.exists(),
        "the shell wrote {total} bytes into a pane that read none of them"
    );
    // It reads: everything comes, and the shell is done.
    let mut xs = 0usize;
    let mut tail: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    while !tail.windows(5).any(|window| window == b"ALL_2") {
        let n = mac.master.read(&mut chunk).expect("the shell's bytes");
        assert_ne!(n, 0, "the stream ended");
        xs += chunk[..n].iter().filter(|byte| **byte == b'x').count();
        tail.extend_from_slice(&chunk[..n]);
        let keep = tail.len().saturating_sub(16);
        tail.drain(..keep);
    }
    assert!(xs >= total, "{xs} of {total} came");
    until("the mark", || done.exists());
    drop(mac);
    second.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_local_terminal_marked_to_end_is_not_shown_again() {
    let back = Comeback::leaves("local-back-ending", b"x\r\n");
    back.ledger.end(local::ACCOUNT, &back.terminal);
    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    assert!(stream.silence.is_none());
    assert_ne!(
        back.ledger.local_terminal_of(&back.pane),
        Some(back.terminal.clone())
    );
    second.stop();
}

/// Every terminal marked to end ([`Ledger::end_all`], Quit and End Programs with a server out of
/// reach): the first connection to this Mac's account ends them before anything else, and the pane
/// that would have been shown one is given a new terminal. A launch an update brought marks
/// nothing ([`Ledger::arrived_by_update`]) and shows them.
#[test]
fn what_a_crash_left_of_this_macs_is_ended_by_the_first_connection_and_not_shown_again() {
    let back = Comeback::leaves("local-crash", b"x\r\n");
    assert_eq!(back.ledger.end_all(), 1, "the launch's mark");
    let second = back.arrives();
    let stream = second
        .open_local_wait(&back.pane, a_shell(), MAC, Duration::from_secs(15))
        .expect("a terminal");
    assert!(stream.silence.is_none(), "a new terminal, not the old one");
    until("the old one ended", || {
        back.world.bridge().terminated(&back.terminal) == Some(false)
    });
    second.stop();
}

/// The launch after a quit that kept the programs: nothing it does ends a terminal the bateri
/// before left, whether or not a pane of it showed the terminal again. It is told when this Mac's
/// account is there — and only then, since before it no pane can be given one — and the terminals
/// no pane shows are still in the ledger, to be shown in panes of their own.
#[test]
fn a_launch_is_told_when_this_macs_account_is_there_and_ends_none_of_what_was_left() {
    let back = Comeback::leaves("local-unshown", b"x\r\n");
    let abandoned = SessionId::new("b-00000000000000000000000000000002").expect("a name");
    back.world
        .bridge()
        .add("b-00000000000000000000000000000002", MAC);
    back.ledger.shown(
        local::ACCOUNT,
        &abandoned,
        Some(&PaneUuid::parse("7c3a4b5d-6e7f-4809-91a2-b3c4d5e6f708").expect("a pane")),
    );
    back.world.install_millis.store(400, Ordering::SeqCst);
    let installs = back.world.count("install");
    let second = back.arrives();
    let (told, heard) = mpsc::channel();
    second.when_local(move |ready| {
        let _ = told.send(ready);
    });
    assert!(
        heard.recv_timeout(Duration::from_millis(150)).is_err(),
        "not told while the account is being made"
    );
    assert_eq!(heard.recv_timeout(Duration::from_secs(15)), Ok(true));
    assert_eq!(
        back.world.count("install"),
        installs + 1,
        "the account was made for the asker"
    );
    // Asked again, it is told at once.
    let (told, heard) = mpsc::channel();
    second.when_local(move |ready| {
        let _ = told.send(ready);
    });
    assert_eq!(heard.recv_timeout(Duration::from_millis(500)), Ok(true));
    // Nothing was ended: both terminals are the ledger's, and neither pane shows them now.
    thread::sleep(Duration::from_millis(200));
    assert_eq!(back.world.bridge().terminated(&abandoned), None);
    assert_eq!(back.world.bridge().terminated(&back.terminal), None);
    assert_eq!(
        back.ledger.unshown_local(&[]),
        vec![back.terminal.clone(), abandoned]
    );
    second.stop();
}

/// Where this Mac's account cannot be made, the asker is told so, at once the next time.
#[test]
fn a_launch_is_told_when_this_macs_account_cannot_be_made() {
    let world = Fake::new(Bridge::new(Age::Current));
    world.install_refuses.store(true, Ordering::SeqCst);
    let rig = Rig::over("local-when-refused", world.clone());
    let (told, heard) = mpsc::channel();
    rig.service.when_local(move |ready| {
        let _ = told.send(ready);
    });
    assert_eq!(heard.recv_timeout(Duration::from_secs(15)), Ok(false));
    let (told, heard) = mpsc::channel();
    rig.service.when_local(move |ready| {
        let _ = told.send(ready);
    });
    assert_eq!(heard.recv_timeout(Duration::from_millis(500)), Ok(false));
    assert_eq!(
        world.count("install"),
        1,
        "a refusal is not asked again at once"
    );
}

#[test]
fn clearing_the_scrollback_of_a_pane_is_asked_of_its_terminals_too() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-forget", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let mut mac = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    world.bridge().write(&id, b"old\r\n");
    mac.reads(b"old");
    rig.service.forget_past(&pane);
    until("the terminal told", || world.bridge().forgotten(&id) == 1);
}

/// The program of a pane of this Mac ended with what the pane sent it unread: the terminal
/// that carries the pane's bytes is asked to drop it, after what was typed to it, once for each
/// time the pane asks. What is typed after is not touched, and a pane that is in a remote
/// session and shows no server's terminal (a plain `ssh`) asks nothing of any terminal.
#[test]
fn the_input_a_program_of_a_pane_of_this_mac_left_unread_is_dropped_from_its_terminal() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("local-drop-input", world.clone(), ledger.clone(), END_GRACE);
    let pane = a_pane();
    let mut mac = Pane::of(open_local(&rig, &pane).expect("a terminal"));
    let id = ledger.terminals_of(local::ACCOUNT).remove(0);
    // The words of a view, typed to the program: the request comes after them.
    mac.master.write_all(b"the page said").expect("typed");
    until("the words typed", || {
        world.bridge().typed(&id) == b"the page said"
    });
    mac.ops.drop_input(false);
    until("the terminal told", || {
        world.bridge().input_dropped(&id) == [13]
    });
    // The keys typed after are the shell's.
    mac.master.write_all(b"ls\r").expect("typed");
    until("the keys typed", || {
        world.bridge().typed(&id) == b"the page saidls\r"
    });
    mac.ops.drop_input(false);
    until("asked again", || {
        world.bridge().input_dropped(&id) == [13, 16]
    });
    // The program ran on a server this pane does not show: nobody has anything to drop.
    mac.ops.drop_input(true);
    rig.service.refresh_background();
    assert_eq!(world.bridge().input_dropped(&id), [13, 16]);
}

// ─── a pane with two terminals: the one of this Mac and a server's ──────

/// A pane whose program is the pipe to a terminal a server keeps, running in a terminal of this
/// Mac: the pane's two terminals. Returns the rig, the pane, the pane's stream, the holder (the
/// pipe), the carrier's name and the server terminal's.
fn a_pane_with_two_terminals(
    name: &str,
    grace: Duration,
) -> (
    Rig,
    PaneUuid,
    Pane,
    Holder,
    SessionId,
    SessionId,
    Arc<Ledger>,
) {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    world.apart_mac();
    let rig = Rig::kept(name, world, ledger.clone(), grace);
    let pane = pane_named(&rig.world);
    let mac = Pane::of(open_local(&rig, &pane).expect("a terminal of this Mac"));
    let carrier = ledger.terminals_of(local::ACCOUNT).remove(0);
    // The pipe runs inside that terminal and is admitted to the pane that terminal is in.
    let holder = Holder::new(&rig.socket(), "b-1");
    until("the server's terminal", || {
        rig.service.shown(&pane).is_some()
    });
    let server = rig
        .service
        .shown(&pane)
        .map(|shown| shown.terminal)
        .expect("shown");
    // The pane shows the terminal as soon as it is asked for; what a test does to it (a word
    // written, an end asked for) is for a terminal the server has made.
    until("the server's terminal exists", || {
        rig.world.bridge().has(&server)
    });
    (rig, pane, mac, holder, carrier, server, ledger)
}

/// The pane's two handles are apart: what asks for the terminal the pane **shows** finds the
/// server's, whichever of the two holds was admitted last, and nothing that is for servers
/// (the background list, the account's lists) finds the terminal of this Mac.
#[test]
fn a_pane_that_runs_in_a_terminal_of_this_mac_and_shows_a_servers_is_a_server_pane_alone() {
    let (rig, pane, _mac, _holder, carrier, server, ledger) =
        a_pane_with_two_terminals("two-handles", END_GRACE);
    assert_ne!(carrier, server);
    for _ in 0..5 {
        let shown = rig.service.shown(&pane).expect("shown");
        assert_eq!(
            (shown.account.as_str(), &shown.terminal),
            ("u@rasp:22", &server)
        );
        assert!(!shown.is_local());
        thread::sleep(Duration::from_millis(20));
    }
    // Both are the pane's in the ledger, each under its own account.
    assert_eq!(ledger.pane_of(local::ACCOUNT, &carrier), Some(pane.clone()));
    assert_eq!(ledger.pane_of("u@rasp:22", &server), Some(pane.clone()));
    // Neither list of a server's terminals has a terminal of this Mac's.
    rig.service.refresh_background();
    assert!(rig.service.background(local::ACCOUNT).is_empty());
    assert!(
        rig.service
            .background_all()
            .iter()
            .all(|found| !local::is_account(&found.account))
    );
    assert!(rig.service.elsewhere_all().is_empty());
    // A pane that only runs in a terminal of this Mac shows none: it is not a server pane.
    let plain = PaneUuid::parse("5a7e9c40-1b2d-4e3f-8a6b-0c9d1e2f3a4b").expect("a uuid");
    let _plain = Pane::of(open_local(&rig, &plain).expect("a terminal"));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.service.shown(&plain), None);
}

/// The program of a pane that shows a server's terminal ended with what was sent it unread:
/// if it ran on the server, the server's terminal is asked to drop it and the terminal of this
/// Mac is not — the pipe in it passes on what is typed as it comes, so nothing waits there for
/// the program, and a drop there could only take keys the person is typing for the shell on
/// the server. If the program ran in the terminal of this Mac (the session is not a remote one
/// now), that one is asked and the server's is not.
#[test]
fn the_input_a_program_on_a_server_left_unread_is_dropped_from_the_terminal_the_pane_shows() {
    let (rig, _pane, mac, mut holder, carrier, server, _ledger) =
        a_pane_with_two_terminals("two-handles-drop-input", END_GRACE);
    // The program is on the pane's screen: the terminal is up. The request is made as soon as
    // the words are typed: it is not waited for them, and it must still come after them.
    rig.world.bridge().write(&server, b"ready");
    until("the screen", || !holder.shown.bytes().is_empty());
    holder.typed.write_all(b"the page said").expect("typed");

    mac.ops.drop_input(true);
    until("the server's terminal told", || {
        rig.world.bridge().input_dropped(&server) == [13]
    });
    rig.service.refresh_background();
    assert!(
        rig.world.mac().input_dropped(&carrier).is_empty(),
        "the pipe in the terminal of this Mac holds nothing for the program"
    );

    mac.ops.drop_input(false);
    until("the terminal of this Mac told", || {
        rig.world.mac().input_dropped(&carrier) == [0]
    });
    rig.service.refresh_background();
    assert_eq!(rig.world.bridge().input_dropped(&server), [13]);
}

/// A pane that holds a terminal of its own and runs the pipe in it (no stream) asks the service
/// by the pane it is: the server's terminal it shows is asked to drop what its program has not
/// read, behind what the pipe had passed on; a pane that shows none, or that nobody knows, is
/// nobody's to ask about.
#[test]
fn a_pane_that_shows_a_servers_terminal_asks_the_service_to_drop_what_the_program_has_not_read() {
    let (rig, pane, _mac, mut holder, carrier, server, _ledger) =
        a_pane_with_two_terminals("two-handles-drop-shown", END_GRACE);
    rig.world.bridge().write(&server, b"ready");
    until("the screen", || !holder.shown.bytes().is_empty());
    holder.typed.write_all(b"the page said").expect("typed");
    rig.service.drop_shown(&pane);
    until("the server's terminal told", || {
        rig.world.bridge().input_dropped(&server) == [13]
    });
    assert_eq!(rig.world.bridge().typed(&server), b"the page said");
    rig.service.refresh_background();
    assert!(
        rig.world.mac().input_dropped(&carrier).is_empty(),
        "the terminal of this Mac holds nothing for the program"
    );
    // A pane the service does not know shows nothing to ask about.
    let stranger = PaneUuid::parse("7b8c9d0e-1f2a-4b3c-8d4e-5f6a7b8c9d0e").expect("a uuid");
    rig.service.drop_shown(&stranger);
    rig.service.refresh_background();
    assert_eq!(rig.world.bridge().input_dropped(&server), [13]);
}

/// The session's stream being let go of ends neither of the pane's terminals: what becomes of
/// them is the quit's or the user's close, said before.
#[test]
fn letting_go_of_the_stream_of_a_pane_that_shows_a_server_ends_neither_terminal() {
    let (rig, pane, mac, _holder, carrier, server, ledger) =
        a_pane_with_two_terminals("two-handles-hangup", END_GRACE);
    let Pane { ops, master, .. } = mac;
    ops.hangup(Some(0), master.as_fd());
    drop(master);
    // Waited for the answer of the loop, so a request that was going to reach a terminal has
    // done so.
    rig.service.refresh_background();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.world.mac().terminated(&carrier), None);
    assert_eq!(rig.world.bridge().terminated(&server), None);
    assert!(ledger.keeps("u@rasp:22", &server), "the server's row stays");
    assert!(
        ledger.keeps(local::ACCOUNT, &carrier),
        "and so does the carrier's, for the pane that comes back"
    );
    assert_eq!(
        rig.service.shown(&pane).map(|shown| shown.terminal),
        Some(server)
    );
}

/// Leaving the server's terminal running (the close question's answer) lets go of it and ends the
/// carrier: the pipe to the terminal ran in it, and the pane that would show it is gone.
#[test]
fn leaving_a_pane_running_lets_go_of_the_servers_terminal_and_ends_the_carrier() {
    let (rig, pane, mac, holder, carrier, server, ledger) =
        a_pane_with_two_terminals("two-handles-leave", END_GRACE);
    rig.service.leave(&pane);
    until("the server's row goes", || {
        !ledger.keeps("u@rasp:22", &server)
    });
    until("the carrier hung up", || {
        rig.world.mac().terminated(&carrier) == Some(false)
    });
    assert_eq!(
        rig.world.bridge().terminated(&server),
        None,
        "what was left running is still running"
    );
    assert!(rig.world.bridge().has(&server));
    // The holder goes with the pane, and the session lets go of its stream after.
    let Holder { handle, typed, .. } = holder;
    drop(typed);
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    let Pane { ops, master, .. } = mac;
    ops.hangup(Some(0), master.as_fd());
}

/// A quit that ends the terminals ends both of the pane's; one that keeps them says nothing to
/// either.
#[test]
fn a_quit_that_ends_the_terminals_ends_both_of_a_panes() {
    let (rig, pane, _mac, _holder, carrier, server, _ledger) =
        a_pane_with_two_terminals("two-handles-quit-ends", END_GRACE);
    rig.service
        .end_all(std::slice::from_ref(&pane), Duration::from_secs(10));
    assert_eq!(rig.world.mac().terminated(&carrier), Some(false));
    assert_eq!(rig.world.bridge().terminated(&server), Some(false));
}

#[test]
fn a_reader_waits_at_a_shut_gate_until_it_is_opened_or_its_throttle_is_dropped() {
    let gate = Arc::new(Gate::default());
    let throttle = Throttle(Arc::clone(&gate));
    let passed = |gate: &Arc<Gate>| {
        let (tx, rx) = mpsc::channel();
        let gate = Arc::clone(gate);
        let _ = thread::spawn(move || {
            gate.pass();
            let _ = tx.send(());
        });
        rx
    };

    // Open: it goes through.
    assert!(passed(&gate).recv_timeout(Duration::from_secs(5)).is_ok());
    // Shut: it waits, and goes when the loop opens the gate.
    gate.shut();
    let waiting = passed(&gate);
    assert!(waiting.recv_timeout(Duration::from_millis(150)).is_err());
    gate.open();
    assert!(waiting.recv_timeout(Duration::from_secs(5)).is_ok());
    // Shut, and the connection let go of: the reader is not left waiting for a loop that no
    // longer looks at it.
    gate.shut();
    let waiting = passed(&gate);
    assert!(waiting.recv_timeout(Duration::from_millis(150)).is_err());
    drop(throttle);
    assert!(waiting.recv_timeout(Duration::from_secs(5)).is_ok());
}

// Streams: programs and connections the service runs for callers

/// A rig with one terminal on the server, so that the account's connection is up.
fn streams_rig(name: &str) -> (Rig, Holder) {
    let rig = Rig::new(name);
    let holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    (rig, holder)
}

/// The words of a program to run.
fn running(words: &[&str]) -> kablo_proto::v1::stream::Command {
    kablo_proto::v1::stream::Command::new(words.iter().map(|w| w.as_bytes().to_vec()).collect())
}

/// The number of the stream the bridge was last asked to open.
fn last_stream(rig: &Rig) -> u32 {
    rig.world
        .bridge()
        .opened_streams()
        .last()
        .map(|(stream, _)| *stream)
        .expect("an open")
}

#[test]
fn a_caller_runs_a_program_reads_its_output_and_errors_apart_and_waits_for_how_it_ended() {
    let (rig, _holder) = streams_rig("stream-run");
    let mut command = rig
        .service
        .streams()
        .command(
            ACCOUNT,
            running(&["sh", "-c", "cat"]),
            Duration::from_secs(20),
        )
        .expect("a program");
    let stream = last_stream(&rig);
    // What the caller writes arrives as the program's input, and ends with the input.
    let mut stdin = command.stdin.take().expect("an input");
    stdin.write_all(b"ping").expect("written");
    until("the program's input", || {
        rig.world.bridge().said_to_sender(stream) == b"ping"
    });
    drop(stdin);
    until("the end of the input", || {
        rig.world.bridge().app_finished(stream)
    });
    // What the program wrote comes apart, and its end after.
    rig.world.bridge().sender_data(stream, b"out ");
    rig.world.bridge().sender_stderr(stream, b"err");
    rig.world.bridge().sender_data(stream, b"put");
    rig.world.bridge().sender_eof(stream);
    rig.world.bridge().sender_exited(stream, Exit::Code(7));
    rig.world.bridge().sender_close(stream);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    command.stdout.read_to_end(&mut out).expect("output");
    command.stderr.read_to_end(&mut err).expect("errors");
    assert_eq!(out, b"out put");
    assert_eq!(err, b"err");
    assert_eq!(command.wait(), Ok(Exit::Code(7)));
    assert_eq!(command.try_wait(), Some(Ok(Exit::Code(7))));
    assert_eq!(rig.world.bridge().breaches(), 0);
}

#[test]
fn a_stream_the_server_closes_before_it_said_all_it_had_is_an_error_to_the_reader() {
    let (rig, _holder) = streams_rig("stream-cut");
    let mut command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["sleep", "100"]), Duration::from_secs(20))
        .expect("a program");
    let stream = last_stream(&rig);
    rig.world.bridge().sender_data(stream, b"half");
    rig.world.bridge().sender_close(stream);
    let mut out = Vec::new();
    let error = command
        .stdout
        .read_to_end(&mut out)
        .expect_err("not the whole of it");
    assert!(error.to_string().contains("closed the stream"), "{error}");
    assert_eq!(out, b"half");
}

#[test]
fn what_the_server_sent_is_credited_as_the_caller_reads_it() {
    let (rig, _holder) = streams_rig("stream-credit");
    let mut command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["yes"]), Duration::from_secs(20))
        .expect("a program");
    let stream = last_stream(&rig);
    let window = kablo_proto::tune::START as usize;
    let chunk = vec![9u8; kablo_proto::v1::stream::MAX_DATA];
    let mut sent = 0;
    while sent + chunk.len() <= window {
        rig.world.bridge().sender_data(stream, &chunk);
        sent += chunk.len();
    }
    // A caller that has read nothing has taken nothing: the server waits.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.world.bridge().credited_by_app(stream), 0);
    assert_eq!(rig.world.bridge().breaches(), 0);
    let mut buf = vec![0u8; sent];
    command
        .stdout
        .read_exact(&mut buf)
        .expect("everything sent");
    until("credit for what was read", || {
        rig.world.bridge().credited_by_app(stream) as usize >= sent / 2
    });
}

#[test]
fn dropping_what_a_caller_holds_ends_the_program_and_a_kill_does_at_once() {
    let (rig, _holder) = streams_rig("stream-drop");
    let command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["sleep", "100"]), Duration::from_secs(20))
        .expect("a program");
    let first = last_stream(&rig);
    drop(command);
    until("the stream is closed", || {
        rig.world.bridge().app_closed(first)
    });

    let command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["sleep", "100"]), Duration::from_secs(20))
        .expect("a program");
    let second = last_stream(&rig);
    command.kill();
    until("the stream is closed", || {
        rig.world.bridge().app_closed(second)
    });
    // The caller who waited is told, and not left waiting.
    assert!(command.wait().is_err());
}

#[test]
fn a_connection_that_goes_ends_the_streams_with_an_error_the_caller_reads() {
    let (rig, _holder) = streams_rig("stream-lost");
    let mut command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["sleep", "100"]), Duration::from_secs(20))
        .expect("a program");
    let stream = last_stream(&rig);
    rig.world.bridge().sender_data(stream, b"some");
    let mut first = [0u8; 4];
    command.stdout.read_exact(&mut first).expect("what came");
    assert_eq!(&first, b"some");
    rig.world.break_connection();
    let error = command.stdout.read_to_end(&mut Vec::new()).unwrap_err();
    assert!(error.to_string().contains("lost"), "{error}");
    let ended = command.wait().unwrap_err();
    assert!(ended.contains("lost"), "{ended}");
}

#[test]
fn an_open_the_server_refuses_is_the_servers_words_and_a_server_nobody_keeps_is_said() {
    let (rig, _holder) = streams_rig("stream-refused");
    rig.world.bridge().refuse_opens(
        kablo_proto::v1::stream::FailCode::START_FAILED,
        "No such file or directory",
    );
    let error = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["nope"]), Duration::from_secs(20))
        .err()
        .expect("refused");
    assert_eq!(error, "No such file or directory");
    let error = rig
        .service
        .streams()
        .connection(ACCOUNT, "db", 5432, Duration::from_secs(20))
        .err()
        .expect("refused");
    assert_eq!(error, "No such file or directory");
    let error = rig
        .service
        .streams()
        .command(
            "nobody@nowhere:22",
            running(&["ls"]),
            Duration::from_secs(20),
        )
        .err()
        .expect("no such account");
    assert!(error.contains("keeps no connection"), "{error}");
}

#[test]
fn a_job_nobody_asked_for_does_not_dial_a_connection_that_wants_a_login_and_a_persons_does_once() {
    let rig = Rig::new("stream-login");
    let pane = pane_named(&rig.world);
    let holder = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world.bridge().write(&terminal, b"one");
    until("one shown", || holder.shown.bytes() == b"one");
    rig.world
        .carry_fails_with(Some(io::ErrorKind::PermissionDenied));
    rig.world.break_connection();
    until("it needs a login", || {
        rig.service.shown(&pane).map(|shown| shown.link) == Some(PaneLink::NeedsLogin)
    });
    let attempts = rig.world.count("carry");

    let error = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["ls"]), Duration::from_secs(20))
        .err()
        .expect("refused");
    assert!(error.contains("wants a login"), "{error}");
    assert_eq!(
        rig.world.count("carry"),
        attempts,
        "nothing was dialed for it"
    );

    let error = rig
        .service
        .streams()
        .of_a_person()
        .command(ACCOUNT, running(&["ls"]), Duration::from_secs(20))
        .err()
        .expect("refused");
    assert!(error.contains("wants a login"), "{error}");
    assert_eq!(
        rig.world.count("carry"),
        attempts + 1,
        "one try for a person"
    );

    // A person signed in: the connection that waited for it dials, and a job nobody asked for
    // rides it.
    rig.world.carry_fails_with(None);
    rig.service.streams().dial(ACCOUNT);
    rig.service
        .streams()
        .command(ACCOUNT, running(&["ls"]), Duration::from_secs(20))
        .expect("the connection is back");
}

#[test]
fn a_connection_that_is_up_is_said_to_be_and_a_server_nobody_keeps_is_not() {
    let (rig, _holder) = streams_rig("stream-live");
    until("the connection", || rig.service.streams().live(ACCOUNT));
    assert!(!rig.service.streams().live("nobody@nowhere:22"));
}

#[test]
fn a_server_the_ledger_knows_and_no_pane_of_this_run_uses_is_connected_for_a_program_that_asks() {
    let ledger = Arc::new(Ledger::memory());
    let world = Fake::new(Bridge::new(Age::Current));
    let rig = Rig::kept("stream-recalled", world, ledger.clone(), END_GRACE);
    ledger.remember(
        &local::host(),
        &Installed {
            target: kablo_proto::install::Target::MacosAarch64,
            version: "0.2.0".to_owned(),
            path: String::new(),
            fresh: false,
            census: None,
        },
    );
    let command = rig
        .service
        .streams()
        .command(
            local::ACCOUNT,
            running(&["sh", "-c", "true"]),
            Duration::from_secs(20),
        )
        .expect("a program on a server the ledger knows");
    drop(command);
}

#[test]
fn a_connection_is_read_and_written_and_its_two_ends_end_apart() {
    let (rig, _holder) = streams_rig("stream-tcp");
    let mut remote = rig
        .service
        .streams()
        .connection(ACCOUNT, "db.internal", 5432, Duration::from_secs(20))
        .expect("a connection");
    let stream = last_stream(&rig);
    assert_eq!(
        rig.world
            .bridge()
            .opened_streams()
            .last()
            .map(|(_, o)| o.clone()),
        Some(crate::kablo::fake::Opening::Connection {
            host: "db.internal".to_owned(),
            port: 5432
        })
    );
    let mut writer = remote.writer.take().expect("a writer");
    writer.write_all(b"query").expect("written");
    drop(writer);
    until("the server's end has it all", || {
        rig.world.bridge().said_to_sender(stream) == b"query"
            && rig.world.bridge().app_finished(stream)
    });
    rig.world.bridge().sender_data(stream, b"rows");
    rig.world.bridge().sender_eof(stream);
    let mut rows = Vec::new();
    remote.reader.read_to_end(&mut rows).expect("rows");
    assert_eq!(rows, b"rows");
}

#[test]
fn what_a_caller_writes_waits_for_the_servers_window_and_does_not_pile_up_here() {
    let (rig, _holder) = streams_rig("stream-window");
    rig.world.bridge().far_window(1000);
    rig.world.bridge().sender_reads(false);
    let mut command = rig
        .service
        .streams()
        .command(ACCOUNT, running(&["cat"]), Duration::from_secs(20))
        .expect("a program");
    let stream = last_stream(&rig);
    let mut stdin = command.stdin.take().expect("an input");
    let accepted = Arc::new(AtomicUsize::new(0));
    let writer = {
        let accepted = Arc::clone(&accepted);
        thread::spawn(move || {
            let chunk = vec![1u8; 4096];
            for _ in 0..256 {
                if stdin.write_all(&chunk).is_err() {
                    break;
                }
                accepted.fetch_add(chunk.len(), Ordering::SeqCst);
            }
        })
    };
    until("the first window is sent", || {
        rig.world.bridge().said_to_sender(stream).len() == 1000
    });
    thread::sleep(Duration::from_millis(200));
    // The caller was stopped, with no more than a few chunks held on its way.
    let held = accepted.load(Ordering::SeqCst);
    assert!(
        held < 1000 + 16 * kablo_proto::v1::stream::MAX_DATA,
        "{held}"
    );
    assert_eq!(rig.world.bridge().said_to_sender(stream).len(), 1000);
    // Credit lets it go on, to the end of what it wrote.
    let total = 256 * 4096;
    rig.world
        .bridge()
        .sender_credit(stream, u32::try_from(total).unwrap_or(u32::MAX));
    writer.join().expect("the writer ended");
    until("everything arrived", || {
        rig.world.bridge().said_to_sender(stream).len() == total
    });
    assert_eq!(rig.world.bridge().breaches(), 0);
}

// ─── what a terminal says of the program that runs in it ─────────────────

fn reporting(
    program: &str,
    records: Option<Vec<kablo_proto::v1::StatusRecord>>,
) -> kablo_proto::v1::TerminalState {
    let mut state = saying(program);
    let mut activity = kablo_proto::v1::Activity::default();
    activity.records = records;
    state.activity = Some(activity);
    state
}

fn working_record() -> kablo_proto::v1::StatusRecord {
    let mut record = kablo_proto::v1::StatusRecord::new("", "working");
    record.app = Some("claude-code".to_owned());
    record
}

fn records_of(rig: &Rig, name: &str) -> Option<Vec<kablo_proto::v1::StatusRecord>> {
    rig.service
        .known(ACCOUNT)
        .into_iter()
        .find(|known| known.terminal.as_str() == name)
        .and_then(|known| known.records().map(<[_]>::to_vec))
}

/// A terminal no pane shows is asked to be watched when the server's list says it is there, and
/// what its program's records say reaches the cache with nobody attached: a change of a record
/// is a state the relay tells the one that watches, and plain output is not.
#[test]
fn the_records_of_a_terminal_nobody_shows_reach_the_cache_when_they_change() {
    let rig = Rig::new("watch-records");
    let _holder = Holder::new(&rig.socket(), "b-1");
    let shown = rig.terminals(1).remove(0);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![working_record()])));
    rig.service.refresh_background();
    until("its records are known", || {
        records_of(&rig, "agent-1") == Some(vec![working_record()])
    });

    // The next record the program reports is a change of its state, told without a look.
    let mut done = kablo_proto::v1::StatusRecord::new("", "done");
    done.app = Some("claude-code".to_owned());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![done.clone()])));
    until("the change is known", || {
        records_of(&rig, "agent-1") == Some(vec![done.clone()])
    });

    // What the pane shows is told by its attach, and nothing was asked for it.
    let watched: Vec<Option<SessionId>> = rig
        .world
        .bridge()
        .received
        .iter()
        .filter(|packet| matches!(packet.message, kablo_proto::v1::Message::Watch))
        .map(|packet| packet.session.clone())
        .collect();
    assert!(
        watched.contains(&Some(agent.clone())),
        "the one nobody shows is watched"
    );
    assert!(
        !watched.contains(&Some(shown.clone())),
        "a terminal a pane shows is not watched"
    );
    // The program ending is told to the watcher, and the terminal is listed as one that is not
    // running: the server keeps it.
    rig.world.bridge().exit(&agent, Exit::Code(4));
    until("it is not running", || {
        rig.service
            .known(ACCOUNT)
            .iter()
            .any(|known| known.terminal == agent && !known.running)
    });
    let known = rig
        .service
        .known(ACCOUNT)
        .into_iter()
        .find(|known| known.terminal == agent)
        .expect("listed");
    assert_eq!(known.exit, Some(Exit::Code(4)));
}

/// What a terminal nobody shows says of its program is told to the application as it changes, and
/// what stays the same is not told again.
#[test]
fn the_application_is_told_when_what_is_known_of_the_terminals_changes() {
    let rig = Rig::new("known-told");
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    rig.service.refresh_background();
    until("the agent is known", || {
        rig.service
            .known(ACCOUNT)
            .iter()
            .any(|known| known.terminal == agent)
    });
    let told = || rig.world.known_told.lock().expect("lock").len();
    until("told of it", || told() > 0);
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![working_record()])));
    until("the records are known", || {
        records_of(&rig, "agent-1") == Some(vec![working_record()])
    });
    let after = told();
    assert!(after >= 2, "told of the change too: {after}");
    assert!(
        rig.world
            .known_told
            .lock()
            .expect("lock")
            .iter()
            .all(|account| account == ACCOUNT)
    );
}

/// A relay that does not keep the records says nothing of them, and the cache does not make them
/// up: not known is not "there are none".
#[test]
fn the_records_of_an_old_relays_terminal_stay_not_known() {
    let rig = Rig::over("old-relay-records", Fake::new(Bridge::new(Age::Old)));
    let _holder = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![working_record()])));
    rig.service.refresh_background();
    until("listed", || {
        rig.service
            .known(ACCOUNT)
            .iter()
            .any(|known| known.terminal == agent)
    });
    let known = rig
        .service
        .known(ACCOUNT)
        .into_iter()
        .find(|known| known.terminal == agent)
        .expect("listed");
    assert!(known.running);
    assert_eq!(known.activity, None);
    assert_eq!(known.records(), None);
}

/// An application that was started again finds the terminal its pane showed with a program that
/// reported: the pane is told what the relay kept, once, with the first word the server says of
/// the terminal after the attach, and not again with the words after it (the stream says those).
#[test]
fn a_pane_that_comes_to_a_terminal_whose_program_reported_is_told_the_records_once() {
    let rig = Rig::new("seed-records");
    let _first = Holder::new(&rig.socket(), "b-1");
    rig.terminals(1);
    let agent = rig.world.bridge().add("agent-1", Size::default());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![working_record()])));
    let pane = pane_named(&rig.world);
    rig.service.refresh_background();
    until("the server's list is read", || {
        rig.service
            .known(ACCOUNT)
            .iter()
            .any(|known| known.terminal == agent)
    });
    let _taker = Holder::start(
        &rig.socket(),
        "agent-1",
        Target::Resume {
            account: ACCOUNT.into(),
            offset: Some(0),
        },
    );
    until("the pane is told what the relay kept", || {
        !rig.world.kept().is_empty()
    });
    assert_eq!(rig.world.kept(), [(pane.clone(), vec![working_record()])]);

    // A later word is the stream's to say: the cache has it, and the pane is not told again.
    let mut done = kablo_proto::v1::StatusRecord::new("", "done");
    done.app = Some("claude-code".to_owned());
    rig.world
        .bridge()
        .set_state(&agent, reporting("claude", Some(vec![done.clone()])));
    until("the cache has the later word", || {
        records_of(&rig, "agent-1") == Some(vec![done.clone()])
    });
    assert_eq!(rig.world.kept().len(), 1);
}

/// A terminal whose relay keeps no records, or has none now, gives the pane nothing to be told.
#[test]
fn a_pane_is_told_nothing_when_the_relay_has_no_record_to_keep() {
    let rig = Rig::new("seed-none");
    let pane = pane_named(&rig.world);
    let _first = Holder::new(&rig.socket(), "b-1");
    let terminal = rig.terminals(1).remove(0);
    rig.world
        .bridge()
        .set_state(&terminal, reporting("zsh", Some(Vec::new())));
    until("the pane found", || rig.service.shown(&pane).is_some());
    until("the word is said", || {
        rig.service
            .shown(&pane)
            .is_some_and(|shown| shown.program_fresh && shown.program.as_deref() == Some("zsh"))
    });
    assert!(rig.world.kept().is_empty());
}
