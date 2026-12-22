//! The ledger of the terminals bateri keeps on servers: what has to outlive the
//! process.
//!
//! A pane's `ssh-hold` asks the running bateri for a terminal **by the name of its
//! account** (`kablo::hub`, [`crate::hold::wire::Target::Resume`]); the account is
//! the server's key, and what it stands for — where the server is, how the user
//! reaches it, which kablo is on it — lives only in the bateri that made the
//! first terminal there. When bateri is another process (an update carried the
//! panes over, a crash left them with a holder, the Mac restarted and the
//! restored panes ask again) that bateri has to be told, or the terminal that is
//! still running on the server cannot be shown: the holder would end with a line.
//! This file is the telling. It holds three kinds of rows:
//!
//! - **an account** (`A`): the key, the server as the user typed it, the `ssh`
//!   arguments that reach it, and the platform and version of the kablo put there
//!   — [`Known`], enough to start a client without asking the user anything. It
//!   exists as long as one of its terminals is meant to live. **This Mac's account**
//!   ([`super::local`]) has no server to name and no arguments: its row is an `L`,
//!   the platform and the version alone, and a ledger that has one is written as
//!   version 2 (without it, as version 1, which an earlier bateri reads too). **Where
//!   the kablo is** is part of the row from version 3: kablo moved from one directory
//!   below the home directory to another ([`Root`]), and a terminal started before the
//!   move runs from the former one, so a row says which. A row with no root, which is
//!   every row of version 1 and 2, was written before the move: its kablo is in the
//!   former directory. A ledger with an account in the current directory is written as
//!   version 3 (an earlier bateri does not read it: the file has one reader);
//! - **a terminal** (`T … live`): a terminal bateri started, with the pane that
//!   shows it; it is written when the request is made (a crash between the request
//!   and the server's answer must not leave a terminal nobody can name) and
//!   dropped when the terminal ends, when the server says it is not there, or
//!   when another computer takes it;
//! - **a terminal to end** (`T … ending`): one that was asked to end and has not
//!   been seen to. A connection that is down cannot carry the request, and a quit
//!   does not wait for a server that does not answer: the row waits for the next
//!   connection to the account, which ends the terminal before anything else
//!   ([`Ledger::ending`]). It is also what Quit and End Programs makes of every live
//!   terminal.
//!
//! A terminal row may say the pane it carries has a program's **view** open (`view`, after
//! the state; version 2): the view lives on messages the terminal's bytes carry, and a bateri
//! that finds the terminal again offers the program a restart of it
//! ([`Ledger::set_view`], [`Ledger::view_of`]). The row also says **what the program calls
//! itself** (`name:`, [`ViewMark::program`]) and whether the view **waits** behind the card that
//! asks the person to open it again (`waits` after a bateri quit unexpectedly, `stopped` after a
//! page of it failed: [`WaitCause`], [`Ledger::set_view_waits`]): the view is not opened by itself, and
//! that stays so until the card is answered, whichever way the bateri after it was left, and the
//! card says which of the two it was (both are version 4: a ledger with neither is
//! written as before, and an earlier bateri that finds a fourth version reads it as no ledger).
//! One more fact outlives the process and is
//! not a terminal's: that the bateri that left did so **for an update** (`U`; version 2),
//! which is what tells the one that starts next that the terminals left in the ledger are
//! carried on and not left behind by a crash ([`Ledger::leave_for_update`],
//! [`Ledger::arrived_by_update`]).
//!
//! **What is not here.** No secret: the arguments are the ones the session
//! record already keeps for a remote pane (`restore`'s `remote_line`), a password
//! lives in the Keychain, and a login is asked again when the connection needs it.
//! Not `ssh -G`'s dump either ([`KabloHost::config`]): nothing reads it after the
//! account was decided, so a [`Known`] server has it empty.
//!
//! **The file** is `{session directory}/kablo` ([`crate::restore::ledger_path`]):
//! the session directory is named by the bundle, so a development build and the
//! installed app never see each other's terminals — a ledger they shared would have
//! one end the other's — and the sweeps of the layout leave it alone. Its text is
//! line based like the layout's: the first line names the version ([`HEADER`] +
//! [`VERSION`]), then `A {key} {host} {port|-} {target} {version} [{root}] {argument}…`,
//! `L {target} {version} [{root}]` (version 2; the `root` of both is the directory itself, from
//! version 3) and `T {account} {terminal} {pane|-} {live|ending}`, text fields escaped as the
//! layout's are. Every version the writer still writes is read, and a version's
//! text stays frozen in the tests; a file that is not understood is an empty ledger
//! (a newer bateri's after a downgrade is dropped, not misread). Every change is
//! written through a temporary name and a `rename` (a half-written file is never
//! read), and the file — not a copy in memory — is the truth: each call reads it
//! again. A change is a read, an edit and a rewrite of the whole file, so two
//! processes of one bundle at the same moment can lose one another's change; the
//! second bateri of a bundle does not restore or save windows, and that is the
//! only way two meet, so the case is a known limit, not one guarded against.
//! Without a path ([`Ledger::memory`]: a timed run, a process with no bundle) the
//! same rows live in memory and nothing touches the disk.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bt_core::PaneUuid;
use kablo_proto::SessionId;
use kablo_proto::install::{self, Target};

use super::install::{Installed, Root};
use super::local;
use crate::restore::{escape, unescape, write_atomic};
use crate::ssh_wrap::KabloHost;

/// The first line's word; the version follows it after one space.
pub const HEADER: &str = "bateri-kablo";

/// The version that says where an account's kablo is. A ledger is written as the newest only when
/// it needs it: [`NAMED`] for one with a view that carries its program's name or its wait.
pub const VERSION: u32 = 3;

/// The version that can hold a view's program name and the wait of the view ([`Row::program`],
/// [`Row::waits`]): written only for a ledger that has one.
const NAMED: u32 = 4;

/// The version that can hold this Mac's account, a view and an update: what a ledger that has
/// one and no account in the current root is written as.
const WITH_MAC: u32 = 2;

/// The oldest version the writer still writes (a ledger with no account of this Mac), and so the
/// oldest the reader keeps reading.
pub const OLDEST: u32 = 1;

/// A server as the ledger remembers it: what [`Ledger::remember`] was told when the
/// account was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    /// The account's key ([`crate::ssh_wrap::host_key`]).
    pub key: String,
    /// The server as the user typed it (`rasp`).
    pub host: String,
    /// The port the arguments name.
    pub port: Option<u16>,
    /// The `ssh` arguments that reach the server, the program's name first.
    pub argv: Vec<String>,
    /// The platform kablo was put on.
    pub target: Target,
    /// The version of the kablo there.
    pub version: String,
    /// The root the kablo is in.
    pub root: Root,
}

impl Known {
    /// The server, as the service starts a client for it. `config` is empty: it is
    /// decided once, when the account is made, and nothing reads it afterwards.
    pub fn server(&self) -> KabloHost {
        if self.is_local() {
            return local::host();
        }
        KabloHost {
            host: self.host.clone(),
            port: self.port,
            argv: self.argv.clone(),
            config: String::new(),
            key: self.key.clone(),
        }
    }

    /// Whether the account is this Mac's ([`local::is_account`]).
    pub fn is_local(&self) -> bool {
        local::is_account(&self.key)
    }

    /// The kablo that is on the server, as installing it left it.
    pub fn installed(&self) -> Installed {
        Installed {
            target: self.target,
            version: self.version.clone(),
            path: self.root.path(&self.version).unwrap_or_default(),
            fresh: false,
            census: None,
        }
    }
}

/// A terminal of the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The account that holds it.
    pub account: String,
    /// Its name on the server.
    pub terminal: SessionId,
    /// The pane that showed it; none for a terminal that is only to be ended.
    pub pane: Option<PaneUuid>,
    /// Asked to end and not seen to have: the next connection ends it.
    pub ending: bool,
    /// The program in the pane it carries has a view open.
    pub view: bool,
    /// What that program calls itself, as the view said it (cut and cleaned by the session);
    /// none for a row written before it was kept.
    pub program: Option<String>,
    /// The view is not opened by itself where the pane is shown again: a card asks the person,
    /// and says why. It stays until the card is answered or the program is gone.
    pub waits: Option<WaitCause>,
}

/// Why a view waits behind a card: the words after the state, `waits` or `stopped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    /// bateri quit unexpectedly with the view open (`waits`).
    Quit,
    /// A page of the view failed in bateri's own code (`stopped`).
    Stopped,
}

/// What a ledger says of a view that was open ([`Ledger::view_mark`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewMark {
    /// What the program called itself; none for a row written before it was kept.
    pub program: Option<String>,
    /// The view waits for the person, and why ([`Row::waits`]).
    pub waits: Option<WaitCause>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Rows {
    accounts: BTreeMap<String, Known>,
    terminals: Vec<Row>,
    /// The bateri that wrote this left to be updated.
    updating: bool,
}

impl Rows {
    fn position(&self, account: &str, terminal: &SessionId) -> Option<usize> {
        self.terminals
            .iter()
            .position(|row| row.account == account && row.terminal == *terminal)
    }

    /// An account with no terminal meant to live is forgotten: it is only there to
    /// show them again. Called where a terminal stops being one, never where an account
    /// is made (its first terminal comes a moment after it).
    fn forget_idle_accounts(&mut self) {
        let terminals = &self.terminals;
        self.accounts.retain(|key, _| {
            terminals
                .iter()
                .any(|row| !row.ending && row.account == *key)
        });
    }

    fn render(&self) -> String {
        // The oldest version that holds everything there is to write: an earlier bateri reads a
        // ledger that has no account of this Mac, no view and no update, and one whose accounts
        // are all in the former root, which is where a row with no root is.
        let version = if self
            .terminals
            .iter()
            .any(|row| row.program.is_some() || row.waits.is_some())
        {
            NAMED
        } else if self
            .accounts
            .values()
            .any(|known| known.root == Root::Current)
        {
            VERSION
        } else if self.accounts.contains_key(local::ACCOUNT)
            || self.updating
            || self.terminals.iter().any(|row| row.view)
        {
            WITH_MAC
        } else {
            OLDEST
        };
        let mut out = format!("{HEADER} {version}\n");
        if self.updating {
            out.push_str("U\n");
        }
        for known in self.accounts.values() {
            // From version 3 a row says its root; before, there was one place and no word for it.
            let root = if version >= VERSION {
                format!(" {}", known.root.dir())
            } else {
                String::new()
            };
            if known.is_local() {
                out.push_str(&format!(
                    "L {} {}{root}\n",
                    known.target.triple(),
                    escape(&known.version)
                ));
                continue;
            }
            out.push_str(&format!(
                "A {} {} {} {} {}{root}",
                escape(&known.key),
                escape(&known.host),
                known.port.map_or("-".to_owned(), |port| port.to_string()),
                known.target.triple(),
                escape(&known.version),
            ));
            for arg in &known.argv {
                out.push(' ');
                out.push_str(&escape(arg));
            }
            out.push('\n');
        }
        for row in &self.terminals {
            out.push_str(&format!(
                "T {} {} {} {}{}",
                escape(&row.account),
                row.terminal.as_str(),
                row.pane.as_ref().map_or("-", PaneUuid::as_str),
                if row.ending { "ending" } else { "live" },
                if row.view { " view" } else { "" },
            ));
            // The words after the state are the ones a version holds; the line ends with them.
            match row.waits {
                Some(WaitCause::Quit) => out.push_str(" waits"),
                Some(WaitCause::Stopped) => out.push_str(" stopped"),
                None => {}
            }
            if let Some(program) = &row.program {
                out.push_str(&format!(" name:{}", escape(program)));
            }
            out.push('\n');
        }
        out
    }

    /// `None` for text that is not exactly understood.
    fn parse(text: &str) -> Option<Rows> {
        let mut lines = text.split('\n');
        let mut header = lines.next()?.split(' ');
        if header.next()? != HEADER {
            return None;
        }
        let version = header.next()?.parse::<u32>().ok()?;
        if !(OLDEST..=NAMED).contains(&version) || header.next().is_some() {
            return None;
        }
        let mut rows = Rows::default();
        let mut ended = false;
        for line in lines {
            // Only the final line break may leave an empty line.
            if ended {
                return None;
            }
            if line.is_empty() {
                ended = true;
                continue;
            }
            let mut tokens = line.split(' ');
            match tokens.next()? {
                "A" => {
                    let known = parse_account(&mut tokens, version)?;
                    if rows.accounts.insert(known.key.clone(), known).is_some() {
                        return None;
                    }
                }
                // This Mac's account: from version 2 on, and only once.
                "L" if version >= 2 => {
                    let known = parse_local(&mut tokens, version)?;
                    if rows.accounts.insert(known.key.clone(), known).is_some() {
                        return None;
                    }
                }
                // That the bateri left to be updated: from version 2 on, and only once.
                "U" if version >= 2 && !rows.updating => rows.updating = true,
                "T" => {
                    let row = parse_terminal(&mut tokens, version)?;
                    if rows.position(&row.account, &row.terminal).is_some() {
                        return None;
                    }
                    rows.terminals.push(row);
                }
                _ => return None,
            }
            if tokens.next().is_some() {
                return None;
            }
        }
        ended.then_some(rows)
    }
}

/// The root of an `A` or `L` line, which a line says from version 3 on: the directory itself,
/// one of the two roots and no other. A line of an earlier version has none, and its kablo is in
/// the former root.
fn parse_root<'a>(tokens: &mut impl Iterator<Item = &'a str>, version: u32) -> Option<Root> {
    if version < VERSION {
        return Some(Root::Former);
    }
    let word = tokens.next()?;
    [Root::Current, Root::Former]
        .into_iter()
        .find(|root| root.dir() == word)
}

/// An `A` line's fields after the letter; the arguments run to the end of the line.
fn parse_account<'a>(tokens: &mut impl Iterator<Item = &'a str>, version: u32) -> Option<Known> {
    let key = unescape(tokens.next()?)?;
    let host = unescape(tokens.next()?)?;
    let port = match tokens.next()? {
        "-" => None,
        port => Some(port.parse::<u16>().ok()?),
    };
    let triple = tokens.next()?;
    let target = Target::ALL
        .into_iter()
        .find(|target| target.triple() == triple)?;
    let kablo = unescape(tokens.next()?)?;
    install::install_path(&kablo).ok()?;
    let root = parse_root(tokens, version)?;
    let argv = tokens.map(unescape).collect::<Option<Vec<String>>>()?;
    // This Mac's account has a row of its own: an `A` with its key is not one.
    (!key.is_empty() && !host.is_empty() && !argv.is_empty() && !local::is_account(&key)).then_some(
        Known {
            key,
            host,
            port,
            argv,
            target,
            version: kablo,
            root,
        },
    )
}

/// An `L` line's fields after the letter: this Mac's account, the platform and the version.
fn parse_local<'a>(tokens: &mut impl Iterator<Item = &'a str>, version: u32) -> Option<Known> {
    let triple = tokens.next()?;
    let target = Target::ALL
        .into_iter()
        .find(|target| target.triple() == triple)?;
    let kablo = unescape(tokens.next()?)?;
    install::install_path(&kablo).ok()?;
    let root = parse_root(tokens, version)?;
    Some(Known {
        key: local::ACCOUNT.to_owned(),
        host: String::new(),
        port: None,
        argv: Vec::new(),
        target,
        version: kablo,
        root,
    })
}

/// A `T` line's fields after the letter.
fn parse_terminal<'a>(tokens: &mut impl Iterator<Item = &'a str>, version: u32) -> Option<Row> {
    let account = unescape(tokens.next()?)?;
    let terminal = SessionId::new(tokens.next()?).ok()?;
    let pane = match tokens.next()? {
        "-" => None,
        pane => Some(PaneUuid::parse(pane)?),
    };
    let ending = match tokens.next()? {
        "live" => false,
        "ending" => true,
        _ => return None,
    };
    // The words after the state, in a ledger that has such things, each once and in the order
    // they are written; the line ends after them.
    let mut view = false;
    let mut waits = None;
    let mut program = None;
    for word in tokens {
        match word {
            "view" if version >= 2 && !view && waits.is_none() && program.is_none() => view = true,
            "waits" if version >= NAMED && waits.is_none() && program.is_none() => {
                waits = Some(WaitCause::Quit);
            }
            "stopped" if version >= NAMED && waits.is_none() && program.is_none() => {
                waits = Some(WaitCause::Stopped);
            }
            name if version >= NAMED && program.is_none() && name.starts_with("name:") => {
                program = Some(unescape(&name["name:".len()..])?);
            }
            _ => return None,
        }
    }
    (!account.is_empty() && (view || (waits.is_none() && program.is_none()))).then_some(Row {
        account,
        terminal,
        pane,
        ending,
        view,
        program,
        waits,
    })
}

/// The ledger. See the module documentation.
pub struct Ledger {
    path: Option<PathBuf>,
    /// Serializes the calls of this process and, without a path, is the ledger.
    rows: Mutex<Rows>,
    /// The terminals this process could not start again ([`Ledger::unbind`]). Not written down:
    /// the next bateri tries them again.
    unstarted: Mutex<BTreeSet<(String, SessionId)>>,
    /// How many times the file was read ([`Ledger::loads`]).
    #[cfg(test)]
    loads: std::sync::atomic::AtomicUsize,
}

impl Ledger {
    /// A ledger kept in `path`; the file need not exist yet.
    pub fn open(path: PathBuf) -> Ledger {
        Ledger {
            path: Some(path),
            rows: Mutex::new(Rows::default()),
            unstarted: Mutex::new(BTreeSet::new()),
            #[cfg(test)]
            loads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// A ledger that lives in memory only.
    pub fn memory() -> Ledger {
        Ledger {
            path: None,
            rows: Mutex::new(Rows::default()),
            unstarted: Mutex::new(BTreeSet::new()),
            #[cfg(test)]
            loads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Where the ledger is written, if it is.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn read<T>(&self, ask: impl FnOnce(&Rows) -> T) -> T {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        self.load(&mut rows);
        ask(&rows)
    }

    /// Applies `change` to what the file says and writes the result when it
    /// changed anything (`true`). A write that fails is not an error the caller can
    /// act on: the next change writes the whole file again.
    fn change<T>(&self, change: impl FnOnce(&mut Rows) -> (bool, T)) -> T {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        self.load(&mut rows);
        let (changed, out) = change(&mut rows);
        if changed && let Some(path) = &self.path {
            let _ = save(path, &rows);
        }
        out
    }

    fn load(&self, rows: &mut Rows) {
        if let Some(path) = &self.path {
            #[cfg(test)]
            self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *rows = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| Rows::parse(&text))
                .unwrap_or_default();
        }
    }

    /// How many times the file has been read and parsed: what a test counts to see that a path
    /// does not read it.
    #[cfg(test)]
    pub fn loads(&self) -> usize {
        self.loads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The server of an account, if the ledger remembers it.
    pub fn known(&self, account: &str) -> Option<Known> {
        self.read(|rows| rows.accounts.get(account).cloned())
    }

    /// Remembers the server an account was made for and the kablo that is on it
    /// (again, when the kablo was renewed).
    pub fn remember(&self, server: &KabloHost, installed: &Installed) {
        let known = Known {
            key: server.key.clone(),
            host: server.host.clone(),
            port: server.port,
            argv: server.argv.clone(),
            target: installed.target,
            version: installed.version.clone(),
            root: installed.root(),
        };
        self.change(|rows| {
            let same = rows.accounts.get(&known.key) == Some(&known);
            if !same {
                rows.accounts.insert(known.key.clone(), known);
            }
            (!same, ())
        });
    }

    /// A terminal bateri started (or took up again) for `pane`. One already marked
    /// to end stays so. Returns what the row says of the view its pane had open (one taken up
    /// again may have one: [`Ledger::view_mark`]), read in the same pass.
    pub fn shown(
        &self,
        account: &str,
        terminal: &SessionId,
        pane: Option<&PaneUuid>,
    ) -> Option<ViewMark> {
        self.change(|rows| match rows.position(account, terminal) {
            Some(at) => {
                let row = &mut rows.terminals[at];
                let view = row.view.then(|| ViewMark {
                    program: row.program.clone(),
                    waits: row.waits,
                });
                if row.pane.as_ref() == pane || pane.is_none() {
                    return (false, view);
                }
                row.pane = pane.cloned();
                (true, view)
            }
            None => {
                rows.terminals.push(Row {
                    account: account.to_owned(),
                    terminal: terminal.clone(),
                    pane: pane.cloned(),
                    ending: false,
                    view: false,
                    program: None,
                    waits: None,
                });
                (true, None)
            }
        })
    }

    /// The terminal is no pane's any more and is still meant to live: the pane it was in was
    /// given another one because this one could not be started again. It is shown again by a
    /// later launch, as a terminal no pane shows is ([`Ledger::unshown_local`]) — not by this
    /// one, which has just seen it fail.
    pub fn unbind(&self, account: &str, terminal: &SessionId) {
        if let Ok(mut unstarted) = self.unstarted.lock() {
            unstarted.insert((account.to_owned(), terminal.clone()));
        }
        self.change(|rows| match rows.position(account, terminal) {
            Some(at) if rows.terminals[at].pane.is_some() => {
                rows.terminals[at].pane = None;
                (true, ())
            }
            _ => (false, ()),
        });
    }

    /// What the pane `from` carried is carried by the pane `to` now: a terminal of this Mac whose
    /// pane did not come back comes back in a tab of its own, under a new pane. Every row that
    /// names `from` names `to` — the terminal of this Mac and the server's terminal the pipe in it
    /// shows go together: left with a pane that is not there, the server's would be refused to
    /// that pipe, as shown by another pane. The caller says `from` is not open: an open pane that
    /// shows the server's terminal (with a pipe of its own) keeps it. How many rows moved.
    pub fn rehome(&self, from: &PaneUuid, to: &PaneUuid) -> usize {
        self.change(|rows| {
            let mut moved = 0;
            for row in rows
                .terminals
                .iter_mut()
                .filter(|row| row.pane.as_ref() == Some(from))
            {
                row.pane = Some(to.clone());
                moved += 1;
            }
            (moved > 0, moved)
        })
    }

    /// The terminal was asked to end: the row stays until it is seen to have.
    pub fn end(&self, account: &str, terminal: &SessionId) {
        self.change(|rows| {
            match rows.position(account, terminal) {
                Some(at) if rows.terminals[at].ending => return (false, ()),
                Some(at) => rows.terminals[at].ending = true,
                None => rows.terminals.push(Row {
                    account: account.to_owned(),
                    terminal: terminal.clone(),
                    pane: None,
                    ending: true,
                    view: false,
                    program: None,
                    waits: None,
                }),
            }
            rows.forget_idle_accounts();
            (true, ())
        });
    }

    /// The terminal is not there any more (it ended, the server does not have it, another
    /// computer took it): its row goes.
    pub fn gone(&self, account: &str, terminal: &SessionId) {
        self.change(|rows| {
            let Some(at) = rows.position(account, terminal) else {
                return (false, ());
            };
            rows.terminals.remove(at);
            rows.forget_idle_accounts();
            (true, ())
        });
    }

    /// The server has nothing of bateri's any more (Shell ▸ Remove bateri from “{host}”): its
    /// account and all of its terminals, those meant to live and those to end, are forgotten —
    /// there is nothing left on it to show again or to end.
    pub fn forget_account(&self, account: &str) {
        self.change(|rows| {
            let before = (rows.accounts.len(), rows.terminals.len());
            rows.accounts.remove(account);
            rows.terminals.retain(|row| row.account != account);
            ((rows.accounts.len(), rows.terminals.len()) != before, ())
        });
    }

    /// Whether a terminal is meant to live and its account is known: a pane that
    /// shows it can be started again.
    pub fn keeps(&self, account: &str, terminal: &SessionId) -> bool {
        self.read(|rows| {
            rows.accounts.contains_key(account)
                && rows
                    .position(account, terminal)
                    .is_some_and(|at| !rows.terminals[at].ending)
        })
    }

    /// The pane the ledger says shows `terminal`; none when it records no pane.
    pub fn pane_of(&self, account: &str, terminal: &SessionId) -> Option<PaneUuid> {
        self.read(|rows| {
            let at = rows.position(account, terminal)?;
            rows.terminals[at].pane.clone()
        })
    }

    /// The terminals of an account that are to be ended.
    pub fn ending(&self, account: &str) -> Vec<SessionId> {
        self.read(|rows| {
            rows.terminals
                .iter()
                .filter(|row| row.ending && row.account == account)
                .map(|row| row.terminal.clone())
                .collect()
        })
    }

    /// Every terminal meant to live is marked to end (Quit and End Programs): how many there
    /// were.
    pub fn end_all(&self) -> usize {
        self.change(|rows| {
            let mut count = 0;
            for row in rows.terminals.iter_mut().filter(|row| !row.ending) {
                row.ending = true;
                count += 1;
            }
            rows.forget_idle_accounts();
            (count > 0, count)
        })
    }

    /// The terminal of this Mac that carried the pane's bytes before the bateri that showed it
    /// was gone, when it is meant to live: the pane is shown it again instead of getting a new
    /// one.
    pub fn local_terminal_of(&self, pane: &PaneUuid) -> Option<SessionId> {
        self.read(|rows| {
            rows.terminals
                .iter()
                .find(|row| {
                    !row.ending
                        && local::is_account(&row.account)
                        && row.pane.as_ref() == Some(pane)
                })
                .map(|row| row.terminal.clone())
        })
    }

    /// The terminals of this Mac that are meant to live and that none of `shown` carries — the
    /// panes that show their terminals now. What a launch finds left over this way runs a program
    /// nobody sees: its pane did not come back (a layout that was lost, a tab that could not be
    /// built), or came back as an ordinary pane before the terminal could be reached. It is shown
    /// again, never ended: ending it would end a program the user did not close.
    pub fn unshown_local(&self, shown: &[PaneUuid]) -> Vec<SessionId> {
        let unstarted = self
            .unstarted
            .lock()
            .map_or_else(|_| BTreeSet::new(), |set| set.clone());
        self.read(|rows| {
            rows.terminals
                .iter()
                .filter(|row| {
                    !row.ending
                        && local::is_account(&row.account)
                        && !row.pane.as_ref().is_some_and(|pane| shown.contains(pane))
                        && !(row.pane.is_none()
                            && unstarted.contains(&(row.account.clone(), row.terminal.clone())))
                })
                .map(|row| row.terminal.clone())
                .collect()
        })
    }

    /// Whether the program in the pane the terminal carries has a view open: said as the view
    /// opens and closes, read by the bateri that finds the terminal again. Opening says what the
    /// program calls itself (`program`) and ends any wait of an earlier view; closing forgets
    /// both.
    pub fn set_view(&self, account: &str, terminal: &SessionId, open: bool, program: Option<&str>) {
        self.change(|rows| {
            let Some(at) = rows.position(account, terminal) else {
                return (false, ());
            };
            let program = program.filter(|_| open).map(str::to_owned);
            let row = &mut rows.terminals[at];
            if row.view == open && row.program == program && row.waits.is_none() {
                return (false, ());
            }
            row.view = open;
            row.program = program;
            row.waits = None;
            (true, ())
        });
    }

    /// Says that the view the terminal's pane had open waits for the person, and why (`waits`,
    /// `stopped`), or does not any more. A terminal with no view open has nothing to wait.
    pub fn set_view_waits(&self, account: &str, terminal: &SessionId, waits: Option<WaitCause>) {
        self.change(|rows| {
            let Some(at) = rows.position(account, terminal) else {
                return (false, ());
            };
            let row = &mut rows.terminals[at];
            if !row.view || row.waits == waits {
                return (false, ());
            }
            row.waits = waits;
            (true, ())
        });
    }

    /// Whether the terminal's pane had a view open when it was last said.
    #[cfg(test)]
    pub fn view_of(&self, account: &str, terminal: &SessionId) -> bool {
        self.read(|rows| {
            rows.position(account, terminal)
                .is_some_and(|at| rows.terminals[at].view)
        })
    }

    /// What the ledger says of the view the terminal's pane had open; none when it had none.
    pub fn view_mark(&self, account: &str, terminal: &SessionId) -> Option<ViewMark> {
        self.read(|rows| {
            let row = &rows.terminals[rows.position(account, terminal)?];
            row.view.then(|| ViewMark {
                program: row.program.clone(),
                waits: row.waits,
            })
        })
    }

    /// The bateri is leaving to be updated: what stays in the ledger is carried on by the one
    /// that starts next, not left behind.
    pub fn leave_for_update(&self) {
        self.change(|rows| (!std::mem::replace(&mut rows.updating, true), ()));
    }

    /// Whether the bateri before this one left to be updated; said once — the mark goes with the
    /// answer, so that the launch after a crash is not taken for the update's.
    pub fn arrived_by_update(&self) -> bool {
        self.change(|rows| {
            let updating = std::mem::take(&mut rows.updating);
            (updating, updating)
        })
    }

    /// The terminals of one account, those meant to live and those to end, in the order they were
    /// started: the ones a new kablo on its machine renews, and no others.
    pub fn terminals_of(&self, account: &str) -> Vec<SessionId> {
        self.read(|rows| {
            rows.terminals
                .iter()
                .filter(|row| row.account == account)
                .map(|row| row.terminal.clone())
                .collect()
        })
    }

    /// The terminals the ledger has, in the order they were started.
    pub fn terminals(&self) -> Vec<Row> {
        self.read(|rows| rows.terminals.clone())
    }
}

/// Writes the ledger, creating its directory (private) if it is not there yet.
fn save(path: &Path, rows: &Rows) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    write_atomic(path, rows.render().as_bytes())
}

#[cfg(test)]
mod tests;
