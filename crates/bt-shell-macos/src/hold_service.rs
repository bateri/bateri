//! The application's end of `bateri ssh-hold`: the listener that panes' programs
//! connect to, started beside the focus listener in this instance's directory.
//!
//! The service itself, the steps over ssh and the install are
//! `bt-shell-common::kablo` (`service`, `ssh`, `install`); this module gives
//! them the three things only the application has: **which pane a process is
//! in** (the pane whose pseudo-terminal is the process's controlling
//! terminal — the kernel's record, asked on the main queue where the panes
//! are), the **settings** as the file says them now, and **kablo's binaries**
//! as the package carries them (`Contents/Resources/kablo`; a build without the
//! package has no kablo calls and every `ssh` is the plain one).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;

use crate::app::delegate;
use crate::pane::{KeptLogin, Login, Removals};
use crate::{child, settings, ssh_route};
use bt_core::PaneUuid;
use bt_shell_common::kablo::install::Bundle;
use bt_shell_common::kablo::ledger::{Ledger, ViewMark, WaitCause};
use bt_shell_common::kablo::local;
use bt_shell_common::kablo::roster::{Background, Known};
use bt_shell_common::kablo::service::{
    Answer, Backend, LocalAsk, Machine, PaneFound, PaneLink, Peer, QUIT_END_WAIT, Screen, Service,
    Setup, Shown, Survey,
};
use bt_shell_common::kablo::ssh::SshBackend;
use bt_shell_common::kablo::{SessionId, StatusRecord};

/// The running service: for as long as the process lives.
static SERVICE: OnceLock<Service> = OnceLock::new();

/// The ledger of the terminals kept on servers ([`Ledger`]). Opened **before** the
/// service, on the main thread, because the launch asks it things (which terminal a
/// restored pane may ask for again) while the service is still being started on the
/// thread that sweeps the sockets.
static LEDGER: OnceLock<Arc<Ledger>> = OnceLock::new();

/// Opens the ledger at `path` (the session directory's, [`bt_shell_common::restore::ledger_path`]);
/// `None` — a timed run, a process with no bundle — keeps it in memory, where nothing of the
/// user's is read or written.
pub(crate) fn open_ledger(path: Option<std::path::PathBuf>) {
    let ledger = match path {
        Some(path) => Ledger::open(path),
        None => Ledger::memory(),
    };
    let _ = LEDGER.set(Arc::new(ledger));
}

fn ledger() -> Arc<Ledger> {
    Arc::clone(LEDGER.get_or_init(|| Arc::new(Ledger::memory())))
}

/// Whether a restored pane may ask for the terminal it showed: the ledger has it as one meant
/// to live, on an account it knows how to reach.
pub(crate) fn keeps(account: &str, terminal: &SessionId) -> bool {
    ledger().keeps(account, terminal)
}

/// A launch that carried no program over ends the terminals the bateri before it left
/// behind ([`bt_shell_common::kablo::quit::ends_leftovers`]): marked in the ledger, and
/// ended by the first connection to their servers, before anything else. How many.
pub(crate) fn end_leftovers() -> usize {
    ledger().end_all()
}

/// `done` is told, on a thread of its own, whether this Mac's account is there
/// ([`Service::when_local`]) — `false` at once where there is no service, and when the service did
/// not come up in [`SERVICE_WAIT`]: the launch's first windows do not wait for it.
pub(crate) fn when_local(done: impl FnOnce(bool) + Send + 'static) {
    // No thread to wait on: nothing is shown again now, and nothing is ended either — the
    // terminals wait for the next launch.
    let _ = std::thread::Builder::new()
        .name("bateri waits for this Mac's account".into())
        .spawn(move || match service() {
            Some(service) => service.when_local(done),
            None => done(false),
        });
}

/// The terminals of this Mac that are meant to live and that none of `shown` carries
/// ([`Ledger::unshown_local`]): a launch shows them again. What became of the terminals at the
/// launch's start (a crash under `keep_running = "update"`, [`end_leftovers`]) was decided before,
/// and what the table says of a quit was done by the quit itself.
pub(crate) fn unshown_local(shown: &[PaneUuid]) -> Vec<SessionId> {
    match SERVICE.get() {
        Some(service) => service.unshown_local(shown),
        None => ledger().unshown_local(shown),
    }
}

/// Whether the ledger keeps a terminal of this Mac that none of `shown` carries — not even one a
/// pane left running when its person chose an ordinary shell, which comes back at the next launch:
/// a process in such a terminal is in no pane **yet** ([`PaneFound::Coming`]).
pub(crate) fn uncarried_local(shown: &[PaneUuid]) -> bool {
    !ledger().unshown_local(shown).is_empty()
}

/// The pane the ledger says carries the terminal of this Mac `terminal`.
pub(crate) fn local_pane_of(terminal: &SessionId) -> Option<PaneUuid> {
    ledger().pane_of(local::ACCOUNT, terminal)
}

/// What the pane `from` carried is carried by `to` now ([`Ledger::rehome`]): `from` is not open.
pub(crate) fn rehome(from: &PaneUuid, to: &PaneUuid) {
    ledger().rehome(from, to);
}

/// Whether the ledger has a terminal of this Mac that is meant to live: a launch that asks it
/// finds out whether there is anything to show again.
pub(crate) fn keeps_local() -> bool {
    ledger()
        .terminals()
        .iter()
        .any(|row| !row.ending && local::is_account(&row.account))
}

/// This bateri is leaving to be updated: the terminals the ledger keeps are carried on by the one
/// that starts next ([`Ledger::leave_for_update`]).
pub(crate) fn leave_for_update() {
    ledger().leave_for_update();
}

/// Whether the bateri before this one left to be updated; said once
/// ([`Ledger::arrived_by_update`]).
pub(crate) fn arrived_by_update() -> bool {
    ledger().arrived_by_update()
}

/// A quit that ends the terminals ([`bt_shell_common::kablo::quit`]): the terminals the
/// panes have — the one of this Mac that carries a pane's bytes and the one a server keeps that
/// it shows — are asked to end and waited for, at most [`QUIT_END_WAIT`] — a server that does not
/// answer is ended at the next connection. **Before** the panes' programs are signalled.
pub(crate) fn end_all(panes: &[PaneUuid]) {
    if let Some(service) = SERVICE.get() {
        service.end_all(panes, QUIT_END_WAIT);
    }
}

/// The user cleared the pane's scrollback: the terminals it has forget theirs
/// ([`Service::forget_past`]).
pub(crate) fn forget_past(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.forget_past(pane);
    }
}

/// The program of a view in the pane ended on the server the pane shows with what it was sent
/// unread: the server's terminal is asked to drop it, behind what the pipe had passed on
/// ([`Service::drop_shown`]). From the thread that writes the pane's input; a pane that shows
/// no such terminal is nothing to do.
pub(crate) fn drop_shown(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.drop_shown(pane);
    }
}

/// Whether `pane` chose an ordinary shell over the terminal of this Mac it found again, which runs
/// on unseen ([`Service::left_running`]): the pane's close and a quit that ends the programs end
/// it. `false` in a process without the service.
pub(crate) fn left_running(pane: &PaneUuid) -> bool {
    SERVICE
        .get()
        .is_some_and(|service| service.left_running(pane))
}

/// The terminal of this Mac whose row in the ledger is the pane's own — the one that carries its
/// bytes —, as far as what the pane runs goes: a pane that left the terminal it found again
/// running for an ordinary shell has none ([`Service::local_terminal`]), so that what its shell
/// does is not written on that terminal's row nor read from it.
fn own_terminal(pane: &PaneUuid) -> Option<SessionId> {
    match SERVICE.get() {
        Some(service) => service.local_terminal(pane),
        None => ledger().local_terminal_of(pane),
    }
}

/// A view opened or closed in the pane: said beside the terminal of this Mac that carries its
/// bytes ([`Ledger::set_view`]), with the name the program gave itself when it opened, and to the
/// service, whose log says what a pane that is let go of shows ([`Service::view_changed`]). An
/// opening ends a wait of the view before it.
pub(crate) fn view_changed(pane: &PaneUuid, open: bool, program: Option<&str>) {
    if let Some(terminal) = own_terminal(pane) {
        ledger().set_view(local::ACCOUNT, &terminal, open, program);
        if let Some(service) = SERVICE.get() {
            service.view_changed(&terminal, open, program);
        }
    }
}

/// The program in front of the terminal of this Mac that carries the pane's bytes, as kablo last
/// said ([`Service::local_program`]); `None` where it has not said, and in a process without the
/// service.
pub(crate) fn local_program(pane: &PaneUuid) -> Option<String> {
    let terminal = own_terminal(pane)?;
    SERVICE.get()?.local_program(&terminal)
}

/// What the ledger says of the view the pane's terminal of this Mac had open when it was last
/// said ([`Ledger::view_mark`]); `None` when it had none.
pub(crate) fn view_mark(pane: &PaneUuid) -> Option<ViewMark> {
    own_terminal(pane).and_then(|terminal| ledger().view_mark(local::ACCOUNT, &terminal))
}

/// The view the pane's terminal of this Mac had open waits for the person, and why, or does not
/// any more ([`Ledger::set_view_waits`]).
pub(crate) fn view_waits(pane: &PaneUuid, waits: Option<WaitCause>) {
    if let Some(terminal) = own_terminal(pane) {
        ledger().set_view_waits(local::ACCOUNT, &terminal, waits);
    }
}

/// Whether this launch follows a bateri that did not quit cleanly (and was not an update's
/// relaunch): said by the application before the first pane is made
/// ([`set_unexpected_launch`]).
static UNEXPECTED_LAUNCH: AtomicBool = AtomicBool::new(false);

/// This launch follows an unexpected quit, or does not.
pub(crate) fn set_unexpected_launch(unexpected: bool) {
    UNEXPECTED_LAUNCH.store(unexpected, Ordering::Relaxed);
}

/// Whether the launch follows an unexpected quit ([`set_unexpected_launch`]): what the panes show
/// again of a program's view then waits for the person.
pub(crate) fn unexpected_launch() -> bool {
    UNEXPECTED_LAUNCH.load(Ordering::Relaxed)
}

/// The files of the account's machine are written again as its level now says: this Mac's
/// `bateri` command comes or goes with `[commands] level`, without a restart
/// ([`Service::rewrite_files`]).
pub(crate) fn rewrite_files(account: &str) {
    if let Some(service) = SERVICE.get() {
        service.rewrite_files(account);
    }
}

/// [`rewrite_files`] for every account: what an agent's hook is a setting of every machine's
/// ([`bt_shell_common::ssh_wrap::Wants`]), written where the setting now says, on this Mac and on
/// each server the application knows.
pub(crate) fn rewrite_all_files() {
    if let Some(service) = SERVICE.get() {
        service.rewrite_all_files();
    }
}

/// The terminal the pane shows, if it shows one a kablo server keeps (the
/// program in front of it included, as the server last said). `None` for a pane
/// that shows its own shell and, in a process without the service, for every pane.
pub(crate) fn shown(pane: &PaneUuid) -> Option<Shown> {
    SERVICE.get()?.shown(pane)
}

/// What the service asks of the world around it, for what a program wants of a server
/// (`bateri split -S`): the caller waits on a thread of its own, never the main one. `None` in a
/// process without the service.
pub(crate) fn backend() -> Option<Arc<dyn Backend>> {
    Some(SERVICE.get()?.backend())
}

/// The terminals the ledger keeps for the account `account` (a server's), in the order they were
/// started: what a kablo newly written there renews ([`Backend::reach`]).
pub(crate) fn terminals_of(account: &str) -> Vec<bt_shell_common::kablo::SessionId> {
    ledger().terminals_of(account)
}

/// The terminal of this Mac that carries the pane `pane`'s bytes — the pane's own shell, or the
/// program a `bateri split` started for it — if the ledger says there is one. A pane that shows a
/// server's terminal has one too (the pipe to the server runs in it), and it is not what that pane
/// is: [`shown`] answers first.
pub(crate) fn local_terminal(pane: &PaneUuid) -> Option<SessionId> {
    if shown(pane).is_some() {
        return None;
    }
    own_terminal(pane)
}

/// [`shown`] for a pane of this Mac, as far as a program that asks the app something needs it:
/// the terminal and the program in front of it. `None` for a pane that has no terminal of this
/// Mac, or that shows a server's.
pub(crate) fn shown_local(pane: &PaneUuid) -> Option<Shown> {
    let terminal = local_terminal(pane)?;
    let program = SERVICE
        .get()
        .and_then(|service| service.local_program(&terminal));
    Some(Shown {
        account: local::ACCOUNT.to_owned(),
        host: String::new(),
        argv: Vec::new(),
        terminal,
        program,
        program_fresh: true,
        link: PaneLink::Live,
        taken_by: None,
    })
}

/// A program on this Mac started the terminal `terminal` for the pane `pane` is about to be: the
/// ledger has the pane for it before the pane exists, so that the pane, when it starts, finds
/// the terminal instead of making one ([`Service::submit_local`]).
pub(crate) fn register_local(pane: &PaneUuid, terminal: &SessionId) {
    ledger().shown(local::ACCOUNT, terminal, Some(pane));
}

/// The pane `pane` is about to be is for a terminal that is not started: it is made under `name`
/// ([`Service::expect_name`]).
pub(crate) fn expect_name(pane: &PaneUuid, name: SessionId) {
    if let Some(service) = SERVICE.get() {
        service.expect_name(pane, name);
    }
}

/// The folder the server of `account` offers its programs for the bytes of a file, once it is
/// made ([`Service::stage_of`]); `None` before, and in a process without the service.
pub(crate) fn stage_of(account: &str) -> Option<bt_shell_common::stage::Folder> {
    SERVICE.get()?.stage_of(account)
}

/// The terminals the servers keep for the user that no pane of this Mac shows and no other Mac has
/// open ([`elsewhere_all`]), the last to write first: what the service last heard, read without waiting for a server
/// ([`Service::background_all`]). None in a process without the service.
pub(crate) fn background_all() -> Vec<Background> {
    SERVICE
        .get()
        .map(Service::background_all)
        .unwrap_or_default()
}

/// What the service knows of the terminals of every account it has a bridge for, running or not
/// and shown by a pane or not ([`Service::machines`]), read without waiting for a server. None in
/// a process without the service.
pub(crate) fn machines() -> Vec<Machine> {
    SERVICE.get().map(Service::machines).unwrap_or_default()
}

/// What the service knows of the terminals of `account`, read without waiting for the server
/// ([`Service::known`]). None in a process without the service.
pub(crate) fn known(account: &str) -> Vec<Known> {
    SERVICE
        .get()
        .map(|service| service.known(account))
        .unwrap_or_default()
}

/// The terminals the server of `account` keeps that no pane of this Mac shows and no other Mac has
/// open, the last to write first: the server's card lists them ([`Service::background`]). Read without waiting.
pub(crate) fn background(account: &str) -> Vec<Background> {
    SERVICE
        .get()
        .map(|service| service.background(account))
        .unwrap_or_default()
}

/// The terminals of the server of `account` that ended with nobody attached and that no pane
/// shows ([`Service::exited`]): an agent's terminal that finished while the Mac was away, which
/// a pane can still show if it was asked to stay open.
pub(crate) fn exited(account: &str) -> Vec<SessionId> {
    SERVICE
        .get()
        .map(|service| service.exited(account))
        .unwrap_or_default()
}

/// The terminals another Mac has open, the last to write first: what the server's card and the
/// palette's page of a server list under *On other computers* ([`Service::elsewhere_all`]). Read
/// without waiting. None in a process without the service.
pub(crate) fn elsewhere_all() -> Vec<Background> {
    SERVICE
        .get()
        .map(Service::elsewhere_all)
        .unwrap_or_default()
}

/// [`elsewhere_all`] of the server of `account`: the server's card lists them.
pub(crate) fn elsewhere(account: &str) -> Vec<Background> {
    SERVICE
        .get()
        .map(|service| service.elsewhere(account))
        .unwrap_or_default()
}

/// The pane about to be opened for the terminal `terminal` of `account` takes it from the Mac
/// that has it open ([`Service::take_over`]). Said just before the pane starts, like [`claim`].
pub(crate) fn take_over(account: &str, terminal: &SessionId) {
    if let Some(service) = SERVICE.get() {
        service.take_over(account, terminal);
    }
}

/// ⏎ in a pane whose terminal another Mac took: it is taken back ([`Service::bring_back`]).
pub(crate) fn bring_back(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.bring_back(pane);
    }
}

/// Asks every server again for its terminals: for the moments somebody is about to look at
/// the list (the palette opening). The answer renews [`background_all`] and, when it differs,
/// reaches [`crate::app::AppDelegate::background_changed`].
pub(crate) fn refresh_background() {
    if let Some(service) = SERVICE.get() {
        service.refresh_background();
    }
}

/// A pane is about to show the terminal `terminal` of `account` that nobody did: the ledger
/// forgets the pane it still names for it (one that is gone — a crash left it — would make the
/// new pane's request be refused as "shown by another pane"). The terminal itself goes on.
pub(crate) fn claim(account: &str, terminal: &SessionId) {
    ledger().gone(account, terminal);
}

/// The user closed the pane: the terminal it shows ends on the server. Called
/// **before** the pane's program is signalled (the service reads the pane from
/// the holder, which the signal ends); a pane that shows nothing is nothing to
/// do. A quit, a crash and an update do not say it — not even through the windows
/// AppKit closes after `applicationWillTerminate:`, which `windowWillClose:` knows
/// are the quit's ([`crate::app::AppDelegate::is_terminating`]).
pub(crate) fn end(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.end(pane);
    }
}

/// bateri was taken off the server of `account` (Shell ▸ Remove bateri from “{host}”): the
/// service lets go of the account and everything that waited on it.
fn removed(account: &str) {
    if let Some(service) = SERVICE.get() {
        service.removed(account);
    }
}

/// The user closed the pane and chose *Leave Running*: the terminal it shows is not ended, and
/// the ledger lets go of it — no quit and no launch after a crash ends what the user left
/// running. Called, like [`end`], **before** the pane's program is signalled.
pub(crate) fn leave(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.leave(pane);
    }
}

/// The user ended a terminal that no pane shows (the server's card, after its question): it
/// is hung up on the server and killed after the grace if it is still there. It is not a pane's
/// terminal, so the ledger has no pane to forget — the request is the ledger's own.
pub(crate) fn end_terminal(account: &str, terminal: &SessionId) {
    if let Some(service) = SERVICE.get() {
        service.end_terminal(account, terminal);
    }
}

/// Every terminal the server of `account` has as it says now, with who opened each
/// ([`Service::survey`]): `done` runs on the service's thread and must only hand the answer on.
/// No service, no answer: it runs at once with nothing.
pub(crate) fn survey(account: &str, done: impl FnOnce(Survey) + Send + 'static) {
    match SERVICE.get() {
        Some(service) => service.survey(account, done),
        None => done(Survey::default()),
    }
}

/// The screen of a terminal of `account` that no pane shows, as the server builds it
/// ([`Service::picture`]): `done` runs on the service's thread and must only hand the answer on.
/// No service, no answer: it runs at once with nothing.
pub(crate) fn picture(
    account: &str,
    terminal: &SessionId,
    done: impl FnOnce(Option<Screen>) + Send + 'static,
) {
    match SERVICE.get() {
        Some(service) => service.picture(account, terminal, done),
        None => done(None),
    }
}

/// ⏎ in a pane that waits for its connection: the account of the terminal it
/// shows dials now instead of waiting out its pause.
pub(crate) fn retry(pane: &PaneUuid) {
    if let Some(service) = SERVICE.get() {
        service.retry(pane);
    }
}

/// The user logged in for `account` (its master connection is up): every
/// terminal on the server comes back.
pub(crate) fn retry_account(account: &str) {
    if let Some(service) = SERVICE.get() {
        service.retry_account(account);
    }
}

/// The computer woke up: the accounts waiting for their pause dial now, and the
/// ones that look connected are asked whether they are.
pub(crate) fn wake() {
    if let Some(service) = SERVICE.get() {
        service.wake();
    }
}

/// The accounts a login sheet is open for, and the pane whose sheet it is: one
/// sheet per account, whichever of its panes' ⏎ asked for it. The sheet logs in
/// for the server's every terminal, so a second sheet for the same account
/// would ask the same question twice.
static LOGINS: Mutex<Option<HashMap<String, PaneUuid>>> = Mutex::new(None);

/// `pane` wants the login sheet of `account`.
fn begin_login(account: &str, pane: &PaneUuid) -> Login {
    let mut logins = LOGINS.lock().unwrap_or_else(|e| e.into_inner());
    match logins
        .get_or_insert_with(HashMap::new)
        .entry(account.to_owned())
    {
        std::collections::hash_map::Entry::Occupied(open) => Login::Raise(open.get().clone()),
        std::collections::hash_map::Entry::Vacant(free) => {
            free.insert(pane.clone());
            Login::Open
        }
    }
}

/// The account's login ended (logged in, cancelled, failed): the next ⏎ opens
/// a sheet again.
fn end_login(account: &str) {
    let mut logins = LOGINS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(logins) = logins.as_mut() {
        logins.remove(account);
    }
}

/// The pane's view of the login arbitration ([`KeptLogin`]).
pub(crate) struct Gate;

impl KeptLogin for Gate {
    fn begin(&self, account: &str, pane: &PaneUuid) -> Login {
        begin_login(account, pane)
    }

    fn end(&self, account: &str) {
        end_login(account);
    }

    fn done(&self, account: &str) {
        retry_account(account);
    }

    fn raise(&self, pane: &PaneUuid) -> bool {
        MainThreadMarker::new()
            .and_then(delegate)
            .is_some_and(|delegate| delegate.raise_pane(pane))
    }
}

impl Removals for Gate {
    fn removing(&self, account: &str) {
        if let Some(service) = SERVICE.get() {
            service.removing(account);
        }
    }

    fn removal_failed(&self, account: &str) {
        if let Some(service) = SERVICE.get() {
            service.removal_failed(account);
        }
    }

    fn account_removed(&self, account: &str) {
        removed(account);
    }
}

/// The bridge of the terminal `pane` shows went or came back: the pane on the
/// main queue, where the panes are. A pane that is gone has nothing to show.
fn link_changed(pane: &PaneUuid, link: PaneLink) {
    let pane = pane.clone();
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        if let Some(pane) = delegate(mtm).and_then(|delegate| delegate.pane_with_uuid(&pane)) {
            pane.set_connection(link);
        }
    });
}

/// The first connection's row of the pane `pane` is as `setup` says: on the main queue, where
/// the panes are. A question the pane cannot put up (it is gone, or has no dock to show a row
/// in) is answered at once as not shown — nothing is asked and nothing is kept, and the
/// connection is the plain `ssh`.
fn setup_changed(pane: &PaneUuid, host: &str, setup: Setup) {
    let (uuid, host) = (pane.clone(), host.to_owned());
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        let found = delegate(mtm).and_then(|delegate| delegate.pane_with_uuid(&uuid));
        let shown = found
            .as_ref()
            .is_some_and(|pane| pane.set_setup(&host, setup));
        if !shown && setup == Setup::Asking {
            answer_setup(&uuid, Answer::Unshown);
        }
    });
}

/// The person answered the first connection's row of the pane `pane`, or the row could not be
/// asked in: the service goes on with it.
pub(crate) fn answer_setup(pane: &PaneUuid, answer: Answer) {
    if let Some(service) = SERVICE.get() {
        service.answer_setup(pane, answer);
    }
}

/// What a server keeps in the background is not what it was: the application on the main
/// queue, where the palette is, lists it afresh.
fn background_changed(_account: &str) {
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        if let Some(app) = delegate(mtm) {
            app.background_changed();
        }
    });
}

/// What the cache knows of a server's terminals is not what it was: the readers of the event stream
/// are told what moved, on the main queue where the windows are.
fn known_changed(_account: &str) {
    DispatchQueue::main().exec_async(crate::agent::scene_moved);
}

/// The folder of a server's account is made ([`Backend::stage_ready`]): on the main queue, the
/// panes that show a terminal of the account offer it to their programs. The step that makes it
/// ends after the pane's remote edge has run, as often as not — the pane asked for the folder
/// when the terminal appeared, and it was not there — and nothing else would ask again.
fn stage_ready(account: &str) {
    let account = account.to_owned();
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        if let Some(app) = delegate(mtm) {
            app.stage_ready(&account);
        }
    });
}

/// The pane shows a terminal a server keeps from now on, or no longer: the
/// pane on the main queue asks its remote edge again ([`TerminalPane::remote_edge`]).
/// The probe that finds the pane's `ssh-hold` in the process table and the holder
/// that connects to the service race, and what bateri does on a server for a
/// pane starts only when both are in ([`TerminalPane::server_target`]) — the
/// one that comes second has to open the gate, or the load indicator and the
/// connection's login probe of that session would never start. A terminal that
/// goes (the holder was refused after it was admitted and the pane runs the
/// plain `ssh`, whose process-table target is the same) closes it: the work that
/// was started for the pane is taken down at the same edge.
fn terminal_changed(pane: &PaneUuid) {
    let pane = pane.clone();
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        let Some(app) = delegate(mtm) else {
            return;
        };
        if let Some(found) = app.pane_with_uuid(&pane) {
            found.remote_edge();
        }
        // The terminal a pane shows is part of the layout (session restore asks for it again by
        // name): the copy on disk is written again, or a crash before the next edge would
        // bring the pane back without it.
        app.layout_changed();
        // A terminal some pane was waiting to stand beside may have a pane now.
        crate::agent::terminal_shown(&pane);
    });
}

/// The program in front of the terminal a pane shows is another one as far as the tab's icon
/// tells: the pane's tab reads its kind again. Nothing is asked of the server — its word is what
/// changed.
fn program_changed(pane: &PaneUuid) {
    let pane = pane.clone();
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        if let Some(pane) = delegate(mtm).and_then(|delegate| delegate.pane_with_uuid(&pane)) {
            pane.server_program_changed();
        }
    });
}

/// The relay of the terminal a pane shows kept records of the program's status when the pane began
/// to show it: the pane's session takes them if it has read no report of its own, and the tab and
/// the side column read the ring and the line the program's last word made. Nothing is asked of
/// the server.
fn records_kept(pane: &PaneUuid, records: &[StatusRecord], now: u64) {
    let pane = pane.clone();
    let records = records.to_vec();
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        if let Some(pane) = delegate(mtm).and_then(|delegate| delegate.pane_with_uuid(&pane)) {
            pane.seed_program_status(&records, now);
        }
    });
}

/// How long a folder waits for the `ssh` it is for.
const START_WAIT: Duration = Duration::from_secs(30);

/// The folders new panes ask their first terminal to start in: a pane opened
/// from a pane that shows a terminal on a server (⌘T, ⌘D) has the same terminal
/// as its first program and what it asks for starts where the source was. Kept
/// here and not in the pane's environment because the one who asks (`ssh-hold`)
/// has no way to be told; asked of by the pane, once, within [`START_WAIT`] — a
/// later `ssh` typed in the same pane is not the one it was for.
#[derive(Default)]
struct Starts(Vec<(u64, String, Instant)>);

impl Starts {
    fn note(&mut self, pane: u64, directory: String, now: Instant) {
        self.0.retain(|(owner, _, at)| {
            *owner != pane && now.saturating_duration_since(*at) < START_WAIT
        });
        self.0.push((pane, directory, now));
    }

    fn take(&mut self, pane: u64, now: Instant) -> Option<String> {
        self.0
            .retain(|(_, _, at)| now.saturating_duration_since(*at) < START_WAIT);
        let at = self.0.iter().position(|(owner, ..)| *owner == pane)?;
        Some(self.0.remove(at).1)
    }
}

static STARTS: Mutex<Starts> = Mutex::new(Starts(Vec::new()));

/// The new pane `pane`'s first terminal starts in `directory` on the server.
pub(crate) fn expect_directory(pane: u64, directory: String) {
    let mut starts = STARTS.lock().unwrap_or_else(|e| e.into_inner());
    starts.note(pane, directory, Instant::now());
}

/// The folder the pane's first terminal starts in, once.
pub(crate) fn take_directory(pane: u64) -> Option<String> {
    let mut starts = STARTS.lock().unwrap_or_else(|e| e.into_inner());
    starts.take(pane, Instant::now())
}

/// Whether the terminals of this Mac this launch shows again are read from their past
/// ([`without_past`]).
static PAST: AtomicBool = AtomicBool::new(true);

/// The launch before this one did not settle: the terminals of this Mac it shows again come back
/// with a picture of their screen and without their past, which kablo then forgets
/// ([`bt_shell_common::kablo::service::Backend::shows_past`]). Said before the first pane asks
/// for its terminal; read as each one does.
pub(crate) fn without_past() {
    PAST.store(false, Ordering::Release);
}

/// Whether the service is on its way, so that a pane that wants a terminal of this Mac knows
/// whether to wait for it: it is started on a thread of its own, beside the sweep of the sockets
/// a dead bateri left, and the first window does not wait for either.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Readiness {
    /// Nothing started it, and nothing will (a timed run, a process with no home).
    Never,
    /// [`expect_service`] said so and [`service_over`] has not.
    Coming,
    /// The service is up or will not be.
    Over,
}

static READY: (Mutex<Readiness>, Condvar) = (Mutex::new(Readiness::Never), Condvar::new());

/// How long [`when_local`] waits for the service to come up: it is a socket and a few threads,
/// so this is a bound for a machine that does not answer, not a time anyone waits. A pane does not
/// wait for it at all ([`open_local`]).
const SERVICE_WAIT: Duration = Duration::from_secs(5);

/// The requests of panes that were born while the service was on its way: answered by
/// [`service_over`], in the order they were made. Taken and pushed with [`READY`] held.
static QUEUED: Mutex<Vec<LocalAsk>> = Mutex::new(Vec::new());

/// The service is about to be started on a thread ([`serve`]): said **before** the thread, on the thread that
/// goes on to open the first window, so that the window's pane finds it coming.
pub(crate) fn expect_service() {
    *READY.0.lock().unwrap_or_else(|e| e.into_inner()) = Readiness::Coming;
}

/// What was started by [`expect_service`] is over, whatever became of it: whoever waits for the
/// service knows now, and the panes that were born meanwhile are handed to it — or, if it did not
/// come up, refused with that reason (an ordinary shell and a word of it, [`LocalAsk::refuse`]).
pub(crate) fn service_over() {
    let queued = {
        let mut state = READY.0.lock().unwrap_or_else(|e| e.into_inner());
        *state = Readiness::Over;
        std::mem::take(&mut *QUEUED.lock().unwrap_or_else(|e| e.into_inner()))
    };
    READY.1.notify_all();
    for ask in queued {
        match SERVICE.get() {
            Some(service) => service.submit_local(ask),
            None => ask.refuse("the service that makes the terminals of this Mac did not start"),
        }
    }
}

/// The service, once it is up; waits for it if it is coming, and `None` if it will not be.
fn service() -> Option<&'static Service> {
    let state = READY.0.lock().unwrap_or_else(|e| e.into_inner());
    drop(
        READY
            .1
            .wait_timeout_while(state, SERVICE_WAIT, |state| *state == Readiness::Coming)
            .unwrap_or_else(|e| e.into_inner()),
    );
    SERVICE.get()
}

/// The terminal of this Mac the pane `pane` is to show, as the stream its session reads and
/// writes: kablo's terminal, started with what the pane would have started its shell with
/// ([`bt_core::SessionOptions::child_launch`]) and `history` rows of scrollback. **Nothing waits**:
/// the stream is the pane's at once and the terminal comes to it when it does — the service is
/// asked for it (or, while the service is on its way, the request is queued for it, and refused
/// with a reason if the service does not come up). `None` where no terminal is expected (a build
/// without the package, a timed run, a process with no home: [`Readiness::Never`]): the pane is an
/// ordinary one, silently. A pane that is refused its terminal later has an ordinary shell of
/// this process behind its stream, and says so ([`LocalAsk::refuse`]). `program` is a terminal
/// whose child is a program started in a shell's place: it asks the moment it starts, so its
/// questions are kept for the pane, which attaches a moment later
/// ([`bt_shell_common::open_with::CLIENT_WAIT_MS`]), and it is a program somebody asked for
/// ([`bt_shell_common::open_with::ask_for_program`]). `goes_with_it`: the pane goes when its
/// terminal does, and a terminal it was to show that is gone ends it instead of being made again
/// ([`LocalAsk::goes_with_its_terminal`]).
pub(crate) fn open_local(
    pane: &PaneUuid,
    launch: &bt_core::ChildLaunch,
    history: u32,
    program: bool,
    goes_with_it: bool,
) -> Option<bt_core::Stream> {
    let state = READY.0.lock().unwrap_or_else(|e| e.into_inner());
    let service = SERVICE.get();
    if service.is_none() && *state == Readiness::Never {
        return None;
    }
    let (mut spec, size) = local::new_session(launch, history);
    if program {
        bt_shell_common::open_with::ask_for_program(&mut spec);
    }
    // A terminal the ledger has for the pane is shown again, and its stream starts with its past.
    let shown_again = ledger().local_terminal_of(pane).is_some();
    let (stream, mut ask) = match LocalAsk::new(pane, spec, size, launch.clone(), shown_again) {
        Ok(made) => made,
        Err(error) => {
            eprintln!(
                "bateri: the pane {} is an ordinary one: no stream for its terminal: {error}",
                pane.as_str()
            );
            return None;
        }
    };
    if goes_with_it {
        ask.goes_with_its_terminal();
    }
    match (service, *state) {
        (Some(service), _) => {
            drop(state);
            service.submit_local(ask);
        }
        (None, Readiness::Coming) => {
            QUEUED.lock().unwrap_or_else(|e| e.into_inner()).push(ask);
            drop(state);
        }
        (None, _) => {
            drop(state);
            ask.refuse("the service that makes the terminals of this Mac did not start");
        }
    }
    Some(stream)
}

/// Starts the service in `dir`, the instance's directory. Silent when it cannot
/// (no home, a path too long for a socket): the holders then find nobody and run
/// the plain `ssh`.
pub(crate) fn serve(
    dir: &std::path::Path,
    bases: Vec<std::path::PathBuf>,
    masters: Option<Arc<ssh_route::Masters>>,
) {
    let Some(home) = child::home() else {
        return;
    };
    let root = settings::profile_root(&home, crate::profile().as_deref());
    let settings_of = {
        let root = root.clone();
        move || settings::load(&root).at_launch().0
    };
    let history = {
        let settings_of = settings_of.clone();
        move || u32::try_from(settings_of().scrollback).ok()
    };
    let masters_kept = masters.is_some();
    let backend = SshBackend {
        filed: Default::default(),
        streams: Default::default(),
        ssh: "ssh".to_owned(),
        bases,
        state_path: crate::remote_hosts_path(&home),
        bundle: bundle(),
        // The same package serves this Mac's own account: its place is below the real home.
        home: Some(home.clone()),
        settings: Box::new(settings_of),
        setup: Box::new(setup_changed),
        panes: Box::new(pane_of),
        runner: Box::new(ssh_route::SystemSsh),
        name: computer_name(),
        history: Box::new(history),
        past: Box::new(|| PAST.load(Ordering::Acquire)),
        masters,
        linked: Box::new(link_changed),
        changed: Box::new(terminal_changed),
        program: Box::new(program_changed),
        kept: Box::new(records_kept),
        listed: Box::new(background_changed),
        watched: Box::new(known_changed),
        staged: Box::new(stage_ready),
        mail: Some(Box::new(crate::agent::letter)),
        notes: Some(Box::new(crate::agent::notes)),
        // A run that keeps no masters (the timed one) keeps the person's folder out of it.
        watches: masters_kept.then(crate::apps_watches),
    };
    if let Ok(service) = Service::start(dir, Arc::new(backend), ledger()) {
        let _ = SERVICE.set(service);
    }
}

/// kablo's binaries in the package, beside the executable's `Resources`.
fn bundle() -> Option<Bundle> {
    let exe = std::env::current_exe().ok()?;
    let contents = exe.parent()?.parent()?;
    Bundle::open(&contents.join("Resources/kablo")).ok()
}

/// What this computer calls itself, as the servers list who is attached to a terminal and as the
/// other Mac's pane says where its terminal went (`Opened on proAlfred`): the name its owner gave
/// it in System Settings, else the first label of its host name (`MacBookPro.lan` is `MacBookPro`).
fn computer_name() -> Option<String> {
    // `localizedName` is the computer's name and asks no network; the class is deprecated for
    // resolving names, which is not what it is used for here. The crate's default features
    // include it, so no flag opens and the lock does not move.
    #[allow(deprecated)]
    let given = objc2_foundation::NSHost::currentHost()
        .localizedName()
        .map(|name| name.to_string());
    given
        .filter(|name| !name.trim().is_empty())
        .or_else(host_label)
}

/// The first label of the host name the system gives the process.
fn host_label() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is ours and its size goes to the call as is.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|&b| b == 0)?;
    first_label(&String::from_utf8_lossy(&buffer[..end]))
}

/// `MacBookPro.lan` and `MacBookPro.local` are `MacBookPro`; nothing is no name.
fn first_label(host: &str) -> Option<String> {
    let label = host.split('.').next().unwrap_or_default();
    (!label.is_empty()).then(|| label.to_owned())
}

/// The pane a process is in: one hop to the main queue, where the panes are. The answer is waited
/// for as long as the main thread takes to give it — the service asks on a thread of its own, and
/// a busy main thread (a launch building its windows, panes reading their terminals' past) is no
/// answer: a pipe told "no pane" ends and leaves its pane with the shell behind it. An answer that
/// cannot be had (no application) is "not known yet", never "nowhere".
fn pane_of(peer: &Peer) -> PaneFound {
    let pid = peer.pid;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        // audit: a block running on the main queue is on the main thread by definition.
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
        let _ = sender.send(
            delegate(mtm).map_or(PaneFound::Coming, |delegate| delegate.pane_of_process(pid)),
        );
    });
    receiver.recv().unwrap_or(PaneFound::Coming)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_is_named_by_its_owner_and_a_host_name_gives_its_first_label() {
        assert_eq!(first_label("MacBookPro.lan").as_deref(), Some("MacBookPro"));
        assert_eq!(first_label("iMac.local").as_deref(), Some("iMac"));
        assert_eq!(first_label("iMac").as_deref(), Some("iMac"));
        assert_eq!(first_label(""), None);
        assert_eq!(first_label(".lan"), None);
        // This computer has a name (the test is on the Mac that has one).
        let name = computer_name().expect("a name");
        assert!(
            !name.trim().is_empty() && !name.chars().any(char::is_control),
            "{name:?}"
        );
    }

    /// What a pane is given for its terminal in the three states a launch is in: no kablo is
    /// expected (it is an ordinary pane at once, and says nothing), the service is on its way (the
    /// pane has its stream at once and nothing waits), and the service did not come (the pane is
    /// refused with a reason, and has an ordinary shell). The state is the process's: one test.
    #[test]
    fn a_pane_has_its_stream_at_once_and_is_refused_only_for_a_service_that_does_not_come() {
        let launch = bt_core::ChildLaunch {
            argv: vec!["/bin/sh".to_owned()],
            env: Vec::new(),
            cwd: None,
            size: bt_core::PtySize {
                cols: 80,
                rows: 24,
                cell_width: 8,
                cell_height: 16,
            },
        };
        let pane = PaneUuid::parse("5A1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0").expect("a pane");
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(
            SERVICE.get().is_none(),
            "no test of this binary starts the service"
        );

        // No kablo is expected: an ordinary pane, with no stream, line or mark.
        assert!(open_local(&pane, &launch, 1000, false, false).is_none());

        // The service is on its way: the stream is the pane's at once, and what asked is queued.
        expect_service();
        let began = Instant::now();
        let stream = open_local(&pane, &launch, 1000, false, false).expect("a stream at once");
        assert!(began.elapsed() < Duration::from_secs(1), "nothing waited");
        assert!(stream.pid.get().is_none() && !stream.status.is_ordinary());
        assert_eq!(QUEUED.lock().expect("lock").len(), 1);

        // It never rises: the queued pane is refused with a reason, and so is the next.
        service_over();
        until("the shell", &|| stream.pid.get().is_some());
        assert!(stream.status.is_ordinary());
        assert!(QUEUED.lock().expect("lock").is_empty());
        let next = open_local(&pane, &launch, 1000, false, false).expect("a stream");
        until("its shell", &|| next.pid.get().is_some());
        assert!(next.status.is_ordinary());

        *READY.0.lock().expect("lock") = Readiness::Never;
    }

    #[test]
    fn a_start_folder_is_taken_once_by_the_pane_it_is_for() {
        let now = Instant::now();
        let mut starts = Starts::default();
        starts.note(7, "/srv/app".into(), now);
        starts.note(8, "/var/log".into(), now);
        assert_eq!(starts.take(9, now), None, "another pane's");
        assert_eq!(starts.take(7, now).as_deref(), Some("/srv/app"));
        assert_eq!(starts.take(7, now), None, "once");
        assert_eq!(starts.take(8, now).as_deref(), Some("/var/log"));
    }

    #[test]
    fn one_login_sheet_is_open_per_account_and_the_next_enter_raises_it() {
        let first = PaneUuid::parse("0f3c1a52-7d0e-4c1b-9b57-2f7a8c4d6e10").expect("a uuid");
        let second = PaneUuid::parse("5a7e9c40-1b2d-4e3f-8a6b-0c9d1e2f3a4b").expect("a uuid");
        assert_eq!(begin_login("test-one@rasp:22", &first), Login::Open);
        // The same account from another pane: the sheet that is open.
        assert_eq!(
            begin_login("test-one@rasp:22", &second),
            Login::Raise(first.clone())
        );
        // Another account (`ssh root@rasp`) is its own login.
        assert_eq!(begin_login("test-root@rasp:22", &second), Login::Open);
        // Cancelled or done: ⏎ opens it again, on whichever pane.
        end_login("test-one@rasp:22");
        assert_eq!(begin_login("test-one@rasp:22", &second), Login::Open);
        end_login("test-one@rasp:22");
        end_login("test-root@rasp:22");
    }

    #[test]
    fn a_start_folder_that_waited_too_long_is_not_for_the_next_ssh() {
        let now = Instant::now();
        let mut starts = Starts::default();
        starts.note(7, "/srv/app".into(), now);
        assert_eq!(starts.take(7, now + START_WAIT), None);
        // A newer note for the pane replaces the older.
        starts.note(7, "/a".into(), now);
        starts.note(7, "/b".into(), now);
        assert_eq!(starts.take(7, now).as_deref(), Some("/b"));
        assert_eq!(starts.take(7, now), None);
    }
}
