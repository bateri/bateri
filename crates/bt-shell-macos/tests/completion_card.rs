//! The completion list end to end: a zsh with bateri's integration in a pane, keys sent through
//! the window as AppKit delivers them, and what the shell runs in the end. What only a real
//! window and a real shell show is here — that the card opens by the line and takes the keyboard,
//! that every way out of it leaves the line as it says, that the keyboard is the terminal's
//! again; the list's own rules are sampled without a window (`bt_shell_common::complete`).
//!
//! The window is on screen for as long as this runs: the card opens when the frame that shows
//! the line is drawn. It takes no key and no focus from the person's applications. Heavy: it runs
//! with `BT_HEAVY`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bt_core::{Settings, Theme};
use bt_shell_macos::embed::{self, Cover, Host, Identity, Source, TerminalPane};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBitmapImageFileType,
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSTextField, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSDictionary, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

struct Quiet;

impl Host for Quiet {
    fn title_changed(&self, _pane: u64) {}
    fn shell_exited(&self, _pane: u64) {}
    fn focused(&self, _pane: u64) {}
    fn uploads_changed(&self, _pane: u64) {}
    fn activity_changed(&self, _pane: u64) {}
    fn notify(&self, _pane: u64, _title: &str, _body: &str) {}
    fn post_notices(&self, _pane: u64, _source: Source, _messages: Vec<String>) {}
    fn questions_changed(&self, _pane: u64) {}
    fn program_notification(&self, _pane: u64, _title: Option<&str>, _body: &str) {}
    fn cover(&self, _pane: &TerminalPane) -> Option<Rc<dyn Cover>> {
        None
    }
}

define_class!(
    // SAFETY: NSWindow is designed for subclassing; the class has no ivar and no `Drop`.
    //
    // The list opens in the pane the person types in, and that is one in the key window. This
    // window says it is one and cannot become it: the person's keyboard stays where it is.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "CompletionTestWindow"]
    struct KeyWindow;

    unsafe impl NSObjectProtocol for KeyWindow {}

    impl KeyWindow {
        #[unsafe(method(isKeyWindow))]
        fn is_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            false
        }
    }
);

const PANE: u64 = 61;
const TAB: (&str, u16) = ("\t", 48);
const ENTER: (&str, u16) = ("\r", 36);
const ESC: (&str, u16) = ("\u{1b}", 53);
const ERASE: (&str, u16) = ("\u{7f}", 51);
const DOWN: (&str, u16) = ("\u{f701}", 125);

/// The pane, its window and the test's folder.
struct Bench {
    app: Retained<NSApplication>,
    window: Retained<KeyWindow>,
    pane: Retained<TerminalPane>,
    home: PathBuf,
    shots: Option<PathBuf>,
}

impl Bench {
    /// Runs the loop for `secs`, handing events out as the application's own loop does. A key is
    /// handed to the window here, a shortcut first: AppKit gives keys to the key window alone,
    /// and an application that is not in front has none.
    fn spin(&self, secs: f64) {
        let until = NSDate::dateWithTimeIntervalSinceNow(secs);
        // SAFETY: a Foundation constant, alive for the process.
        let mode = unsafe { NSDefaultRunLoopMode };
        while let Some(event) = self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            mode,
            true,
        ) {
            if event.r#type() != NSEventType::KeyDown {
                self.app.sendEvent(&event);
            } else if !self.window.performKeyEquivalent(&event) {
                self.window.sendEvent(&event);
            }
        }
        // Keys the person types elsewhere would come here.
        assert!(!self.app.isActive(), "the test took the person's keyboard");
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "waited for {what}; the terminal shows:\n{}",
                self.screen()
            );
            self.spin(0.02);
        }
    }

    fn screen(&self) -> String {
        let session = self.pane.session().expect("a started pane has a session");
        session.select_all();
        session.selection_text().unwrap_or_default()
    }

    fn event(&self, letters: &str, plain: &str, code: u16, flags: NSEventModifierFlags) {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            flags,
            0.0,
            self.window.windowNumber(),
            None,
            &NSString::from_str(letters),
            &NSString::from_str(plain),
            false,
            code,
        )
        .expect("a key event");
        self.app.postEvent_atStart(&event, false);
        self.spin(0.03);
    }

    fn key(&self, (letters, code): (&str, u16)) {
        self.event(letters, letters, code, NSEventModifierFlags::empty());
    }

    /// Letters whose key code nothing reads.
    fn letters(&self, text: &str) {
        for letter in text.chars() {
            let letter = letter.to_string();
            self.event(&letter, &letter, 0, NSEventModifierFlags::empty());
        }
    }

    fn control(&self, letter: char, code: u16) {
        let byte = char::from(letter as u8 & 0x1f).to_string();
        self.event(
            &byte,
            &letter.to_string(),
            code,
            NSEventModifierFlags::Control,
        );
    }

    fn card(&self) -> Option<Retained<NSView>> {
        self.pane
            .subviews()
            .iter()
            .find(|view| view.class().name().to_bytes() == b"BateriCompletionCard")
    }

    fn filter(&self) -> Option<Retained<NSTextField>> {
        self.card()?
            .subviews()
            .iter()
            .find_map(|view| view.downcast::<NSTextField>().ok())
    }

    /// Types `line` and Tab, and waits for the card with the keyboard in its filter.
    fn list(&self, line: &str) {
        self.until("the terminal to have the keyboard", || {
            self.card().is_none() && self.pane.focus()
        });
        self.letters(line);
        self.key(TAB);
        self.until("the card to take the keyboard", || {
            self.filter()
                .is_some_and(|field| field.currentEditor().is_some())
        });
    }

    fn gone(&self) {
        self.until("the card to go", || self.card().is_none());
    }

    /// Runs the line and gives back what `tell` was called with.
    fn said(&self) -> String {
        let said = self.home.join("said");
        self.key(ENTER);
        self.until("the line to run", || said.exists());
        self.spin(0.05);
        let text = std::fs::read_to_string(&said).expect("what was said");
        std::fs::remove_file(&said).expect("said again");
        text.trim_end_matches('\n').to_owned()
    }

    /// The pane as it is, for a person to look at.
    fn shot(&self, name: &str) {
        let Some(dir) = &self.shots else {
            return;
        };
        self.spin(0.25);
        let Some(card) = self.card() else {
            return;
        };
        let bounds = card.bounds();
        let picture = card
            .bitmapImageRepForCachingDisplayInRect(bounds)
            .expect("a picture");
        card.cacheDisplayInRect_toBitmapImageRep(bounds, &picture);
        // SAFETY: no property is given.
        let png = unsafe {
            picture.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .expect("a PNG");
        std::fs::create_dir_all(dir).expect("the pictures' folder");
        std::fs::write(dir.join(format!("{name}.png")), png.to_vec()).expect("the picture");
    }
}

fn prepare(home: &Path) {
    let zdot = home.join("zdot");
    let files = home.join("files");
    std::fs::create_dir_all(&zdot).expect("the shell's folder");
    for name in ["src", "assets", "docs"] {
        std::fs::create_dir_all(files.join(name)).expect("a folder");
    }
    for name in [
        "alpha.txt",
        "beta.txt",
        "gamma.txt",
        "gimel.txt",
        "README.md",
        "a-long-name-that-the-card-has-no-room-for-because-it-goes-on-and-on-and-on-to-its-end.toml",
    ] {
        std::fs::write(files.join(name), "").expect("a file");
    }
    // `tell` leaves its arguments where the test reads them, whole when they are there. The paths
    // are the test's own: the shell's `HOME` is the person's, whatever this process was given.
    let home = home.display();
    std::fs::write(
        zdot.join(".zshrc"),
        format!(
            "PS1='%% '\n\
             HISTFILE=\n\
             autoload -Uz compinit; compinit -u -d '{home}/zcompdump'\n\
             tell() {{ print -r -- \"$*\" > '{home}/said.new' && mv -f '{home}/said.new' '{home}/said' }}\n\
             cd '{home}/files'\n\
             : > '{home}/ready'\n"
        ),
    )
    .expect("the shell's file");
}

fn main() {
    if std::env::var_os("BT_HEAVY").is_none() {
        println!("completion_card: SKIPPED (heavy: BT_HEAVY is not set)");
        return;
    }
    let aqua = Command::new("launchctl")
        .arg("managername")
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "Aqua");
    if !aqua {
        println!("completion_card: SKIPPED (no window server session)");
        return;
    }
    let home = std::env::temp_dir().join(format!("bt-completion-{}", std::process::id()));
    prepare(&home);
    // SAFETY: the process has one thread yet.
    unsafe {
        std::env::set_var("ZDOTDIR", home.join("zdot"));
        std::env::set_var("SHELL", "/bin/zsh");
    }
    let mtm = MainThreadMarker::new().expect("a harness-less test runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(720.0, 460.0));
    // SAFETY: the superclass's designated initializer; with `defer` false the window exists at
    // once, and it is not released on close (below), the `Retained` here is its owner.
    let window: Retained<KeyWindow> = unsafe {
        msg_send![
            super(KeyWindow::alloc(mtm).set_ivars(())),
            initWithContentRect: frame,
            styleMask: NSWindowStyleMask::Borderless,
            backing: NSBackingStoreType::Buffered,
            defer: false
        ]
    };
    // SAFETY: only changes who owns the window; the `Retained` above does.
    unsafe { window.setReleasedWhenClosed(false) };
    let identity = Rc::new(Identity {
        app_name: "completion-test".to_owned(),
        helper: None,
        zsh_wrapper_dir: bt_shell_common::child::zsh_wrapper_dir(),
        fish_wrapper_dir: None,
        bash_wrapper_dir: None,
    });
    let mut config = embed::Config::new(
        mtm,
        PANE,
        Rc::new(Quiet),
        identity,
        Settings::default(),
        Theme::BATERI,
    );
    config.working_directory = Some(home.join("files"));
    let pane = embed::open(mtm, frame, config).expect("the pane opens");
    window
        .contentView()
        .expect("a window has a content view")
        .addSubview(&pane);
    pane.observe_frame();
    // The person's clicks go to what is under it; the test's own are handed to it.
    window.setIgnoresMouseEvents(true);
    window.setLevel(objc2_app_kit::NSFloatingWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.setFrameOrigin(NSPoint::new(40.0, 120.0));
    window.orderFrontRegardless();
    pane.start(mtm).expect("the shell starts");
    pane.set_visibility(true);
    let bench = Bench {
        app,
        window,
        pane,
        home: home.clone(),
        shots: std::env::var_os("BT_COMPLETION_SHOTS").map(PathBuf::from),
    };
    bench.until("the shell to be ready", || home.join("ready").exists());
    bench.spin(0.5);
    if !bench
        .window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
    {
        // No frame is drawn, and the card waits for one.
        println!("completion_card: SKIPPED (the window is covered or the display is asleep)");
        bench.pane.close();
        let _ = std::fs::remove_dir_all(&home);
        return;
    }

    choosing(&bench);
    leaving(&bench);
    around(&bench);

    bench.pane.close();
    bench.window.close();
    let _ = std::fs::remove_dir_all(&home);
    println!("completion_card: ok");
}

/// What is chosen goes on the line, and does not run by itself.
fn choosing(bench: &Bench) {
    bench.list("tell ");
    bench.shot("open");
    let whole = bench.card().expect("the card").frame();
    bench.letters("bet");
    bench.shot("filter");
    let fewer = bench.card().expect("the card").frame();
    assert!(fewer.size.height < whole.size.height, "one row is left");
    assert_eq!(
        fewer.origin.y, whole.origin.y,
        "the filter stays where it is: the card grows from its far end"
    );
    assert_eq!(fewer.size.width, whole.size.width);
    bench.key(ENTER);
    bench.gone();
    assert!(!bench.home.join("said").exists(), "the choice ran the line");
    assert_eq!(bench.said(), "beta.txt");

    // The arrows; Tab chooses as Enter does.
    bench.list("tell g");
    bench.key(DOWN);
    bench.shot("arrows");
    bench.key(TAB);
    bench.gone();
    assert_eq!(bench.said(), "gimel.txt");

    // A press on a row.
    bench.list("tell g");
    let card = bench.card().expect("the card");
    let row = card.convertPoint_toView(NSPoint::new(120.0, 6.0 + 24.0 + 12.0), None);
    for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            row,
            NSEventModifierFlags::empty(),
            0.0,
            bench.window.windowNumber(),
            None,
            0,
            1,
            1.0,
        )
        .expect("a press");
        bench.app.postEvent_atStart(&event, false);
        bench.spin(0.03);
    }
    bench.gone();
    assert_eq!(bench.said(), "gimel.txt");
}

/// What was typed into the filter is never lost.
fn leaving(bench: &Bench) {
    bench.list("tell ");
    bench.letters("xy");
    bench.shot("none");
    bench.key(ESC);
    bench.gone();
    assert_eq!(bench.said(), "xy");

    // A space is typed to the shell, and so is what follows it.
    bench.list("tell ");
    bench.letters("xy ");
    bench.gone();
    bench.letters("z");
    assert_eq!(bench.said(), "xy z");

    // Backspace takes the filter's letters first, then the line's.
    bench.list("tell g");
    bench.letters("a");
    bench.key(ERASE);
    assert!(bench.card().is_some(), "the filter had a letter to lose");
    bench.key(ERASE);
    bench.gone();
    bench.letters("ok");
    assert_eq!(bench.said(), "ok");

    // ⌃W empties the filter and the list stays.
    bench.list("tell ");
    bench.letters("bet");
    bench.control('w', 13);
    let filter = bench.filter().expect("the list is still up");
    assert_eq!(filter.stringValue().to_string(), "");
    bench.key(ESC);
    bench.gone();
    bench.letters("ok");
    assert_eq!(bench.said(), "ok");

    // ⌃C gives the line up, as at the prompt.
    bench.list("tell ");
    bench.letters("al");
    bench.control('c', 8);
    bench.gone();
    bench.spin(0.2);
    bench.letters("tell next");
    assert_eq!(bench.said(), "next");
}

/// The pane changes under an open list.
fn around(bench: &Bench) {
    // Smaller: the card stands by the line in its new place.
    bench.list("tell ");
    let before = bench.card().expect("the card").frame();
    bench.pane.setFrameSize(NSSize::new(420.0, 300.0));
    bench.until("the card to fit the smaller pane", || {
        bench
            .card()
            .is_some_and(|card| card.frame().size.width < before.size.width)
    });
    let card = bench.card().expect("the card").frame();
    let pane = bench.pane.bounds();
    assert!(card.origin.x >= 0.0 && card.origin.y >= 0.0, "{card:?}");
    assert!(
        card.origin.x + card.size.width <= pane.size.width,
        "{card:?}"
    );
    assert!(
        card.origin.y + card.size.height <= pane.size.height,
        "{card:?}"
    );
    bench.shot("narrow");
    bench.key(ESC);
    bench.gone();
    bench.pane.setFrameSize(NSSize::new(720.0, 460.0));
    bench.letters("ok");
    assert_eq!(bench.said(), "ok");

    // The keyboard goes elsewhere: the list goes with the filter on the line.
    bench.list("tell ");
    bench.letters("al");
    assert!(bench.pane.focus());
    bench.gone();
    bench.letters("so");
    assert_eq!(bench.said(), "also");
}
