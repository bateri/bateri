//! A page of the kit in a pane: pencere's drive of it ([`pencere_drive::Page`]), and what only the
//! pane can give it — the host's part of the drive (`pencere-drive`'s README, "What is the drive's
//! and what is the host's").
//!
//! The drive tells the page what the person does, lays its frames out with its editors and its
//! scrolling, and hands back what the page said in the order every host does it
//! ([`pencere_drive::Drained::deliver`]). What is the pane's is here, each part named by the duty it
//! is:
//!
//! - **The draw list in its renderer and theme** — [`PageDrawing`], the page as the link's
//!   [`UiPage`]: the drive's frame turned into the renderer's list ([`super::to_list`]: the theme's
//!   colours, the contrast floor, figures and images as textures).
//! - **Measuring text in its fonts** — [`PaneMeasure`], the renderer as the page's measure, in frames
//!   and between them (the object that measures is the object that draws), and the lines it shaped
//!   kept for the list.
//! - **The program, and the clock** — [`PaneProgram`]: the program's flow (what it can take of what
//!   the page says) and the pane's clock, the frames' own (the base of the link's tick stamps), so
//!   that the page's time between frames and its frames' times are one clock.
//! - **Its keyboard and its input method** — [`PageEditors`]: AppKit's text input comes back into the
//!   pane between any two of its calls, so the pane reaches the page's editors through a handle
//!   that borrows the page for each call alone.
//! - **Its fields and its screen reader** — [`PageHandle::watch_outline`]: the outline a frame says
//!   changed, told after the page is let go of, since the pane moves its fields in that call.
//! - **What a reply asked of a field its own frame brings** — [`PageHandle::watch_held`]: a find bar
//!   opened, filled and given the keyboard in one reply has no field until the frame that lays it out
//!   has been drawn and the outline told, so the drive holds the texts and the keyboard
//!   ([`pencere_drive::Painted::held`]) and the pane takes them right after the outline.
//! - **The time of day, and the keyboard** — [`PaneProgram`]: the person's offset from UTC, which the
//!   sandbox cannot know, and the system's keyboard convention.
//! - **How the terminal draws its cursor and its selection, and what it draws** — [`PaneProgram`]
//!   again, from [`LookSlot`]: told to the page as a record and nothing more (the page decides what
//!   its editors take of it). `Setup` has no caret blink of the host's to give any more.
//!
//! The pane's pasteboard, pointer, menus, browser and the session it speaks through are
//! `bt-shell-macos`'s (its `pencere_drive::Host`); the clock that wakes a page whose pane is not seen
//! is its own too (`Page::wake_unseen`).

use std::cell::{Cell, RefCell, RefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bt_core::Flow;
use bt_gpu::{Renderer, UiContext, UiList, UiPage};
use pencere_drive::{FrameAt, Host, Outline, Page, Painted, Placement, Route, Setup};
use pencere_sandbox::{Assets, ModuleLimits, Program, Script};
use pencere_view::{
    Drawing as Drawn, Font, GesturePhase, Id, Input, Measure, Menu, MenuEntry, Metrics, Mods,
    Phase, Point, Press, Rect, TerminalLook, WallTime,
};

use super::containers::Demo;
use super::look::LookSlot;
use super::{SHAPED_LIMIT, Shaped, Surfaces, Typeset, to_list};

/// What a pane opens a page of the kit with, whatever the page is.
pub struct Opening {
    /// The pane's font family: what the page's `Family::Terminal` is (`None`: the default chain).
    pub terminal: Option<String>,
    /// The points at the top the application keeps for its own strip over the page, which the page
    /// never draws into.
    pub inset: f32,
    /// The flow of the program that opened the page, if one did: what the page says is held to the
    /// room the program has, and what it takes of the program's words lets the program say more. A
    /// page no program opened (a debug build's demo) has none.
    pub flow: Option<Flow>,
    /// The pane's clock, read from any thread: the frames' clock, the base of the link's tick stamps
    /// (`CACurrentMediaTime` on macOS).
    pub clock: fn() -> f64,
    /// What measures and draws the page's text.
    pub renderer: Rc<Renderer>,
    /// How the terminal draws its cursor and its selection, which the page's program reads from
    /// the module's thread (`pencere.terminal_look()`) and the pane changes when the person's
    /// settings or the terminal's font do: the same slot, the pane's own clone of it.
    pub look: LookSlot,
    /// Whether the terminal opens a file the person asks a page for (`pencere.has("open.file")`),
    /// read from the module's thread and changed by the pane as the settings and the installed
    /// programs do: the same slot, the pane's own clone of it.
    pub opens_files: Arc<AtomicBool>,
}

/// The page of a script, held to `limits`, as the link's [`UiPage`], and the handle the pane drives
/// it by: the interpreter of the script's language as the module and `script` as what it runs (its
/// text, its path in its bundle, and the bundle, which is where its images come from too). `wake`
/// is called from the module's thread — and from the images' — when something is put out; it hops
/// to the main thread and has the pane drain the page, **and never lays out or draws itself**: the
/// images' decoder may call it from inside a build. Returns at once: the script is started on its
/// thread.
pub fn script_page(
    script: Script,
    limits: ModuleLimits,
    opening: Opening,
    wake: impl Fn() + Send + Sync + 'static,
) -> (Box<dyn UiPage>, PageHandle) {
    let (setup, drawing) = opening.setup(limits, None);
    drawing.with(Page::script(script, setup, wake))
}

/// The container list of a debug build's demo ([`Demo`]), a page written in Rust run as a module is
/// ([`Page::spawn`]): the same drive, the same answers on the module's thread, as the page a program
/// sends. Otherwise as [`script_page`].
pub fn containers_demo(
    opening: Opening,
    wake: impl Fn() + Send + Sync + 'static,
) -> (Box<dyn UiPage>, PageHandle) {
    let (setup, drawing) = opening.setup(ModuleLimits::default(), None);
    drawing.with(Page::spawn(|| Ok(Demo::new()), setup, wake))
}

impl Opening {
    /// What the drive is given and what the link draws with: the measure and the list share the
    /// lines shaped.
    fn setup(self, limits: ModuleLimits, assets: Option<Arc<dyn Assets>>) -> (Setup, Drawing) {
        let shaped = Rc::new(RefCell::new(Shaped::default()));
        let line = FieldLine::default();
        let measure = PaneMeasure {
            renderer: Rc::clone(&self.renderer),
            terminal: self.terminal.clone(),
            shaped: Rc::clone(&shaped),
            line: line.clone(),
        };
        let again = measure.clone();
        let setup = setup(
            limits,
            self.inset,
            PaneProgram {
                flow: self.flow,
                clock: Arc::new(self.clock),
                look: self.look,
                opens_files: self.opens_files,
            },
            assets,
            Box::new(measure),
        );
        let drawing = Drawing {
            terminal: self.terminal,
            shaped,
            line,
            measure: again,
        };
        (setup, drawing)
    }
}

/// What a page in a pane is given, besides what measures it: what it is held to, its program and
/// clock, its files and its place below the strip. How its boxes
/// scroll is the pane's to say once it is up (`Page::set_scrolling`).
fn setup(
    limits: ModuleLimits,
    inset: f32,
    program: PaneProgram,
    assets: Option<Arc<dyn Assets>>,
    measure: Box<dyn Measure>,
) -> Setup {
    Setup {
        limits,
        program: Arc::new(program),
        assets,
        placement: Placement { inset, zoom: 1.0 },
        measure,
        ..Setup::default()
    }
}

/// What the link draws a page with, besides the page.
struct Drawing {
    terminal: Option<String>,
    shaped: Rc<RefCell<Shaped>>,
    /// What the shell says of its text field's line, which the page's measure reads
    /// ([`PageHandle::field_line`]).
    line: FieldLine,
    /// The page's measure again: what the page is given when the line of a font was said after its
    /// layout ([`PageHandle::lay_out_again`]).
    measure: PaneMeasure,
}

impl Drawing {
    fn with(self, page: Page) -> (Box<dyn UiPage>, PageHandle) {
        let mut handle = PageHandle::new(page, self.line);
        handle.measure = Some(self.measure);
        let drawing = PageDrawing {
            handle: handle.clone(),
            terminal: self.terminal,
            shaped: self.shaped,
        };
        (Box::new(drawing), handle)
    }
}

/// The program a page in a pane speaks to, as far as the page's speed goes, and the pane's clock
/// (`Setup::program`): the flow says whether the program has the room for what the page says, and
/// is told what the page takes of what the program says; a page no program opened has whatever room
/// it wants. The clock is the frames' own, so that what the person does between frames and the
/// frames themselves are on one clock (the drive's rule: a debug build stops on two). Every page has
/// one: without it the kit adds the time that really passed to the last frame's, which is another
/// clock wherever the frames' does not go as the system's does (a test's, which it moves by hand).
struct PaneProgram {
    flow: Option<Flow>,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    look: LookSlot,
    opens_files: Arc<AtomicBool>,
}

impl Program for PaneProgram {
    fn may_say(&self, bytes: usize) -> bool {
        self.flow.as_ref().is_none_or(|flow| flow.may_say(bytes))
    }

    fn taken(&self, bytes: usize) {
        if let Some(flow) = &self.flow {
            flow.taken(bytes);
        }
    }

    fn now(&self) -> Option<f64> {
        Some((self.clock)())
    }

    /// The time of day with the person's offset from UTC as it is now (daylight saving time
    /// included): the sandbox knows no time zone, and a page that shows the time of day shows the
    /// person's.
    fn wall_clock(&self) -> WallTime {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64());
        WallTime {
            seconds,
            utc_offset: local_utc_offset(seconds),
        }
    }

    /// How the terminal draws its cursor and its selection, as the person has set it now (read
    /// from the module's thread, so from the slot the pane changes on the main one).
    fn terminal_look(&self) -> TerminalLook {
        self.look.get()
    }

    /// Whether a file the person asks for is opened: the program they chose for files is on the
    /// machine the page's own program runs on.
    fn opens_files(&self) -> bool {
        self.opens_files.load(Ordering::Relaxed)
    }

    /// What this host draws that not every host does: the soft shadow (`Quad::shadow`), which
    /// the renderer's boxes have ([`bt_gpu::UiQuad::shadow`]). The same every time.
    fn draws(&self) -> Vec<Drawn> {
        vec![Drawn::Shadow]
    }

    /// How long the module's thread has run on a processor: a call that is cut off says how much
    /// of its time it ran and how much it waited (a page's time is the wall clock's).
    fn thread_time(&self) -> Option<Duration> {
        thread_time()
    }

    /// How many pages this process has read from disk: a call that is cut off while the
    /// page's memory came back from swap says so.
    fn pages_read(&self) -> Option<u64> {
        pages_read()
    }

    // `keyboard` is the sandbox's own answer: the system this is built for (a Mac's on macOS, which
    // is the only shell there is; `bt-shell-linux` will be Linux's), `a_pages_keyboard_is_the_systems`.
}

/// The time the calling thread has run on a processor (`CLOCK_THREAD_CPUTIME_ID`); `None` where
/// the system cannot say.
fn thread_time() -> Option<Duration> {
    let mut ran = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes only the `timespec` it is given, which is this function's.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut ran) } != 0 {
        return None;
    }
    Some(Duration::new(
        u64::try_from(ran.tv_sec).ok()?,
        u32::try_from(ran.tv_nsec).ok()?,
    ))
}

/// The pages this process has read from disk since it started (`getrusage`'s major faults: on a
/// Mac its page-ins, the pages of files and of swap); `None` where the system cannot say.
fn pages_read() -> Option<u64> {
    // SAFETY: `rusage` is plain data; all zeroes is a valid value of it.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `getrusage` writes only the `rusage` it is given, which is this function's.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
        return None;
    }
    u64::try_from(usage.ru_majflt).ok()
}

/// How far the person's local time is ahead of UTC at `unix` seconds, in seconds (the system's
/// time zone rules, so daylight saving time is in it); 0 where the system cannot say.
fn local_utc_offset(unix: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    let time = unix.floor() as libc::time_t;
    // SAFETY: `localtime_r` writes only the `tm` it is given, and reads the time it is given and
    // the system's zone rules, which it guards itself. A zeroed `tm` is a valid one to fill.
    let mut broken: libc::tm = unsafe { std::mem::zeroed() };
    let filled = unsafe { libc::localtime_r(&raw const time, &raw mut broken) };
    if filled.is_null() {
        0
    } else {
        i32::try_from(broken.tm_gmtoff).unwrap_or(0)
    }
}

/// The renderer as a page's measure, in frames and between them: it opens and shapes through the
/// renderer and keeps the lines it shaped, which the link's list draws ([`PageDrawing`]) without
/// shaping them again.
#[derive(Clone)]
struct PaneMeasure {
    renderer: Rc<Renderer>,
    terminal: Option<String>,
    shaped: Rc<RefCell<Shaped>>,
    line: FieldLine,
}

/// How one line of the shell's own text field stands, for each font the shell has measured: how
/// tall it is and where its words' baseline is in it. What a text field is drawn with is the shell's
/// (AppKit's cell, in the font the page says), and a page that gives a field `rows` is laid out with
/// that many of the shell's lines, so that the last is not cut by a measure of the renderer's that
/// differs by a little ([`Measure::field_line`]); a row that stands its children on a baseline puts
/// the field's words on its label's by where the shell says they stand in the line
/// ([`Measure::field_baseline`]), and not by where the renderer would put the same words. The line of
/// a font is not in proportion to its size (Monaco's 12.5 points has 16, its 25 has 31), so each font
/// is measured, not scaled from another, and the baseline is the line's own.
///
/// The shell says a font's line where it makes its fields ([`PageHandle::field_line`]), in the
/// **host's points** as [`pencere_drive::Field::font`] says the font: its size, the line and the
/// baseline. The page's measure is asked in the layout's pixels (the font of
/// [`pencere_view::Field::font`]), and turns them with the display's scale, which is the one place
/// the two meet. Both are on the main thread (the measure holds the renderer, which is not `Send`),
/// so the table is no more than a cell. A font the shell has not said is answered `None`, the kit
/// measures its line itself; when the shell says one, the page is laid out again with it.
#[derive(Clone, Default)]
pub struct FieldLine(Rc<RefCell<Lines>>);

/// A font's line as the shell says it, in the host's points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Said {
    /// How tall the line is.
    line: f32,
    /// How far below the top of the line the baseline of its words is; `None` where the shell said
    /// no number that can be one (it is in the line), and the kit works the baseline out itself.
    baseline: Option<f32>,
}

impl Said {
    /// What the shell said as a line, or nothing where `line` is not a height. A `baseline` that is
    /// not in the line is no baseline, and does not take the line with it.
    fn of(line: f32, baseline: f32) -> Option<Self> {
        (line.is_finite() && line > 0.0).then(|| Self {
            line,
            baseline: (baseline.is_finite() && baseline > 0.0 && baseline < line)
                .then_some(baseline),
        })
    }

    /// Whether `other` is the same, to a fraction of a point.
    fn same(&self, other: &Self) -> bool {
        (self.line - other.line).abs() < SAME_SIZE
            && match (self.baseline, other.baseline) {
                (Some(a), Some(b)) => (a - b).abs() < SAME_SIZE,
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Default)]
struct Lines {
    /// The display's pixels to a host point, as the last frame laid the page out; nothing before the
    /// first.
    scale: f32,
    /// A font, its size in host points, and what the shell says of its line, in host points.
    lines: Vec<(Font, Said)>,
    /// A line was said that the layout may not have had when it was made.
    changed: bool,
}

/// How many fonts the table keeps: a box that zooms by the pinch is set in another size every frame,
/// and the oldest line after the page's own (the first, which every field outside the box is set in)
/// makes room for the newest.
const MOST_FONTS: usize = 32;

/// A fraction of a point: what two sizes may differ by and still be the one font, which is what the
/// two ways to a size (the shell's points, the layout's pixels over the scale) come out as.
const SAME_SIZE: f32 = 0.01;

impl Lines {
    fn at(&self, font: &Font) -> Option<usize> {
        self.lines.iter().position(|(known, _)| {
            known.family == font.family
                && known.weight == font.weight
                && known.italic == font.italic
                && (known.size - font.size).abs() < SAME_SIZE
        })
    }
}

impl FieldLine {
    /// Whether the shell has said the line of `font` (its size in the host's points).
    pub fn knows(&self, font: &Font) -> bool {
        self.0.borrow().at(font).is_some()
    }

    /// One line of the shell's field set in `font` (its size in the host's points) is `line` tall,
    /// with the baseline of its words `baseline` below its top, in the host's points. Nothing that is
    /// not a height is taken; a baseline that is not in the line is taken as none said.
    pub fn set(&self, font: &Font, line: f32, baseline: f32) {
        let Some(said) = Said::of(line, baseline) else {
            return;
        };
        if !(font.size.is_finite() && font.size > 0.0) {
            return;
        }
        let mut table = self.0.borrow_mut();
        match table.at(font) {
            Some(at) if table.lines[at].1.same(&said) => {}
            Some(at) => {
                table.lines[at].1 = said;
                table.changed = true;
            }
            None => {
                if table.lines.len() >= MOST_FONTS {
                    table.lines.remove(1);
                }
                table.lines.push((*font, said));
                table.changed = true;
            }
        }
    }

    /// Begins the table again with one font, the page's own, said before the page's first frame or
    /// when the zoom changed (the size of every font changed with it, and the page is laid out at the
    /// new zoom by itself): the page is not laid out again for this. The others are measured as the
    /// shell makes the fields that are set in them.
    pub fn restart(&self, font: &Font, line: f32, baseline: f32) {
        let mut table = self.0.borrow_mut();
        table.lines.clear();
        if font.size.is_finite()
            && font.size > 0.0
            && let Some(said) = Said::of(line, baseline)
        {
            table.lines.push((*font, said));
        }
    }

    /// A frame is laid out at `scale` display pixels to a point.
    fn begin(&self, scale: f64) {
        #[allow(clippy::cast_possible_truncation)]
        let scale = scale as f32;
        let mut table = self.0.borrow_mut();
        if scale.is_finite() && scale > 0.0 {
            table.scale = scale;
        }
    }

    /// Whether a line was said since the page was last laid out with them all (the shell measures a
    /// font as it makes the field, from the outline the frame told, after the frame's layout): the
    /// layout did not have it.
    fn take_changed(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().changed)
    }

    /// What the shell said of the field's `font` (the kit's, in the layout's pixels), in the unit of
    /// the page's measure, or `None` where the shell has not said that font's.
    fn said_in_pixels(&self, font: &Font) -> Option<Said> {
        let table = self.0.borrow();
        if table.scale <= 0.0 {
            return None;
        }
        let host = Font {
            size: font.size / table.scale,
            ..*font
        };
        table.at(&host).map(|at| {
            let said = table.lines[at].1;
            Said {
                line: said.line * table.scale,
                baseline: said.baseline.map(|baseline| baseline * table.scale),
            }
        })
    }

    /// The line in the unit of the page's measure, for the field's `font` (the kit's, in the
    /// layout's pixels), or `None` where the shell has not said that font's.
    fn in_pixels(&self, font: &Font) -> Option<f32> {
        self.said_in_pixels(font).map(|said| said.line)
    }

    /// The baseline of the field's words in its line, in the unit of the page's measure, for the
    /// field's `font` (the kit's, in the layout's pixels), or `None` where the shell has not said
    /// that font's or said no baseline for it.
    fn baseline_in_pixels(&self, font: &Font) -> Option<f32> {
        self.said_in_pixels(font).and_then(|said| said.baseline)
    }
}

impl PaneMeasure {
    fn typeset<T>(&self, run: impl FnOnce(&mut Typeset<'_>) -> T) -> T {
        let mut shaped = self.shaped.borrow_mut();
        run(&mut Typeset {
            renderer: &self.renderer,
            terminal: &self.terminal,
            shaped: &mut shaped,
        })
    }
}

impl Measure for PaneMeasure {
    fn measure(&mut self, font: &Font, text: &str) -> Metrics {
        self.typeset(|typeset| typeset.measure(font, text))
    }

    fn offsets(&mut self, font: &Font, text: &str, at: &[usize]) -> Vec<f32> {
        self.typeset(|typeset| typeset.offsets(font, text, at))
    }

    fn field_line(&mut self, font: &Font) -> Option<f32> {
        self.line.in_pixels(font)
    }

    fn field_baseline(&mut self, font: &Font) -> Option<f32> {
        self.line.baseline_in_pixels(font)
    }
}

/// A page as the link's [`UiPage`]: each frame the link asks for is the drive's
/// ([`Page::frame`]), turned into the renderer's list in the pane's theme.
struct PageDrawing {
    handle: PageHandle,
    terminal: Option<String>,
    shaped: Rc<RefCell<Shaped>>,
}

impl UiPage for PageDrawing {
    fn build(&mut self, cx: &UiContext<'_>) -> UiList {
        // The page's frame is the one place the page's code runs on the display link's own turn:
        // what goes wrong in it (a panic, an Objective-C exception raised under it) is the page's
        // failure and no more ([`PageHandle::guard`]); the frame is an empty one, and the pane
        // takes the page down once nothing of it is on the stack.
        let handle = self.handle.clone();
        handle
            .guard("a frame", || self.build_frame(cx))
            .unwrap_or_default()
    }

    fn animating(&self) -> bool {
        !self.handle.failed() && self.handle.page.borrow().animating()
    }

    fn wake_at(&self) -> Option<f64> {
        if self.handle.failed() {
            return None;
        }
        self.handle.page.borrow().wake_at()
    }
}

impl PageDrawing {
    fn build_frame(&mut self, cx: &UiContext<'_>) -> UiList {
        let probe = self.handle.on_frame_start.borrow().clone();
        if let Some(probe) = probe {
            probe();
        }
        // A page whose words keep changing does not collect every line it ever said: the cache
        // starts again, before the frame measures with it.
        {
            let mut shaped = self.shaped.borrow_mut();
            if shaped.lines.len() > SHAPED_LIMIT {
                shaped.lines.clear();
            }
        }
        let surfaces = self.handle.surfaces();
        self.handle.field_line.begin(cx.scale);
        let (list, mut painted) = {
            let mut page = self.handle.page();
            let painted = page.frame(FrameAt {
                size: cx.size_px,
                scale: cx.scale,
                now: cx.now,
                reduce_motion: cx.reduce_motion,
            });
            #[allow(clippy::cast_possible_truncation)]
            let inset = (page.placement().inset * cx.scale as f32).round();
            let mut shaped = self.shaped.borrow_mut();
            let mut typeset = Typeset {
                renderer: cx.renderer,
                terminal: &self.terminal,
                shaped: &mut shaped,
            };
            let list = to_list(
                cx.theme,
                cx.minimum_contrast,
                &mut typeset,
                page.images(),
                surfaces.as_deref(),
                &painted.list,
                (0.0, inset),
            );
            (list, painted)
        };
        // After the page is let go of: the pane moves its fields in this call, and that may come
        // back to the page (the keyboard put in a field). The one place a frame's fields are
        // applied, and right after it what the drive held for the fields a reply opened
        // (`Painted::deliver_held`) is given to the pane, once its fields exist. Not only when the
        // outline changed: what is held can wait for a frame whose outline is the one the pane has.
        self.handle.tell_frame(&mut painted);
        self.handle.lay_out_again();
        // A frame the link drew, as the person sees it: not a layout made for a reader that asked
        // for one (`lay_out_unseen`), which draws nothing and counts as no frame.
        self.handle.frame_drawn();
        list
    }
}

/// Where a page is told the pointer is while a window covers the place under it
/// ([`carried_to`]), points: out of every room on both axes, and farther from any press than a
/// press moves before it is a drag.
const UNDER_ANOTHER_WINDOW: f32 = -1.0e6;

/// Where a host tells its page the pointer is while the main button that pressed an element that
/// carries is held ([`PageHandle::carries_at`]): where it is while the page's window is the
/// frontmost there, and far out of the page's room while another window is in front of it there
/// (`covered`). The person drags to that window — another application's, the page's window
/// staying behind it — and the page cannot be seen under it: what the element carries becomes the
/// system's drag there, as it does past the room's edge (the drive begins it at a place out of the
/// room, or that far from the press), and a release there is no drop on what the window hides. A
/// host tells a press that carries nothing the true place wherever the pointer goes.
pub fn carried_to(at: Point, covered: bool) -> Point {
    if covered {
        Point::new(UNDER_ANOTHER_WINDOW, UNDER_ANOTHER_WINDOW)
    } else {
        at
    }
}

/// What is called when a page's outline changes ([`PageHandle::watch_outline`]).
type OnOutline = Rc<dyn Fn(&Outline)>;

/// What is called with what a frame brings besides its outline ([`PageHandle::watch_held`]).
type OnHeld = Rc<dyn Fn(&mut Painted)>;

/// What is called when a frame of the page was drawn ([`PageHandle::watch_frames`]).
type OnFrame = Rc<dyn Fn()>;

/// What is called at the start of each frame ([`PageHandle::watch_frame_start`]).
type OnFrameStart = Rc<dyn Fn()>;

/// What is called once at a page's failure, with what was said of it ([`PageHandle::watch_failure`]).
type OnFailure = Rc<dyn Fn(&str)>;

/// The pane's handle on a page of the kit: the drive's page, which the link's frames of it share.
/// Cloned freely; all of it on the main thread.
#[derive(Clone)]
pub struct PageHandle {
    page: Rc<RefCell<Page>>,
    /// The modifiers the page was last told of, by a `Mods` or by what carries them (a key, a
    /// press): what the drive holds of them, which [`PageHandle::input`] catches up with the
    /// system's before the pointer is told anything.
    told: Rc<Cell<Mods>>,
    on_outline: Rc<RefCell<Option<OnOutline>>>,
    on_held: Rc<RefCell<Option<OnHeld>>>,
    /// Told after each frame the page draws, while somebody watches them.
    on_frame: Rc<RefCell<Option<OnFrame>>>,
    /// The pictures of the page's browsers, if the shell shows any.
    surfaces: Rc<RefCell<Option<Arc<dyn Surfaces>>>>,
    /// What the page's failure is, once there is one ([`PageHandle::guard`]).
    failure: Rc<Failure>,
    /// Called at the start of each frame the link builds ([`PageHandle::watch_frame_start`]).
    on_frame_start: Rc<RefCell<Option<OnFrameStart>>>,
    /// How tall a line of the shell's text field is, as the page's measure answers it.
    field_line: FieldLine,
    /// What measures the page, to give it again ([`PageHandle::lay_out_again`]); none for a page
    /// that is not a pane's.
    measure: Option<PaneMeasure>,
}

/// A page that failed: what was said of it, and who is told.
#[derive(Default)]
struct Failure {
    said: RefCell<Option<String>>,
    told: RefCell<Option<OnFailure>>,
}

/// How the shell turns what its platform raises where Rust cannot catch it into words: it runs the
/// body and answers `Err` with what was raised (the macOS shell's: an Objective-C exception, caught
/// where it unwinds out of the body). A panic in the body is not its business: it passes through.
pub type Contain = fn(&mut dyn FnMut()) -> Result<(), String>;

static CONTAIN: OnceLock<Contain> = OnceLock::new();

/// The shell says how it catches what its platform raises ([`Contain`]), once, before the first page.
/// Where it never does (a platform that raises nothing Rust cannot catch) a body runs as it is.
pub fn contain_with(contain: Contain) {
    let _ = CONTAIN.set(contain);
}

/// Runs `call` and answers what it answered, or the words of how it failed: a panic, or what the
/// shell's containment catches ([`contain_with`]). A foreign exception that reached a Rust
/// `catch_unwind` would end the process, so the containment is **inside** the panic's catch and
/// nearest to the call: a failure is an error here and goes no further.
pub fn contained<R>(call: impl FnOnce() -> R) -> Result<R, String> {
    let mut call = Some(call);
    let mut answer = None;
    let outcome = {
        let mut body = || {
            if let Some(call) = call.take() {
                answer = Some(call());
            }
        };
        catch_unwind(AssertUnwindSafe(|| match CONTAIN.get() {
            Some(contain) => contain(&mut body),
            None => {
                body();
                Ok(())
            }
        }))
    };
    match outcome {
        Ok(Ok(())) => answer.ok_or_else(|| "it did not run".to_owned()),
        Ok(Err(words)) => Err(words),
        Err(payload) => Err(words_of(payload.as_ref())),
    }
}

/// The words a panic's payload carries.
fn words_of(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|words| (*words).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no words".to_owned())
}

impl PageHandle {
    fn new(page: Page, field_line: FieldLine) -> Self {
        Self {
            field_line,
            measure: None,
            failure: Rc::new(Failure::default()),
            on_frame_start: Rc::new(RefCell::new(None)),
            page: Rc::new(RefCell::new(page)),
            told: Rc::new(Cell::new(Mods::default())),
            on_outline: Rc::new(RefCell::new(None)),
            on_held: Rc::new(RefCell::new(None)),
            on_frame: Rc::new(RefCell::new(None)),
            surfaces: Rc::new(RefCell::new(None)),
        }
    }

    /// Where the shell says how tall a line of its text field is: the page's measure answers a
    /// page that gives a field rows with it ([`FieldLine`]).
    pub fn field_line(&self) -> FieldLine {
        self.field_line.clone()
    }

    /// Runs `call`, which is the page's own code or a host's on the page's behalf, in the page's
    /// error boundary: a panic in it is the page's failure and goes no further, and so is what the
    /// shell's platform raises under it ([`contained`]: an Objective-C exception, caught where it
    /// leaves the call and not made a panic everywhere, which would end a process a catcher further
    /// out — AppKit's own — would have kept). Answers what `call` answered, or `None` where it
    /// failed — or where the page had failed already, in which case nothing of it runs any more.
    ///
    /// The failure only says so ([`PageHandle::watch_failure`]): the page is not taken down here,
    /// where its code, its borrows and its AppKit views may be on the stack.
    pub fn guard<R>(&self, what: &str, call: impl FnOnce() -> R) -> Option<R> {
        if self.failed() {
            return None;
        }
        match contained(call) {
            Ok(answer) => Some(answer),
            Err(failure) => {
                let words = format!("{what}: {failure}");
                eprintln!("bateri: a page failed in {words}");
                *self.failure.said.borrow_mut() = Some(words.clone());
                let told = self.failure.told.borrow().clone();
                if let Some(told) = told {
                    told(&words);
                }
                None
            }
        }
    }

    /// `told` is called at the start of each frame the link builds, inside the page's error
    /// boundary and with nothing of the page borrowed: a shell that looks at frames (a development
    /// copy's fault injector) hangs here, and what goes wrong in it is the page's failure.
    pub fn watch_frame_start(&self, told: Box<dyn Fn()>) {
        self.on_frame_start.replace(Some(Rc::from(told)));
    }

    /// Whether the page failed ([`PageHandle::guard`]): it draws nothing and is told nothing, and
    /// is waiting to be taken down.
    pub fn failed(&self) -> bool {
        self.failure.said.borrow().is_some()
    }

    /// `told` is called once, at the page's first failure, with what was said of it, where the
    /// failure was caught (nothing of the page is borrowed that was not before): it is to put the
    /// page's taking down on a later turn.
    pub fn watch_failure(&self, told: Box<dyn Fn(&str)>) {
        self.failure.told.replace(Some(Rc::from(told)));
    }

    /// The drive's page, for one call: what the pane tells it (`text`, `focus`, `pick`, `command`,
    /// `files`, `message`, `room`; the person's input goes by [`PageHandle::input`],
    /// [`PageHandle::wheel`], [`PageHandle::magnify`], [`PageHandle::key_up`] and the keyboard's coming and going by
    /// [`PageHandle::set_active`], which keep what the page knows of the modifiers), how it is to be
    /// (`set_zoom`, `set_scrolling`), its wakes while the pane is not seen (`wake_unseen`) and what
    /// it said (`drain`, done after the page is let go of: `Drained::deliver` calls back into the
    /// pane, which may call the page again).
    pub fn page(&self) -> RefMut<'_, Page> {
        self.page.borrow_mut()
    }

    /// The drive's page where nothing else has it: `None` while a frame is being built or a call
    /// is in it. For a reader that is not the pane (the inspector, which looks at another pane's
    /// page from a call of its own that a frame of that page may have caused): it asks again
    /// later, and never a second borrow, which would bring every pane down.
    pub fn try_page(&self) -> Option<RefMut<'_, Page>> {
        self.page.try_borrow_mut().ok()
    }

    /// Whether a press of the main button at `at` (the host's points) is on an element that carries
    /// (`Element::carry`): held and moved, it may become the system's drag out of the view. Where
    /// the drive looks when the press comes (`Laid::carry_at`, in the page's own points), so the
    /// host knows it before it tells the press. `false` for a page that is borrowed (a frame is
    /// being built) and for one never laid out.
    pub fn carries_at(&self, at: Point) -> bool {
        self.try_page().is_some_and(|page| {
            let at = page.placement().to_page(at);
            page.laid().is_some_and(|laid| laid.carry_at(at).is_some())
        })
    }

    /// Tells the page what the person did, with `held` the modifiers the system holds now. The
    /// drive hears a modifier only from the host (`flagsChanged` is the key window's alone), so a
    /// ⌘ pressed while another window had the keyboard is unknown to it when the pointer comes
    /// over an editor: before the pointer is told anything (a move, a press, a release) the page is
    /// told the modifiers if they are not what it last heard (`Input::Mods`), and the drive then
    /// draws what they make and takes the shape they give. What a move, a press, a release, a key
    /// or `Mods` itself carries is what the page knows from then on (a host that has a pointer's
    /// event makes it carry the modifiers it was made with: `Mods::default()` there is a ⌘ let go
    /// of), and the pointer's leaving makes the drive forget them (so does the keyboard's leaving,
    /// [`PageHandle::set_active`]).
    pub fn input(&self, input: Input, held: Mods) {
        self.guard("an input", || self.input_unguarded(input, held));
    }

    fn input_unguarded(&self, input: Input, held: Mods) {
        if matches!(
            input,
            Input::Move { .. } | Input::Press { .. } | Input::Release { .. } | Input::Extra { .. }
        ) {
            self.catch_up(held);
        }
        self.page().input(input);
        match input {
            Input::Mods(mods)
            | Input::Key { mods, .. }
            | Input::KeyUp { mods, .. }
            | Input::Move { mods, .. }
            | Input::Press { mods, .. }
            | Input::Release { mods, .. }
            | Input::Extra { mods, .. }
            | Input::Scroll { mods, .. }
            | Input::Magnify { mods, .. }
            | Input::Rotate { mods, .. } => self.told.set(mods),
            Input::Leave => self.told.set(Mods::default()),
            Input::SmartMagnify { .. } | Input::Swipe { .. } | Input::Pressure { .. } => {}
        }
    }

    /// The wheel or the trackpad over the page: the modifiers are caught up first, as for the
    /// pointer ([`PageHandle::input`]). `precise` says a trackpad's points, not a wheel's steps.
    pub fn wheel(&self, at: Point, dx: f32, dy: f32, phase: Phase, precise: bool, held: Mods) {
        self.guard("a wheel", || {
            self.catch_up(held);
            self.page().wheel(at, dx, dy, phase, precise);
        });
    }

    /// The fingers of a pinch over the page: the content is to be `1 + by` times as large as it
    /// was at the gesture's last event. The modifiers are caught up first, as for the wheel (the
    /// drive tells the page the ones it last heard).
    pub fn magnify(&self, at: Point, by: f32, phase: GesturePhase, held: Mods) {
        self.guard("a pinch", || {
            self.catch_up(held);
            self.page().magnify(at, by, phase);
        });
    }

    /// The fingers of a rotation over the page, by `degrees` (counter-clockwise is positive) since
    /// the gesture's last event; the modifiers caught up as for a pinch.
    pub fn rotate(&self, at: Point, degrees: f32, phase: GesturePhase, held: Mods) {
        self.guard("a rotation", || {
            self.catch_up(held);
            self.page().rotate(at, degrees, phase);
        });
    }

    /// A double tap with two fingers over the page.
    pub fn smart_magnify(&self, at: Point) {
        self.guard("a double tap", || self.page().smart_magnify(at));
    }

    /// A swipe of three fingers, one step (`dx`, `dy`: −1, 0 or 1; right and down are 1).
    pub fn swipe(&self, dx: i32, dy: i32) {
        self.guard("a swipe", || self.page().swipe(dx, dy));
    }

    /// The force of a press on a trackpad that feels it, over the page.
    pub fn pressure(&self, at: Point, stage: u8, pressure: f32) {
        self.guard("a press", || self.page().pressure(at, stage, pressure));
    }

    /// A key went up while the page has the keyboard: the drive takes its modifiers as it takes a
    /// key's.
    pub fn key_up(&self, press: Press) {
        self.told.set(press.mods);
        self.guard("a key", || self.page().key_up(press));
    }

    /// Whether the host's keyboard is in the page: an editor's caret is drawn, and blinks, only
    /// then. The drive forgets the modifiers (and the pointer's rest) of a window that does not
    /// have the keyboard, and so does the handle's record of them.
    pub fn set_active(&self, active: bool) {
        if !active {
            self.told.set(Mods::default());
        }
        self.guard("the keyboard", || self.page().set_active(active));
    }

    /// The person picked entry `index` of `shown`, the menu the pane popped up. A line the host
    /// performs itself (`MenuEntry::Paste`) reads the pasteboard through `pasteboard` only if
    /// **that menu's** entry at `index` is a Paste that was on, and only into the editor it was
    /// shown for, which must still have the keyboard: the drive keeps the entries of the last menu
    /// a reply asked for, which is not the one on the screen when a reply with another menu came
    /// while this one was up, and a pick of a line that is no Paste would otherwise paste with the
    /// other menu's. The pasteboard is never read for any other pick.
    pub fn pick(
        &self,
        shown: &ShownMenu,
        index: usize,
        pasteboard: &mut dyn FnMut() -> Option<String>,
    ) {
        let editor = shown
            .paste_at(index)
            .filter(|editor| self.editors().focused() == Some(*editor));
        let mut host = PasteboardOf {
            allowed: editor.is_some(),
            read: pasteboard,
        };
        self.guard("a menu's pick", || {
            self.page().pick(shown.serial, index, &mut host);
        });
    }

    /// The page is told `held` if that is not what it last heard.
    fn catch_up(&self, held: Mods) {
        if self.told.replace(held) != held {
            self.page().input(Input::Mods(held));
        }
    }

    /// `told` is called, on the thread that builds the frame, when the page's outline changes (the
    /// pane resized, the page laid out another way, a field or a label came or went): the pane puts
    /// its fields where the page leaves room for them and tells the screen reader. Called once with
    /// the outline the page has now.
    pub fn watch_outline(&self, told: Box<dyn Fn(&Outline)>) {
        let told: OnOutline = Rc::from(told);
        self.on_outline.replace(Some(Rc::clone(&told)));
        let outline = self.page.borrow().outline().clone();
        told(&outline);
    }

    fn tell_outline(&self, outline: &Outline) {
        let told = self.on_outline.borrow().clone();
        if let Some(told) = told {
            told(outline);
        }
    }

    /// `told` is called, on the thread that builds the frame, with the frame ([`Painted`]) right after
    /// its outline was told, so that the pane has the fields, when replies asked something of fields
    /// that frame lays out (their texts and the keyboard): `told` hands it to the pane's host with
    /// [`Painted::deliver_held`]. The page is not borrowed.
    pub fn watch_held(&self, told: Box<dyn Fn(&mut Painted)>) {
        self.on_held.replace(Some(Rc::from(told)));
    }

    /// The pictures of the page's browsers: what the shell's engine drew, put in the places of the
    /// list as each frame is drawn ([`Surfaces`]).
    pub fn set_surfaces(&self, surfaces: Arc<dyn Surfaces>) {
        self.surfaces.replace(Some(surfaces));
    }

    fn surfaces(&self) -> Option<Arc<dyn Surfaces>> {
        self.surfaces.borrow().clone()
    }

    /// The page laid out once, at `at`, for a pane that no frame is built for (on another tab, in a
    /// capsule, in a window that is hidden): what an agent that reads or drives it needs. The
    /// outline and what the drive held for the fields are told to the pane, as when a frame is
    /// built; what the layout would draw is let go, never made into a list, presented or counted as
    /// a frame. A pane that is seen has its frames and is not laid out by this.
    pub fn lay_out_unseen(&self, at: FrameAt) {
        self.guard("a layout", || {
            self.field_line.begin(at.scale);
            // No frame comes for a pane nobody sees: a font the shell measured after the layout is
            // laid out here, once more, so that what a reader takes of the page is the page as it
            // is drawn when it is seen.
            for _ in 0..2 {
                let mut painted = self.page().frame(at);
                self.tell_frame(&mut painted);
                if !self.lay_out_again() {
                    break;
                }
            }
        });
    }

    /// The shell said the line of a font of its fields after the frame was laid out (it measures a
    /// field's font as it makes the field, from the outline the frame told): the page is laid out
    /// again, at its next frame, with that line. Said once, a font is known and nothing here runs for
    /// it again. The page is not borrowed.
    fn lay_out_again(&self) -> bool {
        if self.field_line.take_changed()
            && let Some(measure) = &self.measure
        {
            self.page().set_measure(Box::new(measure.clone()));
            return true;
        }
        false
    }

    /// A frame's outline if it changed, then what the drive held for its fields: the order a pane
    /// needs, for a field is the pane's only once the outline was told. The page is not borrowed.
    fn tell_frame(&self, painted: &mut Painted) {
        if let Some(outline) = painted.outline.take() {
            self.tell_outline(&outline);
        }
        if painted.held.is_empty() {
            return;
        }
        let told = self.on_held.borrow().clone();
        if let Some(told) = told {
            told(painted);
        }
    }

    /// `told` is called, on the thread that builds the frame, after each frame the page draws, with
    /// the page not borrowed; `None` stops it. Nothing is read or kept for it: a page that is not
    /// watched pays a look at an empty slot. It is for a reader that wants to know that the page
    /// was drawn (the inspector), and it does its work later, not in the frame's path.
    pub fn watch_frames(&self, told: Option<Box<dyn Fn()>>) {
        self.on_frame.replace(told.map(Rc::from));
    }

    /// Tells who watches the frames ([`PageHandle::watch_frames`]) that one was drawn. The page is
    /// not borrowed.
    fn frame_drawn(&self) {
        let watched = self.on_frame.borrow().clone();
        if let Some(watched) = watched {
            watched();
        }
    }

    /// Whether `other` is the same page as this: a page that came where another went is not.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.page, &other.page)
    }

    /// The page's editors, as the pane's keys, input method, pasteboard and screen reader reach
    /// them.
    pub fn editors(&self) -> PageEditors {
        PageEditors {
            page: Rc::clone(&self.page),
        }
    }
}

/// A menu as the pane popped it up: which of its lines are a Paste the host performs, and for
/// which editor. The pane keeps it from the pop-up to the pick, so that a pick is read against the
/// menu the person saw ([`PageHandle::pick`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShownMenu {
    /// The menu's number as the page gave it: the pick is told with it, so that the page reads the
    /// entry against this menu and not the last it asked for.
    serial: u64,
    pastes: Vec<Option<Id>>,
}

impl ShownMenu {
    /// The menu as it is shown: a Paste that is on is the one kind of line that asks the pasteboard.
    pub fn of(menu: &Menu) -> Self {
        let pastes = menu
            .entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Paste {
                    editor,
                    enabled: true,
                    ..
                } => Some(*editor),
                MenuEntry::Item { .. } | MenuEntry::Separator | MenuEntry::Paste { .. } => None,
            })
            .collect();
        Self {
            serial: menu.serial,
            pastes,
        }
    }

    /// Whether the line at `index` is a Paste that is on.
    #[cfg(test)]
    pub(super) fn pastes_at(&self, index: usize) -> bool {
        self.paste_at(index).is_some()
    }

    /// The editor the line at `index` pastes into, if it is a Paste that is on.
    fn paste_at(&self, index: usize) -> Option<Id> {
        self.pastes.get(index).copied().flatten()
    }
}

/// The menu the pane has up, kept from the pop-up to the pick (a pop-up menu holds the pane, but what
/// the main queue runs while it is tracked, the page's replies among it, goes on). Only one is
/// tracked at a time: a menu another reply asks for while this one is open is not shown, so that
/// what the person picks from is what they were shown. The menu stays known after the pop-up
/// returns until the next is raised, so that a pick is read against it whether the system sends the
/// line's action before the pop-up returns or after.
#[derive(Debug, Default)]
pub struct MenuUp {
    tracking: Cell<bool>,
    shown: RefCell<Option<ShownMenu>>,
}

impl MenuUp {
    /// `menu` is about to be popped up: `false` where another is open (and `menu` is not to be shown).
    pub fn raise(&self, menu: &Menu) -> bool {
        if self.tracking.replace(true) {
            return false;
        }
        *self.shown.borrow_mut() = Some(ShownMenu::of(menu));
        true
    }

    /// The menu the person is picking from, or picked from last.
    pub fn shown(&self) -> Option<ShownMenu> {
        self.shown.borrow().clone()
    }

    /// The pop-up returned, picked from or not: the next menu may be shown.
    pub fn lower(&self) {
        self.tracking.set(false);
    }
}

/// The host of a pick: it has the pasteboard for the one line that is a Paste, and none for any
/// other (the drive asks the host for nothing else in a pick).
struct PasteboardOf<'a> {
    allowed: bool,
    read: &'a mut dyn FnMut() -> Option<String>,
}

impl Host for PasteboardOf<'_> {
    fn paste(&mut self) -> Option<String> {
        if self.allowed { (self.read)() } else { None }
    }
}

/// The editors of a page in a pane, as the pane's keys, input method, pasteboard and screen reader
/// reach them ([`pencere_drive::PageEditors`]): each call borrows the page for itself alone, since
/// AppKit's text input comes back into the pane between any two of them. The ranges an input method
/// speaks of are in units of UTF-16, as macOS counts them; the points are the pane's.
#[derive(Clone)]
pub struct PageEditors {
    page: Rc<RefCell<Page>>,
}

impl PageEditors {
    /// The editor with the keyboard.
    pub fn focused(&self) -> Option<Id> {
        self.page.borrow().focused_editor()
    }

    /// A key pressed while an editor has the keyboard, and where it went ([`Route`]): the page's
    /// command for it first, then the editor's own, then the text — the system's to type, the
    /// pasteboard's to copy, cut or paste.
    pub fn key(&self, press: Press) -> Route {
        self.page.borrow_mut().editors().key(press)
    }

    /// Text typed, from the system's handling of text: in place of what an input method composed,
    /// where it did.
    pub fn type_text(&self, text: &str) {
        self.page.borrow_mut().editors().type_text(text);
    }

    /// The pasteboard's text, pasted.
    pub fn paste(&self, text: &str) {
        self.page.borrow_mut().editors().paste(text);
    }

    /// An input method composes `text`: the part of it selected (where it starts, how long), and
    /// the range of the document it replaces (`None`: what it composed before, else the selection).
    pub fn compose(&self, text: &str, selected: (usize, usize), replace: Option<(usize, usize)>) {
        self.page
            .borrow_mut()
            .editors()
            .compose(text, selected, replace);
    }

    /// The input method is done: what it composed stays, as typed.
    pub fn unmark(&self) {
        self.page.borrow_mut().editors().unmark();
    }

    /// The main selection of the editor with the keyboard: where it starts and how long it is.
    pub fn selected(&self) -> Option<(usize, usize)> {
        self.page.borrow_mut().editors().selected()
    }

    /// What the input method composes there, likewise.
    pub fn marked(&self) -> Option<(usize, usize)> {
        self.page.borrow_mut().editors().marked()
    }

    /// The text of a range of it (cut to the document).
    pub fn text(&self, start: usize, len: usize) -> Option<String> {
        self.page.borrow_mut().editors().text(start, len)
    }

    /// How long its text is.
    pub fn length(&self) -> Option<usize> {
        self.page.borrow_mut().editors().length()
    }

    /// The box, in the pane's points, of the place `units` into its text: where an input method
    /// opens its window.
    pub fn rect(&self, units: usize) -> Option<Rect> {
        self.page.borrow_mut().editors().rect(units)
    }

    /// The place of its text under `at` (the pane's points), where `at` is over it.
    pub fn index_at(&self, at: Point) -> Option<usize> {
        self.page.borrow_mut().editors().index_at(at)
    }

    /// What a screen reader is told of the editor named `id`, whether it has the keyboard or not:
    /// its text, and its main selection (where it starts, how long).
    pub fn contents(&self, id: Id) -> Option<(String, (usize, usize))> {
        self.page.borrow_mut().editors().contents(id)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::native_view::pane_tests::Transcript;
    use bt_core::{MINIMUM_CONTRAST, Theme};
    use bt_gpu::UiItem;
    use pencere_drive::Host;
    use pencere_sandbox::Fault;
    use pencere_view::{
        Button, Cursor, DrawList, Fill, Input, Key, KeyConvention, Keyboard, Menu, Open, Paint,
        Phase, ZOOM_TEXT,
    };
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    /// Text measured with no renderer: each character half its font's size across, a line a
    /// quarter again as high as the font.
    pub(in crate::native_view) struct Even;

    impl Measure for Even {
        fn measure(&mut self, font: &Font, text: &str) -> Metrics {
            #[allow(clippy::cast_precision_loss)]
            let width = text.chars().count() as f32 * font.size * 0.5;
            Metrics {
                width,
                height: font.size * 1.25,
                ascent: font.size,
            }
        }
    }

    /// The words drawn in `list`.
    fn drawn(list: &DrawList) -> Vec<String> {
        list.items
            .iter()
            .filter_map(|item| match item {
                Paint::Text(run) => Some(run.text.clone()),
                _ => None,
            })
            .collect()
    }

    /// What the pane does with what a page said (its `pencere_drive::Host`), written down.
    struct Written(Rc<RefCell<Transcript>>);

    impl Host for Written {
        fn send(&mut self, message: String) {
            self.0.borrow_mut().send(&message);
        }
        fn close(&mut self) {
            self.0.borrow_mut().close();
        }
        fn redraw(&mut self) {
            self.0.borrow_mut().redraw();
        }
        fn cursor(&mut self, cursor: Cursor) {
            self.0.borrow_mut().cursor(cursor);
        }
        fn fill(&mut self, field: Id, fill: Fill) {
            self.0.borrow_mut().fill(field, &fill);
        }
        fn keyboard(&mut self, to: Keyboard) {
            self.0.borrow_mut().keyboard(to);
        }
        fn copy(&mut self, text: String, by_person: bool) {
            self.0.borrow_mut().copy(&text, by_person);
        }
        fn open(&mut self, open: Open, by_person: bool) {
            self.0.borrow_mut().open(&open, by_person);
        }
        fn haptic(&mut self, haptic: crate::native_view::haptic::Haptic) {
            self.0.borrow_mut().say(format!("haptic {haptic:?}"));
        }
        fn sound(&mut self, ask: crate::native_view::sound::Ask) {
            self.0.borrow_mut().say(format!("sound {ask:?}"));
        }
        fn menu(&mut self, menu: Menu) {
            self.0.borrow_mut().menu(&menu);
        }
        fn carry(&mut self, carry: pencere_drive::CarryOut) {
            self.0
                .borrow_mut()
                .say(format!("carry {}", carry.carry.words()));
        }
        fn diagnostic(&mut self, words: String) {
            self.0.borrow_mut().diagnostic(&words);
        }
        fn ended(&mut self, why: Fault) {
            self.0.borrow_mut().ended(&why.to_string());
        }
        fn rearm(&mut self) {
            self.0.borrow_mut().rearm();
        }
    }

    /// The pane in all but AppKit, around the drive, as `TerminalPane` drives a page: for the
    /// scenarios of `native_view::pane_tests`, which say what the pane does with a page and what
    /// it sees of it.
    pub(in crate::native_view) struct PaneRig {
        handle: PageHandle,
        list: DrawList,
        log: Rc<RefCell<Transcript>>,
        /// The modifiers the system holds, as the pane reads them from the keyboard when it tells
        /// the page what the person does with the pointer.
        held: Mods,
        /// What the system's pasteboard holds.
        board: Rc<RefCell<Option<String>>>,
        /// The pane's clock, which the page reads: it stands where the test last put it
        /// ([`PaneRig::at`]), however long the test takes to get there.
        now: Arc<Mutex<f64>>,
    }

    impl PaneRig {
        /// The page of the script `source` below a strip of 32 points, measured evenly; the
        /// outline told as the pane is told it.
        pub(in crate::native_view) fn open(source: &str) -> Self {
            Self::open_with(source, LookSlot::default())
        }

        /// The same with the look of the terminal the page reads (`pencere.terminal_look()`) in
        /// `look`, the slot the pane would change.
        pub(in crate::native_view) fn open_with(source: &str, look: LookSlot) -> Self {
            Self::open_bundled(source, look, None)
        }

        /// The same with a bundle of files (`assets`) the page can name.
        pub(in crate::native_view) fn open_bundled(
            source: &str,
            look: LookSlot,
            assets: Option<Arc<dyn Assets>>,
        ) -> Self {
            let script = Script {
                path: "page.lua".to_owned(),
                source: source.as_bytes().to_vec(),
                bundle: None,
            };
            let now = Arc::new(Mutex::new(0.0));
            let clock = Arc::clone(&now);
            let program = PaneProgram {
                flow: None,
                clock: Arc::new(move || *clock.lock().unwrap()),
                look,
                opens_files: Arc::default(),
            };
            let setup = setup(
                ModuleLimits::default(),
                32.0,
                program,
                assets,
                Box::new(Even),
            );
            let handle = PageHandle::new(Page::script(script, setup, || {}), FieldLine::default());
            let log = Rc::new(RefCell::new(Transcript::default()));
            let told = Rc::clone(&log);
            handle.watch_outline(Box::new(move |outline| {
                told.borrow_mut().outline(
                    &outline.fields,
                    &outline.accessible,
                    &outline.tips,
                    &outline.commands,
                );
            }));
            let held = Rc::clone(&log);
            handle.watch_held(Box::new(move |painted| {
                painted.deliver_held(&mut Written(Rc::clone(&held)));
            }));
            Self {
                handle,
                list: DrawList::default(),
                log,
                held: Mods::default(),
                board: Rc::new(RefCell::new(None)),
                now,
            }
        }

        /// The time is `now` from here on. What the page was told before is done first, at the time
        /// it was told.
        #[track_caller]
        pub(in crate::native_view) fn at(&self, now: f64) {
            let was = self.now();
            assert!(now >= was, "the time goes back, from {was} to {now}");
            if now > was {
                self.flush();
                *self.now.lock().unwrap() = now;
            }
        }

        /// The time the pane's clock stands at.
        pub(in crate::native_view) fn now(&self) -> f64 {
            *self.now.lock().unwrap()
        }

        /// A frame of 800 × 600 pixels at a pixel to a point, at `now`, as the link's build of it
        /// ([`PageDrawing`]) takes it: the outline told after the page is let go of.
        #[track_caller]
        pub(in crate::native_view) fn frame(&mut self, now: f64) {
            self.at(now);
            let painted = self.handle.page().frame(FrameAt {
                size: (800, 600),
                scale: 1.0,
                now,
                reduce_motion: false,
            });
            let mut painted = painted;
            self.handle.tell_frame(&mut painted);
            self.handle.frame_drawn();
            self.list = painted.list;
        }

        /// What the page said, done as the pane does it (`Drained::deliver`); whether a frame is
        /// wanted.
        fn drain(&mut self) -> bool {
            let drained = self.handle.page().drain();
            let redraw = drained.redraw && drained.ended.is_none();
            drained.deliver(&mut Written(Rc::clone(&self.log)));
            redraw
        }

        fn flush(&self) {
            // The bound is only for a module that never comes: it is back in milliseconds, but
            // nine tests compiling a module each on a loaded machine stalled past ten seconds.
            assert!(
                self.handle.page().module().flush(Duration::from_secs(60)),
                "the module did not come to what it was told"
            );
        }

        /// Waits until the module has done what it was told, does what it said and draws the
        /// frames it wants at `now`, until it wants none.
        #[track_caller]
        pub(in crate::native_view) fn settle(&mut self, now: f64) {
            self.at(now);
            for _ in 0..100 {
                self.flush();
                let redraw = self.drain();
                if !redraw && !self.handle.page().animating() {
                    return;
                }
                self.frame(now);
            }
            panic!("the page never came to rest");
        }

        /// The same for a pane that is not seen: no frame is drawn.
        pub(in crate::native_view) fn settle_unseen(&mut self) {
            self.flush();
            self.drain();
        }

        /// The pointer, in the pane's points: a press ends what an input method composes first —
        /// the editor keeps it as typed, the system forgets it — and then moves the caret
        /// (`TerminalPane::end_composition`).
        pub(in crate::native_view) fn input(&mut self, input: Input) {
            if matches!(input, Input::Press { .. }) {
                let editors = self.handle.editors();
                if editors.focused().is_some() && editors.marked().is_some() {
                    editors.unmark();
                    self.log.borrow_mut().say("discard marked text");
                }
            }
            // A press carries the modifiers it was made with: they are held.
            if let Input::Press { mods, .. } = input {
                self.held = mods;
            }
            // A move and a release carry the ones the system holds, as the host's do (the drive
            // takes what an event says: `Mods::default()` is a ⌘ let go of).
            let input = match input {
                Input::Move { at, .. } => Input::Move {
                    at,
                    mods: self.held,
                },
                Input::Release { at, button, .. } => Input::Release {
                    at,
                    button,
                    mods: self.held,
                },
                other => other,
            };
            self.handle.input(input, self.held);
        }

        /// The person holds `mods` while the page is not told: the window in front is another's,
        /// or no key was pressed. The page hears of it with the next thing the pointer does.
        pub(in crate::native_view) fn hold(&mut self, mods: Mods) {
            self.held = mods;
        }

        /// The modifiers change while the keyboard is in the page (`flagsChanged`): the pane tells
        /// the page at once.
        pub(in crate::native_view) fn flags_changed(&mut self, mods: Mods) {
            self.held = mods;
            self.handle.input(Input::Mods(mods), mods);
        }

        /// A key: to the editor with the keyboard, where one has it, and to the page where none
        /// takes it.
        pub(in crate::native_view) fn key(&mut self, key: Key, mods: Mods) {
            let editors = self.handle.editors();
            let press = Press::new(key, mods);
            let route = if editors.focused().is_some() {
                editors.key(press)
            } else {
                Route::NotEditor
            };
            if route == Route::NotEditor {
                self.handle.input(Input::key(press), self.held);
            }
            self.log
                .borrow_mut()
                .say(format!("route {key:?} {route:?}"));
        }

        /// A key went up: nobody's while an editor has the keyboard.
        pub(in crate::native_view) fn key_up(&mut self, key: Key, mods: Mods) {
            self.handle.key_up(Press::new(key, mods));
        }

        pub(in crate::native_view) fn wheel(&mut self, at: Point, dx: f32, dy: f32, phase: Phase) {
            self.handle.wheel(at, dx, dy, phase, false, self.held);
        }

        pub(in crate::native_view) fn text(&mut self, field: Id, text: &str) {
            self.handle.page().text(field, text);
        }

        pub(in crate::native_view) fn focus(&mut self, field: Option<Id>) {
            self.handle.page().focus(field);
        }

        /// The person picks entry `index` of the menu the pane showed (`Written::menu` kept it):
        /// the pane's pick, with the pasteboard it has.
        pub(in crate::native_view) fn pick(&mut self, index: usize) {
            let shown = self.log.borrow().up.shown().expect("a menu is up");
            let board = self.board.clone();
            let log = Rc::clone(&self.log);
            self.handle.pick(&shown, index, &mut || {
                log.borrow_mut().say("pasteboard read");
                board.borrow().clone()
            });
            // The pop-up returns after its action.
            self.log.borrow().up.lower();
        }

        /// Whether a menu is up.
        pub(in crate::native_view) fn log_menu(&self) -> Option<ShownMenu> {
            self.log.borrow().up.shown()
        }

        /// The person closes the menu without picking.
        pub(in crate::native_view) fn dismiss(&mut self) {
            self.log.borrow().up.lower();
        }

        /// What the system's pasteboard holds.
        pub(in crate::native_view) fn set_pasteboard(&mut self, text: &str) {
            *self.board.borrow_mut() = Some(text.to_owned());
        }

        pub(in crate::native_view) fn command(&mut self, id: Id) {
            self.handle.page().command(id);
        }

        pub(in crate::native_view) fn files(&mut self, at: Point, paths: Vec<String>) {
            self.handle.page().files(at, paths);
        }

        pub(in crate::native_view) fn set_scrolling(
            &mut self,
            scrolling: pencere_drive::Scrolling,
        ) {
            self.handle.page().set_scrolling(scrolling);
        }

        pub(in crate::native_view) fn set_zoom(&mut self, zoom: f32) {
            self.handle.page().set_zoom(zoom);
        }

        pub(in crate::native_view) fn set_active(&mut self, active: bool) {
            self.handle.set_active(active);
        }

        pub(in crate::native_view) fn wake_unseen(&mut self, now: f64) -> Option<f64> {
            self.at(now);
            self.handle.page().wake_unseen(now)
        }

        /// When the page at rest wants its next frame.
        pub(in crate::native_view) fn wake_at(&self) -> Option<f64> {
            self.handle.page().wake_at()
        }

        pub(in crate::native_view) fn editors(&self) -> Option<PageEditors> {
            Some(self.handle.editors())
        }

        /// The pane's handle on the page, as `bateri view` is given it.
        pub(in crate::native_view) fn handle(&self) -> &PageHandle {
            &self.handle
        }

        /// What the page said, done as the pane does it while an agent's request is carried out:
        /// told through [`Held`], so that what an agent holds back is held back. Whether a frame is
        /// wanted.
        pub(in crate::native_view) fn drain_for_agent(
            &self,
            session: &crate::agent::view::Shared,
        ) -> bool {
            let drained = self.handle.page().drain();
            let redraw = drained.redraw && drained.ended.is_none();
            let mut base = Written(Rc::clone(&self.log));
            drained.deliver(&mut crate::agent::view::Held::new(
                &mut base,
                session,
                &self.handle,
            ));
            redraw
        }

        /// Waits until the module has done what it was told.
        pub(in crate::native_view) fn flush_module(&self) {
            self.flush();
        }

        /// The line of what the page heard, as the last frame drew it.
        pub(in crate::native_view) fn said(&self) -> String {
            drawn(&self.list)
                .into_iter()
                .find_map(|words| words.strip_prefix("said: ").map(str::to_owned))
                .unwrap_or_default()
        }

        /// Every run of text the last frame drew, in the order it drew them.
        pub(in crate::native_view) fn words(&self) -> Vec<String> {
            drawn(&self.list)
        }

        /// What the last frame drew.
        pub(in crate::native_view) fn list(&self) -> &DrawList {
            &self.list
        }

        /// How many boxes the last frame drew.
        pub(in crate::native_view) fn quads(&self) -> usize {
            self.list
                .items
                .iter()
                .filter(|item| matches!(item, Paint::Quad(_)))
                .count()
        }

        /// A line of the test's own.
        pub(in crate::native_view) fn note(&mut self, line: String) {
            self.log.borrow_mut().say(line);
        }

        /// The lines written since they were last taken.
        pub(in crate::native_view) fn lines(&mut self) -> Vec<String> {
            self.log.borrow_mut().take()
        }
    }

    /// A page's program on a clock that stands at 0.
    fn program_of(flow: Option<Flow>) -> PaneProgram {
        PaneProgram {
            flow,
            clock: Arc::new(|| 0.0),
            look: LookSlot::default(),
            opens_files: Arc::default(),
        }
    }

    /// What a page says is held to its program's flow: told *full* when the program has not read
    /// what it was told (the page is not closed for it), and what the page takes of the program's
    /// words is counted there. A page no program opened has whatever room it wants.
    #[test]
    fn a_pages_program_is_the_flow_of_its_pane() {
        let flow = Flow::new();
        let held = program_of(Some(flow.clone()));
        let mut said = 0;
        while held.may_say(64 << 10) {
            said += 1;
            assert!(said < 100, "never told full");
        }
        assert_eq!(said, bt_core::BACKLOG_LIMIT / (64 << 10));
        // What the module takes goes to the flow too (nothing was counted: it stays at zero).
        held.taken(100);
        assert_eq!(flow.inbox(), 0);
        let demo = program_of(None);
        assert!((0..1000).all(|_| demo.may_say(64 << 10)));
    }

    /// Three boxes in a row: one the page drags and that carries (`card`, a row of a list that
    /// moves onto a folder and out of the view), one that only carries (`file`), one that does
    /// neither (`plain`).
    const CARRIES: &str = r#"return {
    render = function()
        return pencere.div():row()
            :child(pencere.div():draggable("card"):size(60, 40):carry({ text = "hello world" }))
            :child(pencere.div():id("file"):size(60, 40):carry({ path = "/Users/ayşe/a b.txt" }))
            :child(pencere.div():id("plain"):size(60, 40))
    end,
    handle = function(event)
        return true
    end,
}"#;

    /// The page of [`CARRIES`], laid out at rest, the pane beginning the system's drag of what it
    /// carries as the pane does.
    fn carrying_rig() -> PaneRig {
        let mut rig = PaneRig::open(CARRIES);
        rig.handle.page().set_carry(true);
        rig.frame(0.0);
        rig.settle(0.0);
        rig.lines();
        rig
    }

    /// The middle of the box named `name`, in the host's points (below the strip over the page).
    fn middle_of(rig: &PaneRig, name: &str) -> Point {
        let page = rig.handle.page();
        let rect = page
            .laid()
            .and_then(|laid| laid.bounds(Id::named(name)))
            .unwrap_or_else(|| panic!("{name} is laid out"));
        page.placement()
            .point_to_host(Point::new(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0))
    }

    fn carried(lines: &[String]) -> Vec<&str> {
        lines
            .iter()
            .filter_map(|line| line.strip_prefix("carry "))
            .collect()
    }

    /// A host knows before it tells a press whether the press is on something that carries: a
    /// window behind another application's keeps its place for such a press, so that a drag out
    /// of it leaves the window the person drags to in front. Asked in the host's points (the strip
    /// over the page is not the page), and nothing while the page is borrowed.
    #[test]
    fn a_press_on_what_carries_is_known_before_the_page_is_told_it() {
        let rig = carrying_rig();
        let card = middle_of(&rig, "card");
        assert!(rig.handle.carries_at(card), "a row the page drags too");
        assert!(rig.handle.carries_at(middle_of(&rig, "file")));
        assert!(!rig.handle.carries_at(middle_of(&rig, "plain")));
        assert!(
            !rig.handle.carries_at(Point::new(700.0, 500.0)),
            "nothing there"
        );
        assert!(
            !rig.handle.carries_at(Point::new(card.x, 16.0)),
            "the strip over the page, above the row"
        );
        let borrowed = rig.handle.page();
        assert!(!rig.handle.carries_at(card), "a frame is being built");
        drop(borrowed);
        assert!(rig.handle.carries_at(card));
    }

    /// A row the page drags (onto a folder of its own) becomes the system's drag only out of the
    /// page's room. Where the page's window stayed behind another application's and the person
    /// drags onto that window, the pointer is still in the room: the host tells it the pointer is
    /// out of it there ([`carried_to`]), and the drag is the system's, to that window — never the
    /// page's own drag under a window that hides it, whose release would drop the files on a
    /// folder the person cannot see.
    #[test]
    fn a_carry_dragged_onto_a_window_in_front_of_the_page_is_the_systems_drag_there() {
        let mut rig = carrying_rig();
        let mods = Mods::default();
        let press = |at| Input::Press {
            at,
            button: Button::Left,
            mods,
            count: 1,
        };
        let card = middle_of(&rig, "card");
        rig.input(press(card));
        // Far across the page and still in its room, nothing over it: the page's own drag.
        let across = Point::new(700.0, 500.0);
        rig.input(Input::Move {
            at: carried_to(across, false),
            mods,
        });
        rig.settle(0.1);
        assert_eq!(carried(&rig.lines()), Vec::<&str>::new());
        // The same place under another window.
        rig.input(Input::Move {
            at: carried_to(across, true),
            mods,
        });
        rig.settle(0.2);
        assert_eq!(carried(&rig.lines()), ["hello world"]);
        rig.handle.page().carried(true);
        rig.settle(0.3);
        rig.lines();

        // What only carries is the system's drag once it has moved a little; a window in front of
        // it is farther than that from any press.
        let file = middle_of(&rig, "file");
        rig.input(press(file));
        let nudged = Point::new(file.x + 1.0, file.y);
        rig.input(Input::Move {
            at: carried_to(nudged, false),
            mods,
        });
        rig.settle(0.4);
        assert_eq!(carried(&rig.lines()), Vec::<&str>::new(), "not a drag yet");
        rig.input(Input::Move {
            at: carried_to(nudged, true),
            mods,
        });
        rig.settle(0.5);
        assert_eq!(carried(&rig.lines()), ["/Users/ayşe/a b.txt"]);
    }

    /// The place a page is told under another window is out of its room on both axes and farther
    /// from any press than a press moves before it is a drag; with nothing in front, the true one.
    #[test]
    fn under_another_window_the_pointer_is_out_of_the_room_and_far_from_any_press() {
        let at = Point::new(12.0, 34.0);
        assert_eq!(carried_to(at, false), at);
        let away = carried_to(at, true);
        assert!(away.x < 0.0 && away.y < 0.0, "{away:?}");
        assert!(-away.x > 100.0 * pencere_view::DRAG_START, "{away:?}");
        assert_eq!(carried_to(Point::new(5000.0, 0.0), true), away, "wherever");
    }

    /// The font of a field as the shell says it and as the kit asks it: the terminal's face, regular,
    /// `points` large (the host's, and so the size the shell measures it at).
    fn terminal(points: f32) -> Font {
        Font {
            family: pencere_view::Family::Terminal,
            size: points,
            weight: 400,
            italic: false,
        }
    }

    /// The font the kit asks of the page's measure for a field the shell has in `font`: the layout's
    /// pixels, which are the host's points times the display's scale.
    fn asked(font: Font, scale: f32) -> Font {
        Font {
            size: font.size * scale,
            ..font
        }
    }

    /// The shell says how tall a line of its text field is for each font, in the host's points; the
    /// page's measure answers in the unit of its own, the layout's pixels, for the font the kit asks
    /// (the host's size times the display's scale). The line of a font is not in proportion to its
    /// size (Monaco has 16 points at 12.5 and 31 at 25, not 32), so each is its own, and a font that
    /// differs in anything else is another. Not said, or said as what is no height, the kit measures
    /// the line itself.
    #[test]
    fn a_fields_line_is_kept_for_each_font_and_answered_in_the_layouts_pixels() {
        let line = FieldLine::default();
        let (small, large) = (terminal(12.5), terminal(25.0));
        assert_eq!(
            line.in_pixels(&asked(small, 2.0)),
            None,
            "no frame yet: no scale"
        );
        line.begin(2.0);
        assert_eq!(line.in_pixels(&asked(small, 2.0)), None, "not said yet");
        line.set(&small, 16.0, 13.0);
        line.set(&large, 31.0, 25.0);
        assert!(line.knows(&small) && line.knows(&large) && !line.knows(&terminal(13.5)));
        // Two pixels to a point: the line of 16 points is 32 pixels, and the larger font's is not
        // twice that.
        assert_eq!(line.in_pixels(&asked(small, 2.0)), Some(32.0));
        assert_eq!(line.in_pixels(&asked(large, 2.0)), Some(62.0));
        // Another display says its own scale at its next frame, and the same lines are that many
        // pixels.
        line.begin(3.0);
        assert_eq!(line.in_pixels(&asked(small, 3.0)), Some(48.0));
        // What differs in the face, the weight or the italic is another font.
        let bold = Font {
            weight: 700,
            ..small
        };
        let slanted = Font {
            italic: true,
            ..small
        };
        let system = Font {
            family: pencere_view::Family::System,
            ..small
        };
        for other in [bold, slanted, system] {
            assert_eq!(line.in_pixels(&asked(other, 3.0)), None, "{other:?}");
            line.set(&other, 17.0, 14.0);
            assert_eq!(line.in_pixels(&asked(other, 3.0)), Some(51.0), "{other:?}");
        }
        assert_eq!(line.in_pixels(&asked(small, 3.0)), Some(48.0));
        // A box that zooms by the pinch is another size each frame: the table keeps the newest.
        let many = FieldLine::default();
        many.restart(&terminal(12.5), 16.0, 13.0);
        for at in 0..100 {
            many.set(&terminal(30.0 + at as f32), 12.0, 9.0);
        }
        assert!(many.knows(&terminal(129.0)) && !many.knows(&terminal(30.0)));
        assert!(many.knows(&terminal(12.5)), "the page's own stays");
        assert!(many.0.borrow().lines.len() <= MOST_FONTS);
        // What is no height is the same as nothing said.
        for not in [0.0, -3.0, f32::NAN, f32::INFINITY] {
            line.set(&terminal(30.0), not, 9.0);
            assert!(!line.knows(&terminal(30.0)), "{not}");
        }
        // A handle's table is the one the measure reads: what the shell says to one the other hears.
        let said = FieldLine::default();
        let heard = said.clone();
        said.begin(1.0);
        said.set(&small, 20.0, 16.0);
        assert_eq!(heard.in_pixels(&small), Some(20.0));
        // Taken back, a font is measured again.
        said.restart(&large, 31.0, 25.0);
        assert_eq!(heard.in_pixels(&small), None);
    }

    /// Where the words' baseline is in a font's line is kept with the line and answered as it is, in
    /// the layout's pixels (scale 2 and 3), for each font: the number the page's measure gives
    /// `Measure::field_baseline`, which a row on a baseline puts the field by. A baseline the shell
    /// says that cannot be one (not in the line, not a number) is none said, and the line it came
    /// with is still the line; a baseline that changes is news for the layout, as a line is.
    #[test]
    fn a_fields_baseline_is_kept_with_its_line_and_answered_in_the_layouts_pixels() {
        let line = FieldLine::default();
        let (small, large) = (terminal(12.5), terminal(25.0));
        assert_eq!(
            line.baseline_in_pixels(&asked(small, 2.0)),
            None,
            "no frame yet: no scale"
        );
        line.begin(2.0);
        assert_eq!(
            line.baseline_in_pixels(&asked(small, 2.0)),
            None,
            "not said"
        );
        line.set(&small, 16.0, 12.75);
        line.set(&large, 31.0, 24.5);
        assert_eq!(line.baseline_in_pixels(&asked(small, 2.0)), Some(25.5));
        assert_eq!(line.baseline_in_pixels(&asked(large, 2.0)), Some(49.0));
        assert_eq!(line.in_pixels(&asked(small, 2.0)), Some(32.0));
        line.begin(3.0);
        assert_eq!(line.baseline_in_pixels(&asked(small, 3.0)), Some(38.25));
        // The baseline is the line's own: the same size in another face has another.
        let system = Font {
            family: pencere_view::Family::System,
            ..small
        };
        line.set(&system, 17.0, 13.5);
        assert_eq!(line.baseline_in_pixels(&asked(system, 3.0)), Some(40.5));
        assert_eq!(line.baseline_in_pixels(&asked(small, 3.0)), Some(38.25));
        // What cannot be a baseline in this line is none, and the line stays.
        for not in [0.0, -1.0, 20.0, f32::NAN, f32::INFINITY] {
            line.set(&terminal(30.0), 18.0, not);
            assert!(line.knows(&terminal(30.0)), "{not}");
            assert_eq!(line.in_pixels(&asked(terminal(30.0), 3.0)), Some(54.0));
            assert_eq!(
                line.baseline_in_pixels(&asked(terminal(30.0), 3.0)),
                None,
                "{not}"
            );
        }
        // The page's own font, begun again, with a baseline the same way.
        line.restart(&large, 31.0, 0.0);
        assert!(line.knows(&large));
        assert_eq!(line.baseline_in_pixels(&asked(large, 3.0)), None);
        // The page is laid out again for a baseline that moved, as for a line that did, and for no
        // other thing.
        line.restart(&small, 16.0, 13.0);
        line.set(&terminal(13.5), 18.0, 15.0);
        assert!(line.take_changed());
        line.set(&terminal(13.5), 18.0, 15.0);
        assert!(!line.take_changed(), "said as it was");
        line.set(&terminal(13.5), 18.0, 14.0);
        assert!(
            line.take_changed(),
            "the line the same and the baseline moved"
        );
        line.set(&terminal(13.5), 18.0, f32::NAN);
        assert!(line.take_changed(), "a baseline taken back");
        assert_eq!(line.baseline_in_pixels(&asked(terminal(13.5), 3.0)), None);
    }

    /// The layout asks a font in pixels the shell measured in points: at a zoom that is not a whole
    /// number, on a display of any scale, and in a box that scrolls and zooms (its text is the page's
    /// size times a scale that moves continuously), the two come out the one font, which is the line
    /// the shell said, not a miss that would keep the page at the kit's own line.
    #[test]
    fn a_font_the_shell_measured_is_found_by_the_font_the_layout_asks_at_any_zoom_and_scale() {
        for display in [1.0_f32, 2.0, 3.0, 1.5] {
            for zoom in [1.0_f32, 1.1, 1.25, 1.5, 1.7, 2.0, 0.9, 1.0 / 3.0] {
                for size in [10.0_f32, 12.5, 13.5, 15.0, 20.0] {
                    let line = FieldLine::default();
                    line.begin(f64::from(display));
                    // The shell: the page's points times its zoom. The kit: the page's points times
                    // the layout's scale (the display's times the zoom), however it got there.
                    let measured = terminal(size * zoom);
                    line.set(&measured, 17.0, 14.0);
                    let layout = display * zoom;
                    let wanted = terminal(size * layout);
                    let got = line
                        .in_pixels(&wanted)
                        .unwrap_or_else(|| panic!("{size} at zoom {zoom} on {display}: not found"));
                    assert!(
                        (got - 17.0 * display).abs() < 0.01,
                        "{size} at zoom {zoom} on {display}: {got}"
                    );
                }
            }
        }
    }

    /// A line said after the frame was laid out is what the page is laid out again with, once; the
    /// page's own, said as the fields are made or the zoom changes, is not (the page is laid out at
    /// the new zoom by itself), and a line said again as it was is nothing new.
    #[test]
    fn a_line_said_for_a_font_is_taken_once_and_the_pages_own_is_not_news() {
        let line = FieldLine::default();
        let font = terminal(12.5);
        line.restart(&font, 16.0, 13.0);
        line.begin(2.0);
        assert!(!line.take_changed(), "what the page began with");
        assert!(line.knows(&font));
        // The shell measures another font as it makes a field.
        line.set(&terminal(13.5), 18.0, 15.0);
        assert!(line.take_changed());
        assert!(!line.take_changed(), "once");
        line.set(&terminal(13.5), 18.0, 15.0);
        line.set(&terminal(13.5), 18.001, 15.001);
        assert!(!line.take_changed(), "said as it was is nothing new");
        line.set(&terminal(13.5), 19.0, 16.0);
        assert!(line.take_changed(), "a line that changed is");
        // Zoom: every size changed, one is given again, and the others are measured as they come.
        line.restart(&terminal(25.0), 31.0, 25.0);
        assert!(!line.take_changed());
        assert!(!line.knows(&font) && !line.knows(&terminal(13.5)) && line.knows(&terminal(25.0)));
        // What is no height is no line.
        line.restart(&terminal(25.0), 0.0, 20.0);
        assert!(!line.knows(&terminal(25.0)));
    }

    /// The link's build of a frame hands the pane the frame's outline and then what the drive held
    /// for the fields that outline brought (`Painted::held`), and does it after the page is let go
    /// of, not only when the outline changed: what is held can wait for a frame whose outline is the
    /// one the pane has. A source scan: the order is the pane's and needs the pane.
    #[test]
    fn a_frame_tells_the_outline_and_then_what_was_held_for_its_fields_with_the_page_let_go_of() {
        let source = include_str!("page.rs");
        let source = &source[..source
            .find("pub(super) mod tests")
            .expect("the tests follow")];
        // The page's frame is built inside the page's error boundary.
        let wrapper = &source[source
            .find("    fn build(&mut self, cx: &UiContext<'_>)")
            .expect("build")..];
        let wrapper = &wrapper[..wrapper.find("    fn animating(").expect("its end")];
        assert!(
            wrapper.contains("handle\n            .guard(\"a frame\", || self.build_frame(cx))"),
            "{wrapper}"
        );
        let build = &source[source
            .find("    fn build_frame(&mut self, cx: &UiContext<'_>)")
            .expect("the frame")..];
        let build = &build[..build.find("\n    }\n").expect("its end")];
        let told = build
            .find("self.handle.tell_frame(&mut painted)")
            .expect(build);
        assert!(
            told > build
                .find("(list, painted)\n        };")
                .expect("the page is let go of")
        );
        let frame = &source[source.find("    fn tell_frame(").expect("tell_frame")..];
        let frame = &frame[..frame.find("\n    }\n").expect("its end")];
        let outline = frame.find("self.tell_outline(&outline)").expect(frame);
        let held = frame.find("told(painted)").expect(frame);
        assert!(
            outline < held,
            "the outline makes the fields first: {frame}"
        );
        assert!(frame.contains("painted.held.is_empty()"), "{frame}");
    }

    /// What runs for a page in its error boundary: a panic is the page's failure, said once to the
    /// one who watches for it, and nothing of the page runs after — the person's input included —
    /// while the pane takes it down. A call that does not fail answers as it does.
    #[test]
    fn a_panic_in_what_runs_for_a_page_is_its_failure_and_nothing_of_it_runs_after() {
        let rig = PaneRig::open("");
        let handle = rig.handle.clone();
        let said = Rc::new(RefCell::new(Vec::<String>::new()));
        let sink = Rc::clone(&said);
        handle.watch_failure(Box::new(move |words| {
            sink.borrow_mut().push(words.to_owned())
        }));
        assert_eq!(handle.guard("a thing", || 7), Some(7));
        assert!(!handle.failed() && said.borrow().is_empty());

        // The page is borrowed when it panics, as a page's code is: the borrow is let go of.
        let failing = handle.guard("a thing", || {
            let _page = handle.page();
            panic!("boom");
        });
        assert_eq!(failing, None::<()>);
        assert!(handle.failed());
        assert_eq!(said.borrow().len(), 1);
        assert!(
            said.borrow()[0].contains("a thing: boom"),
            "{:?}",
            said.borrow()
        );
        assert!(
            handle.page.try_borrow_mut().is_ok(),
            "the page is not left borrowed"
        );

        // Nothing runs for it now, and it says nothing more.
        let ran = Cell::new(false);
        assert_eq!(
            handle.guard("again", || {
                ran.set(true);
                1
            }),
            None
        );
        handle.set_active(true);
        handle.swipe(1, 0);
        assert!(!ran.get());
        assert_eq!(said.borrow().len(), 1, "told once");
    }

    /// The time of day a page reads is the system's with the person's offset from UTC as the system
    /// has it now, which the sandbox's own answer (UTC) leaves out: what `date` says the offset is,
    /// and a time of day that is now.
    #[test]
    fn a_pages_time_of_day_has_the_persons_offset_from_utc() {
        let told = program_of(None).wall_clock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_secs_f64();
        assert!(
            (told.seconds - now).abs() < 5.0,
            "{} vs {now}",
            told.seconds
        );
        // `date +%z` is the sign, the hours and the minutes of the system's own offset now.
        let said = std::process::Command::new("date")
            .arg("+%z")
            .output()
            .expect("date runs");
        let said = String::from_utf8(said.stdout).expect("text");
        let said = said.trim();
        let sign = if said.starts_with('-') { -1 } else { 1 };
        let hours: i32 = said[1..3].parse().expect("hours");
        let minutes: i32 = said[3..5].parse().expect("minutes");
        assert_eq!(
            told.utc_offset,
            sign * (hours * 3600 + minutes * 60),
            "{said}"
        );
        // Whatever the zone, an offset is within a day of UTC and in whole minutes.
        for unix in [0.0, 1.7e9, 2.0e9] {
            let offset = local_utc_offset(unix);
            assert!(
                offset.abs() <= 14 * 3600 && offset % 60 == 0,
                "{offset} at {unix}"
            );
        }
    }

    /// How the terminal draws its cursor is what a page reads of it, as the person has it now, and
    /// the page is told when it changes and not otherwise: the program reads the slot the pane
    /// changes, `draws` says the soft shadow (the renderer's boxes have one), and nothing is applied
    /// to the page's editors — it is a record to be read, and the page decides.
    #[test]
    fn a_page_reads_how_the_terminal_draws_its_cursor_and_is_told_when_it_changes() {
        use super::super::look::terminal_look;
        use bt_core::{CaretShape, Settings};
        const SOURCE: &str = r#"local told = 0
return {
    render = function()
        local caret = pencere.terminal_look().caret or {}
        local draws = pencere.draws()
        return pencere.div():size_full()
            :child(pencere.text(string.format("look: %s %s %s %s", tostring(caret.shape), tostring(caret.glow), tostring(draws.shadow), tostring(caret.width))))
            :child(pencere.text("told: " .. told))
    end,
    handle = function(event)
        if event.type == "terminal_look" then told = told + 1 end
        return true
    end,
}"#;
        let words = |rig: &PaneRig, prefix: &str| {
            drawn(&rig.list)
                .into_iter()
                .find_map(|words| words.strip_prefix(prefix).map(str::to_owned))
                .unwrap_or_default()
        };
        let look = LookSlot::new(terminal_look(&Settings::default()));
        let mut rig = PaneRig::open_with(SOURCE, look.clone());
        rig.frame(0.0);
        rig.settle(0.0);
        assert_eq!(words(&rig, "look: "), "block 1 true nil");
        assert_eq!(words(&rig, "told: "), "0");
        // The person sets a beam: the pane changes the slot and, since it is a change, tells the page.
        let beam = Settings {
            cursor: CaretShape::Beam,
            ..Settings::default()
        };
        assert!(look.set(terminal_look(&beam)));
        rig.handle.page().terminal_look_changed();
        rig.settle(0.1);
        rig.frame(0.1);
        assert_eq!(words(&rig, "look: "), "bar 1 true nil");
        assert_eq!(words(&rig, "told: "), "1");
        // The width the pane adds (it is no setting) reaches the page in its points.
        let mut wide = terminal_look(&beam);
        wide.caret.width = Some(1.5);
        assert!(look.set(wide));
        rig.handle.page().terminal_look_changed();
        rig.settle(0.2);
        rig.frame(0.2);
        assert_eq!(words(&rig, "look: "), "bar 1 true 1.5");
    }

    /// The keyboard a page reads is the system's own convention: a Mac's on the Mac (the sandbox
    /// says the system this is built for, and the pane has nothing to say against it).
    #[test]
    fn a_pages_keyboard_is_the_systems() {
        let program = program_of(None);
        let expected = if cfg!(target_os = "macos") {
            KeyConvention::Mac
        } else {
            KeyConvention::Linux
        };
        assert_eq!(program.keyboard(), expected);
    }

    /// The time a page reads between frames is the pane's clock, the frames' own (the drive's one
    /// clock).
    #[test]
    fn a_page_reads_the_panes_clock_the_one_its_frames_are_on() {
        fn frames_clock() -> f64 {
            1234.5
        }
        let program = PaneProgram {
            flow: None,
            clock: Arc::new(frames_clock),
            look: LookSlot::default(),
            opens_files: Arc::default(),
        };
        assert_eq!(program.now(), Some(1234.5));
    }

    /// The limit of one message toward the program is the protocol's, held in one place.
    #[test]
    fn a_message_to_the_program_is_held_to_the_protocols_limit() {
        assert_eq!(
            ModuleLimits::default().message,
            bt_core::pencere::MAX_VIEW_MESSAGE
        );
    }

    fn wait(woken: &Receiver<()>) -> bool {
        woken.recv_timeout(Duration::from_secs(30)).is_ok()
    }

    fn woken() -> (impl Fn() + Send + Sync + 'static, Receiver<()>) {
        let (told, woken) = channel();
        let told = std::sync::Mutex::new(told);
        (
            move || {
                let _ = told.lock().unwrap().send(());
            },
            woken,
        )
    }

    fn opening(renderer: &Rc<Renderer>, flow: Option<Flow>) -> Opening {
        // The tests' frames are on no clock a function can read: a reading that is not a number
        // is none (the drive and the sandbox both say so), and the page counts from its frames.
        fn clock() -> f64 {
            f64::NAN
        }
        Opening {
            terminal: None,
            inset: 32.0,
            flow,
            clock,
            renderer: Rc::clone(renderer),
            look: LookSlot::default(),
            opens_files: Arc::default(),
        }
    }

    fn build(page: &mut Box<dyn UiPage>, renderer: &Renderer, theme: &Theme, now: f64) -> UiList {
        page.build(&UiContext {
            renderer,
            size_px: (2000, 1200),
            scale: 2.0,
            theme,
            now,
            reduce_motion: false,
            minimum_contrast: MINIMUM_CONTRAST,
        })
    }

    fn boxes(list: &UiList) -> usize {
        list.items()
            .iter()
            .filter(|item| matches!(item, UiItem::Quad(_)))
            .count()
    }

    /// A script's page through the pane's page on the renderer: the line that stands in for it
    /// until the module hands it out, then its boxes, measured and drawn by the renderer that
    /// made it.
    #[test]
    fn a_scripts_page_is_drawn_through_the_pane() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        let (wake, woken) = woken();
        let (mut page, handle) = script_page(
            Script {
                path: "page.lua".to_owned(),
                source: br#"return { render = function()
                return pencere.div():bg("raised1"):p(8):child(pencere.text("hello")):child(
                    pencere.div():size(20, 20):bg("accent"))
            end }"#
                    .to_vec(),
                bundle: None,
            },
            ModuleLimits::default(),
            opening(&renderer, None),
            wake,
        );
        assert_eq!(boxes(&build(&mut page, &renderer, &theme, 0.0)), 0);
        assert!(wait(&woken), "the script handed out no page");
        let drained = handle.page().drain();
        assert!(drained.redraw && drained.ended.is_none(), "{drained:?}");
        let list = build(&mut page, &renderer, &theme, 0.1);
        assert!(boxes(&list) >= 2, "the two boxes of the page");
    }

    /// What the shell says of its field's line reaches the page's layout: a field of three rows is
    /// three of those lines tall, in the box the kit says of its text (`Field::text`), not three of
    /// the renderer's own. The slot is the handle's, and the measure of the page reads the same.
    #[test]
    fn a_field_of_rows_is_as_tall_as_the_lines_the_shell_says() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        for line in [16.0_f32, 20.0] {
            let (wake, woken) = woken();
            let (mut page, handle) = script_page(
                Script {
                    path: "page.lua".to_owned(),
                    source: br#"return { render = function()
                    return pencere.div():col():child(
                        pencere.div():text_field("notes", "lines", { rows = 3 }):py(6):w(100))
                end }"#
                        .to_vec(),
                    bundle: None,
                },
                ModuleLimits::default(),
                opening(&renderer, None),
                wake,
            );
            handle
                .field_line()
                .restart(&terminal(ZOOM_TEXT), line, line * 0.8);
            build(&mut page, &renderer, &theme, 0.0);
            assert!(wait(&woken), "the script handed out no page");
            handle.page().drain();
            build(&mut page, &renderer, &theme, 0.1);
            let field = handle.page().fields().first().cloned().expect("its field");
            // The frames are at two pixels to a point and the page's own size: the box is the lines
            // in the page's points, and the room is that and the padding above and below.
            assert!(
                (field.text.h - 3.0 * line).abs() < 0.01,
                "three rows of {line} points: the box is {} points tall",
                field.text.h
            );
            assert!(
                (field.rect.h - (3.0 * line + 12.0)).abs() < 0.01,
                "the room is {} points tall",
                field.rect.h
            );
        }
    }

    /// A pane nobody sees is laid out once for a reader (`lay_out_unseen`), and no frame comes for it:
    /// a font of a field the shell measures after that layout is laid out again there, so that what
    /// the reader takes of the page is the page as it is drawn when it is seen.
    #[test]
    fn a_page_laid_out_unseen_has_the_line_of_a_font_the_shell_measured_in_it() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let (wake, woken) = woken();
        let (mut page, handle) = script_page(
            Script {
                path: "page.lua".to_owned(),
                source: br#"return { render = function()
                return pencere.div():text_field("notes", "lines", { rows = 3 }):text_size(13.5):py(6):w(100)
            end }"#
                    .to_vec(),
                bundle: None,
            },
            ModuleLimits::default(),
            opening(&renderer, None),
            wake,
        );
        let line = handle.field_line();
        line.restart(&terminal(ZOOM_TEXT), 16.0, 13.0);
        {
            let line = line.clone();
            handle.watch_outline(Box::new(move |outline| {
                for field in &outline.fields {
                    if !line.knows(&field.font) {
                        line.set(&field.font, 19.0, 15.0);
                    }
                }
            }));
        }
        // Drawn once so that the module hands its page out, then laid out for a reader alone.
        build(&mut page, &renderer, &Theme::BATERI, 0.0);
        assert!(wait(&woken), "the script handed out no page");
        handle.page().drain();
        handle.lay_out_unseen(FrameAt {
            size: (2000, 1200),
            scale: 2.0,
            now: 0.1,
            reduce_motion: false,
        });
        let height = handle
            .page()
            .fields()
            .first()
            .map(|field| field.text.h)
            .expect("its field");
        assert!(
            (height - 57.0).abs() < 0.01,
            "three lines of 19, in the one layout: {height}"
        );
    }

    /// A field in a row that stands its children on one baseline (`items_baseline`) is put where the
    /// shell says its words stand: the line and the baseline the shell says for the field's font, not
    /// the renderer's own for it. A field of lines starts its text at the top of its box, so where the
    /// baseline is in the line moves the field by as much (higher beside a label that stays where it
    /// is), and how tall the line is moves nothing. A field of one line has its line in the middle of
    /// its box, so a taller line puts the baseline higher in the box by half, and the field lower.
    #[test]
    fn a_fields_baseline_in_a_row_is_the_one_the_shell_says_for_its_font() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        let field_top = |kind: &str, line: f32, baseline: f32| -> f32 {
            let (wake, woken) = woken();
            let source = format!(
                r#"return {{ render = function()
                    return pencere.div():row():items_baseline():child(
                        pencere.text("Name"):text_size(40)):child(
                        pencere.div():text_field("name", "{kind}"):text_size(10):h(60):w(100))
                end }}"#
            );
            let (mut page, handle) = script_page(
                Script {
                    path: "page.lua".to_owned(),
                    source: source.into_bytes(),
                    bundle: None,
                },
                ModuleLimits::default(),
                opening(&renderer, None),
                wake,
            );
            handle
                .field_line()
                .restart(&terminal(ZOOM_TEXT), 16.0, 13.0);
            handle.field_line().set(&terminal(10.0), line, baseline);
            build(&mut page, &renderer, &theme, 0.0);
            assert!(wait(&woken), "the script handed out no page");
            handle.page().drain();
            build(&mut page, &renderer, &theme, 0.1);
            let field = handle.page().fields().first().cloned().expect("its field");
            field.rect.y
        };
        // The page's half points: a half either way.
        let near = |got: f32, wanted: f32, what: &str| {
            assert!((got - wanted).abs() <= 0.5, "{what}: {got}, not {wanted}");
        };
        let lines = |line, baseline| field_top("lines", line, baseline);
        let (here, deeper) = (lines(16.0, 9.0), lines(16.0, 13.0));
        near(
            here - deeper,
            4.0,
            "a baseline 4 lower in the line puts a field of lines 4 higher",
        );
        near(
            lines(24.0, 9.0),
            here,
            "a taller line with the baseline where it was moves a field of lines nothing",
        );
        let one = |line, baseline| field_top("line", line, baseline);
        let here = one(16.0, 9.0);
        near(
            here - one(16.0, 13.0),
            4.0,
            "a baseline 4 lower in the line puts a field of one line 4 higher",
        );
        near(
            one(24.0, 9.0) - here,
            4.0,
            "a line 8 taller, in the middle of the box, has its baseline 4 higher in it: the field stands 4 lower",
        );
        // A baseline that is not in the line is none said: the kit works its own out, and the line
        // the shell said is the line.
        near(
            lines(16.0, 30.0),
            lines(16.0, f32::NAN),
            "a baseline outside its line is no baseline",
        );
    }

    /// A field set in a font the shell has not measured is laid out with the kit's own line, and
    /// with the shell's once it has: the shell measures what the frame's outline names as it makes
    /// the fields (`PageHandle::watch_outline`), and the page is laid out again, once. What the
    /// page's default font is has its line before the first frame (the shell seeds it), so an
    /// ordinary page is laid out once. At a zoom the drive's font is the host's points (the page's
    /// times the zoom) and the kit asks in pixels (the display's scale times the zoom), and the
    /// font the shell measured is the one the kit asks for, or the page would keep the kit's line.
    #[test]
    fn a_field_in_a_font_the_shell_has_not_measured_is_laid_out_once_more_with_its_line() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        for zoom in [1.0_f32, 1.5, 0.8] {
            let (wake, woken) = woken();
            let (mut page, handle) = script_page(
                Script {
                    path: "page.lua".to_owned(),
                    source: br#"return { render = function()
                    return pencere.div():col():child(
                        pencere.div():text_field("notes", "lines", { rows = 3 }):text_size(13.5):py(6):w(100))
                    :child(pencere.div():text_field("plain", "lines", { rows = 3 }):py(6):w(100))
                end }"#
                        .to_vec(),
                    bundle: None,
                },
                ModuleLimits::default(),
                opening(&renderer, None),
                wake,
            );
            handle.page().set_zoom(zoom);
            let line = handle.field_line();
            // What the shell does when the page is made: the page's own font.
            line.restart(&terminal(ZOOM_TEXT * zoom), 16.0, 13.0);
            let (told, measured) = (
                Rc::new(Cell::new(0)),
                Rc::new(RefCell::new(Vec::<f32>::new())),
            );
            {
                // What the shell does when the outline is told: the fonts of its fields it has not
                // measured, at the line AppKit would give them.
                let (line, told, measured) = (line.clone(), Rc::clone(&told), Rc::clone(&measured));
                handle.watch_outline(Box::new(move |outline| {
                    if outline.fields.is_empty() {
                        return;
                    }
                    told.set(told.get() + 1);
                    for field in &outline.fields {
                        if !line.knows(&field.font) {
                            measured.borrow_mut().push(field.font.size);
                            line.set(&field.font, 19.0, 15.0);
                        }
                    }
                }));
            }
            build(&mut page, &renderer, &theme, 0.0);
            assert!(wait(&woken), "the script handed out no page");
            handle.page().drain();
            build(&mut page, &renderer, &theme, 0.1);
            let heights = |handle: &PageHandle| -> Vec<f32> {
                handle
                    .page()
                    .fields()
                    .iter()
                    .map(|field| field.text.h)
                    .collect()
            };
            let sizes = || measured.borrow().clone();
            let said = |sizes: Vec<f32>| sizes.len() == 1 && (sizes[0] - 13.5 * zoom).abs() < 0.01;
            // The first layout: the plain field has the shell's line (3 x 16), the 13.5-point one the
            // kit's own, and the shell was told of it and measured the one font, in the host's
            // points.
            let first = heights(&handle);
            assert!(
                (first[1] - 48.0).abs() < 0.01,
                "zoom {zoom}: the page's own font: {first:?}"
            );
            assert!(
                (first[0] - 57.0).abs() > 0.5,
                "zoom {zoom}: not yet the shell's line: {first:?}"
            );
            assert!(
                told.get() == 1 && said(sizes()),
                "zoom {zoom}: {:?}",
                sizes()
            );
            // The next frame lays the page out again with it, and nothing is measured twice.
            build(&mut page, &renderer, &theme, 0.2);
            let second = heights(&handle);
            assert!(
                (second[0] - 57.0).abs() < 0.01,
                "zoom {zoom}: three lines of 19: {second:?}"
            );
            assert!(
                (second[1] - 48.0).abs() < 0.01,
                "zoom {zoom}: the other is as it was: {second:?}"
            );
            assert!(
                told.get() == 2 && said(sizes()),
                "zoom {zoom}: {:?}",
                sizes()
            );
            for now in [0.3, 0.4, 0.5] {
                build(&mut page, &renderer, &theme, now);
            }
            assert_eq!(heights(&handle), second, "zoom {zoom}: it stays");
            assert!(
                told.get() == 2 && measured.borrow().len() == 1,
                "zoom {zoom}: no layout, no measuring more"
            );
        }
    }

    /// The page of a real pane: a program (`demopen --lua-files`) opens a view of two files in a
    /// session of the application, and the page is made from what the session holds — the
    /// script it requires is read through `BundleAssets`, with the type the program gave it.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_script_of_several_files_from_a_real_session_is_drawn_through_the_pane() {
        use crate::child::{SilentWake, wait_until};
        use bt_core::pencere::{Action, ViewOptions};
        use bt_core::{CaretShape, CursorBlink, Osc52, Session, SessionOptions, TerminalOptions};
        use std::collections::HashMap;

        let program = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent()?.parent().map(std::path::Path::to_path_buf))
            .map(|profile| profile.join("examples").join("demopen"))
            .expect("the path of the test binary");
        assert!(
            program.is_file(),
            "the test program is not built: {} (`cargo build -p bt-core --example demopen`, which \
             `make test-heavy` does first)",
            program.display()
        );
        let mut views = ViewOptions::new("bateri-test", "0.0.0");
        views.native_entry_limit = Some(ModuleLimits::default().component as u64);
        let session = Arc::new(
            Session::spawn(
                SessionOptions {
                    command: Some((
                        "/bin/sh".to_owned(),
                        vec![
                            "-c".to_owned(),
                            "set -m; \"$1\" --lua-files".to_owned(),
                            "sh".to_owned(),
                            program.display().to_string(),
                        ],
                    )),
                    working_directory: None,
                    home: None,
                    env: HashMap::new(),
                    cols: 80,
                    rows: 10,
                    cell_px: (9, 18),
                    terminal: TerminalOptions {
                        scrollback: 100,
                        osc52: Osc52::Off,
                        cursor: CaretShape::default(),
                        blink: CursorBlink::default(),
                    },
                    theme: Theme::BATERI,
                    dock: false,
                    cluster: false,
                    initial_input: None,
                    shell_marks: false,
                    pane_uuid: None,
                    hostname: None,
                    replay: None,
                    views: Some(views),
                },
                Arc::new(SilentWake),
            )
            .expect("a session"),
        );
        let mut started = false;
        wait_until("the view to start", || {
            for action in session.take_view_actions() {
                started |= matches!(action, Action::StartView(_));
            }
            started
        });
        // What the pane does with the view it is shown (`TerminalPane::start_view`).
        let entry = session.view_entry().expect("an entry");
        let (_, bytes) = session.serve_view_file(&entry).expect("the entry is held");
        let assets: Arc<dyn Assets> = Arc::new(crate::native_view::BundleAssets::new(&session));
        let script = Script {
            path: entry,
            source: bytes.to_vec(),
            bundle: Some(assets),
        };
        // Asked for a frame (a GPU, if the machine has one, draws it; the module makes the page
        // either way, from the two files).
        if let Ok(renderer) = Renderer::system_default() {
            let renderer = Rc::new(renderer);
            let (wake, woken) = woken();
            let (mut page, handle) = script_page(
                script,
                ModuleLimits::default(),
                opening(&renderer, Some(session.flow())),
                wake,
            );
            let theme = Theme::BATERI;
            assert_eq!(boxes(&build(&mut page, &renderer, &theme, 0.0)), 0);
            assert!(wait(&woken), "the script handed out no page");
            let drained = handle.page().drain();
            assert!(drained.redraw && drained.ended.is_none(), "{drained:?}");
            assert!(boxes(&build(&mut page, &renderer, &theme, 0.1)) >= 2);
        } else {
            eprintln!("no GPU device: the page is not drawn, only started");
            let program = program_of(Some(session.flow()));
            let setup = setup(ModuleLimits::default(), 32.0, program, None, Box::new(Even));
            let mut page = Page::script(script, setup, || {});
            assert!(page.module().flush(Duration::from_secs(30)));
            assert_eq!(page.drain().ended, None);
        }
        session.shutdown();
    }

    /// A session whose pane runs `demopen` with `flag`, in a view of its own.
    fn demopen_session(flag: &str) -> Arc<bt_core::Session> {
        demopen_session_woken(flag, Arc::new(crate::child::SilentWake))
    }

    /// [`demopen_session`] with the wake the pane gives the session.
    fn demopen_session_woken(flag: &str, wake: Arc<dyn bt_core::Wake>) -> Arc<bt_core::Session> {
        demopen_session_offering(flag, wake, None)
    }

    /// [`demopen_session_woken`] for a pane that offers its program the folder `stage` names.
    fn demopen_session_offering(
        flag: &str,
        wake: Arc<dyn bt_core::Wake>,
        stage: Option<bt_core::pencere::StageDir>,
    ) -> Arc<bt_core::Session> {
        demopen_session_with(
            flag,
            wake,
            stage,
            Some(ModuleLimits::default().component as u64),
        )
    }

    /// A session whose pane runs `demopen` with `flag`, its desk opening the views of a script up
    /// to `native_limit` bytes, or none but the web view's when that is `None`.
    fn demopen_session_with(
        flag: &str,
        wake: Arc<dyn bt_core::Wake>,
        stage: Option<bt_core::pencere::StageDir>,
        native_limit: Option<u64>,
    ) -> Arc<bt_core::Session> {
        use bt_core::pencere::ViewOptions;
        use bt_core::{CaretShape, CursorBlink, Osc52, Session, SessionOptions, TerminalOptions};
        use std::collections::HashMap;

        let program = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent()?.parent().map(std::path::Path::to_path_buf))
            .map(|profile| profile.join("examples").join("demopen"))
            .expect("the path of the test binary");
        assert!(
            program.is_file(),
            "the test program is not built: {} (`cargo build -p bt-core --example demopen`, which \
             `make test-heavy` does first)",
            program.display()
        );
        let mut views = ViewOptions::new("bateri-test", "0.0.0");
        views.native_entry_limit = native_limit;
        views.stage = stage;
        Arc::new(
            Session::spawn(
                SessionOptions {
                    command: Some((
                        "/bin/sh".to_owned(),
                        vec![
                            "-c".to_owned(),
                            format!("set -m; \"$1\" {flag}"),
                            "sh".to_owned(),
                            program.display().to_string(),
                        ],
                    )),
                    working_directory: None,
                    home: None,
                    env: HashMap::new(),
                    cols: 80,
                    rows: 10,
                    cell_px: (9, 18),
                    terminal: TerminalOptions {
                        scrollback: 100,
                        osc52: Osc52::Off,
                        cursor: CaretShape::default(),
                        blink: CursorBlink::default(),
                    },
                    theme: Theme::BATERI,
                    dock: false,
                    cluster: false,
                    initial_input: None,
                    shell_marks: false,
                    pane_uuid: None,
                    hostname: None,
                    replay: None,
                    views: Some(views),
                },
                wake,
            )
            .expect("a session"),
        )
    }

    /// A real pane's files beside a view's bundle, end to end: a program (`demopen --files`) opens
    /// a view at the interface that has them, and the page (played here, as the pane does it)
    /// has the program attach a picture and let it go, read a file the person gave and save a copy
    /// to the place the person chose; and a save the view ends in the middle of leaves no part.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_views_files_are_attached_read_and_saved_through_a_real_pane() {
        use crate::child::wait_until;
        use crate::native_view::{GivenFile, ViewFiles};
        use bt_core::Session;
        use bt_core::pencere::{Action, FileGrant};

        let session = demopen_session("--files");
        // What the pane does with the actions of the view: the files do the file jobs and hear
        // what came of them, the page hears the program's words.
        let dir = std::env::temp_dir().join(format!("bateri-views-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let files = Arc::new(ViewFiles::new(
            Arc::new(Arc::downgrade(&session)),
            Arc::new(|_: &std::path::Path| {}),
        ));
        struct Played {
            session: Arc<Session>,
            files: Arc<ViewFiles>,
            started: Option<bt_core::pencere::ViewStart>,
            said: Vec<String>,
            forgotten: Vec<String>,
            picks: Vec<(u32, bool)>,
            saves: Vec<(u32, String)>,
            calls: u32,
        }
        impl Played {
            fn pump(&mut self) {
                for action in self.session.take_view_actions() {
                    match action {
                        Action::StartView(start) => self.started = Some(*start),
                        Action::ToView(text) => self.said.push(text),
                        Action::ForgetFiles(names) => self.forgotten.extend(names),
                        Action::ReadFile {
                            read,
                            handle,
                            offset,
                            length,
                            ..
                        } => self.files.read(read, &handle, offset, length),
                        Action::WriteFile {
                            write,
                            handle,
                            offset,
                            bytes,
                            end,
                        } => self.files.write(write, &handle, offset, bytes, end),
                        Action::AbortWrite { handle } => self.files.abort(&handle),
                        Action::Pick { panel, multiple } => self.picks.push((panel, multiple)),
                        Action::Save { panel, name, .. } => self.saves.push((panel, name)),
                        _ => {}
                    }
                }
            }

            /// The page calls the program and waits for the answer to its call.
            fn ask(&mut self, method: &str, params: &str) -> String {
                self.calls += 1;
                let id = self.calls;
                let text =
                    format!(r#"{{"call":{{"id":{id},"method":"{method}","params":{params}}}}}"#);
                assert!(self.session.module_message(&text), "the view is open");
                let wanted = format!(r#""response":{{"id":{id},"#);
                let mut answer = None;
                wait_until(&format!("the answer to {method}"), || {
                    self.pump();
                    answer = self
                        .said
                        .iter()
                        .find(|text| text.contains(&wanted))
                        .cloned();
                    answer.is_some()
                });
                answer.expect("an answer")
            }
        }
        let mut played = Played {
            session: Arc::clone(&session),
            files: Arc::clone(&files),
            started: None,
            said: Vec::new(),
            forgotten: Vec::new(),
            picks: Vec::new(),
            saves: Vec::new(),
            calls: 0,
        };
        wait_until("the view to start", || {
            played.pump();
            played.started.is_some()
        });
        let start = played.started.take().expect("a start");
        assert_eq!(start.kind, bt_core::pencere::ViewKind::Lua);
        assert_eq!(start.version, "0.2", "the interface that has files");
        let entry = session.view_entry().expect("an entry");
        let (_, entry_bytes) = session.serve_view_file(&entry).expect("the entry is held");
        let assets = crate::native_view::BundleAssets::new(&session).with_files(Arc::clone(&files));

        // A picture the program attaches is drawn by its name and by no other, and not once the
        // program lets it go.
        let attached = played.ask("attach", r#"{"text":"a picture"}"#);
        let name = attached
            .split(r#""name":""#)
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("a name")
            .to_owned();
        assert!(name.starts_with("sha256:"), "{attached}");
        assert_eq!(assets.read(&name).as_deref(), Some(&b"a picture"[..]));
        // The bundle's own file is a file of the manifest and no `sha256:` name is its path: a
        // digest nothing attached is no file, though the session's store holds it.
        let held = format!("sha256:{}", bt_core::pencere::Digest::of(&entry_bytes));
        assert_eq!(assets.read(&held), None);
        assert_eq!(assets.read(&entry).as_deref(), Some(&entry_bytes[..]));
        played.ask("detach", &format!(r#"{{"name":"{name}"}}"#));
        wait_until("the name to be forgotten", || {
            played.pump();
            played.forgotten.contains(&name)
        });
        assert_eq!(assets.read(&name), None);

        // A file the person gave: drawn by `file:` and its handle, read by its handle in pieces.
        let given = dir.join("given.txt");
        std::fs::write(&given, b"hello, world").expect("a file");
        let source = GivenFile::of(&given).expect("a source");
        let handle = session
            .grant_file(&FileGrant { size: source.size })
            .expect("a handle");
        files.keep_given(&handle, source);
        assert_eq!(
            assets.read(&format!("file:{handle}")).as_deref(),
            Some(&b"hello, world"[..])
        );
        assert_eq!(assets.read(&format!("file:{}", "0".repeat(32))), None);
        let first = played.ask(
            "read",
            &format!(r#"{{"handle":"{handle}","offset":0,"length":5}}"#),
        );
        assert!(first.contains(r#""text":"hello""#), "{first}");
        let rest = played.ask(
            "read",
            &format!(r#"{{"handle":"{handle}","offset":5,"length":100}}"#),
        );
        assert!(rest.contains(r#""text":", world""#), "{rest}");
        // The file changes: the program is told it is gone, and the page draws nothing of it.
        std::fs::write(&given, b"changed, and longer").expect("a file");
        let gone = played.ask(
            "read",
            &format!(r#"{{"handle":"{handle}","offset":0,"length":5}}"#),
        );
        assert!(gone.contains(r#""code":"gone""#), "{gone}");
        assert_eq!(assets.read(&format!("file:{handle}")), None);

        // A place the person chose: written to a part, and given its name when the last is in.
        let saved = dir.join("saved.txt");
        let place = session.grant_save().expect("a handle");
        files.keep_save(&place, saved.clone());
        let first = played.ask(
            "write",
            &format!(r#"{{"handle":"{place}","offset":0,"text":"saved ","end":false}}"#),
        );
        assert!(!first.contains(r#""error""#), "{first}");
        let last = played.ask(
            "write",
            &format!(r#"{{"handle":"{place}","offset":6,"text":"text","end":true}}"#),
        );
        assert!(!last.contains(r#""error""#), "{last}");
        wait_until("the file to have its name", || {
            std::fs::read(&saved).is_ok_and(|bytes| bytes == b"saved text")
        });
        let parts = |dir: &std::path::Path| {
            std::fs::read_dir(dir)
                .expect("the directory")
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".pencere-part")
                })
                .count()
        };
        assert_eq!(parts(&dir), 0);

        // What the pane tells the page of a drop: a handle for each file, with the path where the
        // program reads what the person does, and a folder with a handle of its own.
        let dropped = dir.join("dropped.txt");
        std::fs::write(&dropped, b"dropped").expect("a file");
        let folder = dir.join("folder");
        std::fs::create_dir(&folder).expect("a folder");
        let guess = |_: &std::path::Path| "text/plain".to_owned();
        let paths = [dropped.clone(), folder.clone(), dir.join("missing")];
        let entries = crate::native_view::entries_given(&session, &files, &paths, true, &guess);
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0].name, "dropped.txt");
        assert_eq!((entries[0].size, entries[0].folder), (7, false));
        assert_eq!(entries[0].media_type, "text/plain");
        assert_eq!(
            entries[0].path.as_deref(),
            Some(dropped.to_str().expect("a path"))
        );
        // A folder has a handle too, now that the program is offered `folder-read`: it lists the folder
        // and reads the files in it (`a_folder_the_person_gave_comes_in_...`), where a program that
        // asked for no such thing is told none (`a_session_with_no_view_that_has_files_is_given_no_handle`).
        assert!(
            entries[1].folder && entries[1].handle.is_some(),
            "{entries:?}"
        );
        let dropped_handle = entries[0].handle.clone().expect("a handle");
        let read = played.ask(
            "read",
            &format!(r#"{{"handle":"{dropped_handle}","offset":0,"length":100}}"#),
        );
        assert!(read.contains(r#""text":"dropped""#), "{read}");
        // In a remote session the program does not read the person's files: no path is told.
        let remote = crate::native_view::entries_given(&session, &files, &paths, false, &guess);
        assert!(
            remote.iter().all(|entry| entry.path.is_none()),
            "{remote:?}"
        );
        // The place the person chose, as the page is told of it.
        let copy = dir.join("copy.txt");
        let saving =
            crate::native_view::place_saved(&session, &files, copy.clone()).expect("a place");
        assert_eq!(saving.name, "copy.txt");
        played.ask(
            "write",
            &format!(
                r#"{{"handle":"{}","offset":0,"text":"a copy","end":true}}"#,
                saving.handle
            ),
        );
        wait_until("the copy to have its name", || {
            std::fs::read(&copy).is_ok_and(|bytes| bytes == b"a copy")
        });

        // The panels the page asks for (what the pane's `Host::panel` calls): the session says
        // when to show one, holds the page to one at a time, and takes another once it is gone.
        session.module_pick(true);
        played.pump();
        let (panel, multiple) = played.picks[0];
        assert!(multiple && played.picks.len() == 1, "{:?}", played.picks);
        session.module_save("a.txt", Some("text/plain"));
        played.pump();
        assert!(played.saves.is_empty(), "a second panel while one is up");
        session.panel_closed(panel);
        session.module_save("a.txt", Some("text/plain"));
        played.pump();
        assert_eq!(played.saves.len(), 1, "{:?}", played.saves);
        assert_eq!(played.saves[0].1, "a.txt");
        session.panel_closed(played.saves[0].0);

        // What an application is promised of a drag out of the view: a place for each file it asks
        // for, which the program writes as it writes the Save panel's, named once, and kept as a
        // promise the application hears the end of.
        let view = session.view_id().expect("a view runs");
        let promise = || {
            let (sender, receiver) = std::sync::mpsc::channel();
            let settle = crate::native_view::Settle::new(move |ending| {
                let _ = sender.send(ending);
            });
            (settle, receiver)
        };
        let landed = dir.join("landed.txt");
        let (settle, landed_end) = promise();
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "../other/landed.txt",
            landed.clone(),
            6,
            settle,
        )
        .expect("a place");
        assert_eq!(
            place.name, "landed.txt",
            "the name is one part of the view's"
        );
        let wrote = played.ask(
            "write",
            &format!(
                r#"{{"handle":"{}","offset":0,"text":"landed","end":true}}"#,
                place.handle
            ),
        );
        assert!(!wrote.contains(r#""error""#), "{wrote}");
        assert_eq!(
            landed_end
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            crate::native_view::Ending::Done
        );
        assert_eq!(std::fs::read(&landed).expect("the file"), b"landed");
        // Kept: it cannot be given up, and the program is not told it was.
        assert!(!crate::native_view::give_up_place(
            &session,
            &files,
            &place.handle,
            crate::native_view::Ending::Cancelled,
        ));
        // The name of a place that is taken (a file is at it): the program sends as it did, with
        // `write` messages and no folder offered, and the file is given the next free name, which
        // the application hears as the file kept; what was there stays.
        let (settle, again_end) = promise();
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "landed.txt",
            landed.clone(),
            5,
            settle,
        )
        .expect("a place");
        let wrote = played.ask(
            "write",
            &format!(
                r#"{{"handle":"{}","offset":0,"text":"again","end":true}}"#,
                place.handle
            ),
        );
        assert!(!wrote.contains(r#""error""#), "{wrote}");
        assert_eq!(
            again_end
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            crate::native_view::Ending::Done
        );
        assert_eq!(std::fs::read(&landed).expect("the file"), b"landed");
        assert_eq!(
            std::fs::read(dir.join("landed 2.txt")).expect("the file"),
            b"again"
        );
        assert_eq!(parts(&dir), 0);
        // A file that is not as long as the view said: the program is told on its last write, the
        // promise fails and nothing is left.
        let short = dir.join("short.txt");
        let (settle, short_end) = promise();
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "short.txt",
            short.clone(),
            10,
            settle,
        )
        .expect("a place");
        let wrote = played.ask(
            "write",
            &format!(
                r#"{{"handle":"{}","offset":0,"text":"12345","end":true}}"#,
                place.handle
            ),
        );
        assert!(wrote.contains(r#""code":"io""#), "{wrote}");
        assert!(matches!(
            short_end
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            crate::native_view::Ending::Failed(_)
        ));
        assert!(!short.exists());
        assert_eq!(parts(&dir), 0);
        // A place the terminal gives up before the program has sent it: the promise is cancelled,
        // and what the program sends after is refused and written nowhere.
        let given_up = dir.join("given-up.txt");
        let (settle, given_up_end) = promise();
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "given-up.txt",
            given_up.clone(),
            4,
            settle,
        )
        .expect("a place");
        assert!(crate::native_view::give_up_place(
            &session,
            &files,
            &place.handle,
            crate::native_view::Ending::Cancelled,
        ));
        assert_eq!(
            given_up_end
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            crate::native_view::Ending::Cancelled
        );
        let refused = played.ask(
            "write",
            &format!(
                r#"{{"handle":"{}","offset":0,"text":"late","end":true}}"#,
                place.handle
            ),
        );
        assert!(refused.contains(r#""code":"handle""#), "{refused}");
        assert!(!given_up.exists());
        assert_eq!(parts(&dir), 0);

        // A save the view ends in the middle of leaves no part: the session tells the pane to
        // give it up.
        let unfinished = dir.join("unfinished.txt");
        let place = session.grant_save().expect("a handle");
        files.keep_save(&place, unfinished.clone());
        played.ask(
            "write",
            &format!(r#"{{"handle":"{place}","offset":0,"text":"half","end":false}}"#),
        );
        wait_until("the part to be written", || {
            played.pump();
            parts(&dir) == 1
        });
        session.close_view();
        wait_until("the part to be given up", || {
            played.pump();
            parts(&dir) == 0
        });
        assert!(!unfinished.exists());
        // And what the view had attached or been given is nothing once it is over.
        assert_eq!(assets.read(&format!("file:{handle}")), None);
        // An application that asks for a file of the drag of a view that has ended is made no
        // place: its promise fails, and a view that runs in its place never writes the file.
        let (settle, late_end) = promise();
        assert_eq!(
            crate::native_view::place_dropped(
                &session,
                &files,
                view,
                "late.txt",
                dir.join("late.txt"),
                1,
                settle,
            ),
            None
        );
        assert!(matches!(
            late_end
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            crate::native_view::Ending::Failed(_)
        ));
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The files a person gives a view, each received by the program into a place of its own
    /// (`demopen --files`, `receive`: two reads out at a time, as an app that takes a drop does),
    /// with the session woken as a pane is: the pane takes what the session has for it when it is
    /// told so, and not otherwise. A file of more than one piece (1 MiB) was never received: the
    /// refusal of the read past its end, which the program asks while the second piece is on its
    /// way, was written between that piece's chunks, and a program drops a message that has a
    /// frame of the protocol between its chunks.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_file_of_more_than_a_piece_is_received_through_a_real_pane() {
        use crate::child::{SilentWake, wait_until};
        use crate::native_view::{GivenFile, ViewFiles};
        use bt_core::pencere::{Action, FileGrant};
        use std::sync::atomic::{AtomicBool, Ordering};

        /// What a pane does with `view_changed`: a flag, and the take on its own turn.
        #[derive(Default)]
        struct PaneWake {
            pending: Arc<AtomicBool>,
            quiet: SilentWake,
        }
        impl bt_core::Wake for PaneWake {
            fn wake(&self) {}
            fn child_exit(&self, code: Option<i32>) {
                self.quiet.child_exit(code);
            }
            fn copy_to_clipboard(&self, text: String) {
                self.quiet.copy_to_clipboard(text);
            }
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
                self.pending.store(true, Ordering::Release);
            }
        }

        let wake = PaneWake::default();
        let pending = Arc::clone(&wake.pending);
        let session = demopen_session_woken("--files", Arc::new(wake));
        let dir = std::env::temp_dir().join(format!("bateri-views-receive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let files = Arc::new(ViewFiles::new(
            Arc::new(Arc::downgrade(&session)),
            Arc::new(|_: &std::path::Path| {}),
        ));
        let mut started = false;
        let mut said: Vec<String> = Vec::new();
        // The pane's turn: only when it was told, and the flag goes down before the take.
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
        wait_until("the view to start", || {
            turn(&mut said, &mut started);
            started
        });

        // A small one, then ones that are two pieces and a part, each into a place of its own.
        let sizes = [5, (1 << 20) + 451_424, 3 << 20, 1 << 20];
        for (index, size) in sizes.into_iter().enumerate() {
            let id = index + 1;
            let source = dir.join(format!("given-{id}"));
            let content: Vec<u8> = (0..size)
                .map(|at| u8::try_from(at % 251).unwrap_or(0))
                .collect();
            std::fs::write(&source, &content).expect("a file");
            let given = GivenFile::of(&source).expect("a source");
            let handle = session
                .grant_file(&FileGrant { size: given.size })
                .expect("a handle");
            files.keep_given(&handle, given);
            let into = dir.join(format!("received-{id}"));
            let request = format!(
                r#"{{"call":{{"id":{id},"method":"receive","params":{{"handle":"{handle}","to":"{}"}}}}}}"#,
                into.display()
            );
            assert!(session.module_message(&request), "the view is open");
            let wanted = format!(r#""response":{{"id":{id},"#);
            let since = std::time::Instant::now();
            while !said.iter().any(|text| text.contains(&wanted)) {
                turn(&mut said, &mut started);
                assert!(
                    since.elapsed() < std::time::Duration::from_secs(20),
                    "{size} bytes were not received"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                std::fs::read(&into).is_ok_and(|bytes| bytes == content),
                "{size} bytes, as they were given"
            );
        }
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder the person gave a real pane's program (`demopen --files`, `receive_folder`) comes in
    /// listed and read through the stream where the program cannot show it reads the person's disk,
    /// through the pipes of the folder the pane offers where it is offered one and has no path,
    /// and from the path (nothing crossing the terminal) where it can prove the path is its own: the
    /// three trees are the folder, what cannot be given (a pipe of the system) is said to be left
    /// out and a link is a link. A `forget` of the folder while a file of it is being read leaves no
    /// part, no folder and no row behind.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_the_person_gave_comes_in_listed_and_read_or_by_the_pipes_or_by_its_path_and_a_forget_leaves_nothing()
     {
        use crate::child::{SilentWake, wait_until};
        use crate::native_view::{ViewFiles, entries_given};
        use crate::stage::{Offered, prepare_here};
        use bt_core::Session;
        use bt_core::pencere::Action;
        use std::os::unix::fs::{FileTypeExt, symlink};

        let dir = std::env::temp_dir().join(format!("bateri-views-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let folder = prepare_here(&dir.join("home"), "c148d55a")
            .or_else(|_| {
                std::fs::create_dir_all(dir.join("home"))?;
                prepare_here(&dir.join("home"), "c148d55a")
            })
            .expect("a folder");
        let offered = Offered::here(&folder).expect("an offer");

        /// The pane's side: what the session asks of it, done as the pane does it.
        struct Played {
            session: Arc<Session>,
            files: Arc<ViewFiles>,
            started: bool,
            said: Vec<String>,
            in_the_stream: u32,
            staged: u32,
            listed: u32,
            opened: u32,
            /// The reads kept back, as a disk that is slow does.
            hold: bool,
            held: Vec<(u32, String, u64, u64)>,
            let_go: Vec<String>,
        }
        impl Played {
            fn pump(&mut self) {
                for action in self.session.take_view_actions() {
                    match action {
                        Action::StartView(_) => self.started = true,
                        Action::ToView(text) => self.said.push(text),
                        Action::ReadFile {
                            read,
                            handle,
                            offset,
                            length,
                            ..
                        } => {
                            self.in_the_stream += 1;
                            if self.hold {
                                self.held.push((read, handle, offset, length));
                            } else {
                                self.files.read(read, &handle, offset, length);
                            }
                        }
                        Action::StageFile {
                            stage,
                            handle,
                            offset,
                            pipe,
                            ..
                        } => {
                            self.staged += 1;
                            self.files.stage(stage, &handle, offset, &pipe);
                        }
                        Action::Unstage { transfer } => self.files.unstage(transfer),
                        Action::ListFolder {
                            list,
                            folder,
                            budget,
                        } => {
                            self.listed += 1;
                            self.files.list_folder(list, &folder, budget);
                        }
                        Action::OpenInFolder {
                            open,
                            folder,
                            parts,
                            file,
                        } => {
                            self.opened += 1;
                            self.files.open_in_folder(open, &folder, parts, &file);
                        }
                        Action::LetGo { handles } => {
                            self.files.let_go(&handles);
                            self.let_go.extend(handles);
                        }
                        _ => {}
                    }
                }
            }

            fn call(&mut self, id: u32, method: &str, params: &str) {
                let text =
                    format!(r#"{{"call":{{"id":{id},"method":"{method}","params":{params}}}}}"#);
                assert!(self.session.module_message(&text), "the view is open");
            }

            fn answer(&mut self, id: u32) -> String {
                let wanted = format!(r#""response":{{"id":{id},"#);
                let since = std::time::Instant::now();
                loop {
                    self.pump();
                    if let Some(text) = self.said.iter().find(|text| text.contains(&wanted)) {
                        return text.clone();
                    }
                    assert!(
                        since.elapsed() < std::time::Duration::from_secs(60),
                        "no answer to call {id}: said {:?}, stream {}, staged {}, listed {}, opened {}",
                        self.said,
                        self.in_the_stream,
                        self.staged,
                        self.listed,
                        self.opened
                    );
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
        let start = |offering: bool| -> Played {
            let stage = offering.then(|| offered.dir.clone());
            let session = demopen_session_offering("--files", Arc::new(SilentWake), stage);
            let mut files = ViewFiles::new(
                Arc::new(Arc::downgrade(&session)),
                Arc::new(|_: &std::path::Path| {}),
            );
            if offering {
                files = files.with_way(offered.way.clone());
            }
            let mut played = Played {
                session,
                files: Arc::new(files),
                started: false,
                said: Vec::new(),
                in_the_stream: 0,
                staged: 0,
                listed: 0,
                opened: 0,
                hold: false,
                held: Vec::new(),
                let_go: Vec::new(),
            };
            wait_until("the view to start", || {
                played.pump();
                played.started
            });
            played
        };
        // The folder: files, a folder that is empty, a link and a pipe of the system.
        let content = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|at| u8::try_from((at * 7 + at / 251) % 256).unwrap_or(0))
                .collect()
        };
        let source = dir.join("given");
        std::fs::create_dir_all(source.join("sub/empty")).expect("folders");
        std::fs::write(source.join("a.txt"), b"hello").expect("a file");
        std::fs::write(source.join("sub/big.bin"), content((2 << 20) + 1234)).expect("a file");
        symlink("big.bin", source.join("sub/alias")).expect("a link");
        let fifo =
            std::ffi::CString::new(source.join("pipe").to_str().expect("a path")).expect("a name");
        // SAFETY: a NUL-terminated path that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        /// What a tree is: its entries by path, a file with its length and a sum of its bytes, a
        /// link with its target; what is neither is not in it.
        fn snapshot(root: &std::path::Path) -> Vec<String> {
            fn walk(at: &std::path::Path, root: &std::path::Path, into: &mut Vec<String>) {
                let mut names: Vec<_> = std::fs::read_dir(at)
                    .expect("a folder")
                    .filter_map(Result::ok)
                    .collect();
                names.sort_by_key(std::fs::DirEntry::file_name);
                for entry in names {
                    let path = entry.path();
                    let shown = path
                        .strip_prefix(root)
                        .expect("inside")
                        .display()
                        .to_string();
                    let kind = entry.file_type().expect("a type");
                    if kind.is_symlink() {
                        let target = std::fs::read_link(&path).expect("a link");
                        into.push(format!("link {shown} -> {}", target.display()));
                    } else if kind.is_dir() {
                        into.push(format!("folder {shown}"));
                        walk(&path, root, into);
                    } else if kind.is_file() {
                        let bytes = std::fs::read(&path).expect("a file");
                        let sum = bytes.iter().fold(0u64, |sum, byte| {
                            sum.wrapping_mul(31).wrapping_add(u64::from(*byte))
                        });
                        into.push(format!("file {shown} {} {sum}", bytes.len()));
                    } else {
                        assert!(kind.is_fifo(), "only a pipe is neither");
                    }
                }
            }
            let mut into = Vec::new();
            walk(root, root, &mut into);
            into
        }
        let wanted = snapshot(&source);
        assert_eq!(wanted.len(), 5, "{wanted:?}");
        let parts_left = || -> usize {
            std::fs::read_dir(&dir)
                .expect("the directory")
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".pencere-part")
                })
                .count()
        };
        let give = |played: &Played, local: bool| -> String {
            let entries = entries_given(
                &played.session,
                &played.files,
                std::slice::from_ref(&source),
                local,
                &|_| String::new(),
            );
            let entry = entries.first().expect("an entry");
            assert!(entry.folder, "a folder");
            assert_eq!(
                entry.path.is_some(),
                local,
                "the path is the program's only if local"
            );
            entry.handle.clone().expect("a handle for the folder")
        };

        // No folder to prove the path by: the folder is listed and its files read, in the stream.
        {
            let mut played = start(false);
            let handle = give(&played, false);
            let into = dir.join("stageless");
            played.call(
                1,
                "receive_folder",
                &format!(r#"{{"handle":"{handle}","to":"{}"}}"#, into.display()),
            );
            let answer = played.answer(1);
            assert!(answer.contains(r#""files":2"#), "{answer}");
            assert!(answer.contains(r#""links":1"#), "{answer}");
            assert!(answer.contains(r#""path":"pipe""#), "{answer}");
            assert!(answer.contains(r#""reason":"Special""#), "{answer}");
            assert_eq!(snapshot(&into), wanted);
            assert!(
                played.listed >= 1 && played.opened == 2,
                "listed and opened"
            );
            assert!(played.in_the_stream >= 1, "the bytes were read");
            assert_eq!(played.staged, 0, "no pipe");
            assert_eq!(parts_left(), 0);
        }

        // The pane offers the program a folder and the program is no path: the files come through
        // the pipes, the same tree.
        {
            let mut played = start(true);
            let handle = give(&played, false);
            let into = dir.join("piped");
            played.call(
                1,
                "receive_folder",
                &format!(r#"{{"handle":"{handle}","to":"{}"}}"#, into.display()),
            );
            let answer = played.answer(1);
            assert!(answer.contains(r#""files":2"#), "{answer}");
            assert_eq!(snapshot(&into), wanted);
            assert!(played.staged >= 1, "the bytes came by a pipe");
            assert_eq!(played.in_the_stream, 0, "none in the stream");
            assert_eq!(parts_left(), 0);
        }

        // The program can prove the path is its own: nothing of the folder crosses the terminal.
        {
            let mut played = start(true);
            let handle = give(&played, true);
            let into = dir.join("copied");
            played.call(
                1,
                "receive_folder",
                &format!(
                    r#"{{"handle":"{handle}","to":"{}","path":"{}"}}"#,
                    into.display(),
                    source.display()
                ),
            );
            let answer = played.answer(1);
            assert!(answer.contains(r#""files":2"#), "{answer}");
            assert_eq!(snapshot(&into), wanted);
            assert_eq!(
                (
                    played.listed,
                    played.opened,
                    played.staged,
                    played.in_the_stream
                ),
                (0, 0, 0, 0),
                "nothing crossed"
            );
            assert_eq!(parts_left(), 0);
        }

        // A `forget` of the folder while a file of it is being read: the program's read is
        // refused, the folder is not named, no part is left and the pane holds nothing of it.
        {
            let mut played = start(false);
            let handle = give(&played, false);
            assert_eq!(played.files.rows(), 1, "the folder");
            let into = dir.join("forgotten");
            played.hold = true;
            played.call(
                1,
                "receive_folder",
                &format!(r#"{{"handle":"{handle}","to":"{}"}}"#, into.display()),
            );
            wait_until("a read to be out", || {
                played.pump();
                !played.held.is_empty()
            });
            played.call(2, "forget", &format!(r#"{{"handle":"{handle}"}}"#));
            let answer = played.answer(1);
            assert!(answer.contains(r#""error""#), "{answer}");
            let _ = played.answer(2);
            wait_until("the pane to hold nothing of the folder", || {
                played.pump();
                played.files.rows() == 0
            });
            assert!(!into.exists(), "no folder");
            assert_eq!(parts_left(), 0);
            // The reads that were out are answered when the disk gets to them, to a session that
            // ignores them.
            for (read, handle, offset, length) in std::mem::take(&mut played.held) {
                played.files.read(read, &handle, offset, length);
            }
            played.hold = false;
            played.pump();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bytes of a file through the folder the pane offers its program, both ways, with a real
    /// program (`demopen --files`, built on pencere's program library): the file a person gave is
    /// received and a file of the program's is saved to the place the person chose, **and not a
    /// byte of either goes through the stream** (the session asks the pane for no `read` and no
    /// `write`), the folder is empty after each, and a transfer the view's end cuts short leaves
    /// no pipe and no part.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_file_crosses_through_the_folder_both_ways_through_a_real_pane_and_no_byte_is_in_the_stream()
     {
        use crate::child::{SilentWake, wait_until};
        use crate::native_view::{GivenFile, ViewFiles};
        use crate::stage::{MARKER, Offered, prepare_here};
        use bt_core::Session;
        use bt_core::pencere::{Action, FileGrant};

        let dir = std::env::temp_dir().join(format!("bateri-views-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let folder = prepare_here(&dir.join("home"), "c148d55a")
            .or_else(|_| {
                std::fs::create_dir_all(dir.join("home"))?;
                prepare_here(&dir.join("home"), "c148d55a")
            })
            .expect("a folder");
        let offered = Offered::here(&folder).expect("an offer");
        let session =
            demopen_session_offering("--files", Arc::new(SilentWake), Some(offered.dir.clone()));
        let files = Arc::new(
            ViewFiles::new(
                Arc::new(Arc::downgrade(&session)),
                Arc::new(|_: &std::path::Path| {}),
            )
            .with_way(offered.way.clone()),
        );

        /// The pane's side: what the session asks of it, done as the pane does it, with a count
        /// of what asked for bytes in the stream.
        struct Played {
            session: Arc<Session>,
            files: Arc<ViewFiles>,
            started: bool,
            said: Vec<String>,
            in_the_stream: u32,
            staged: u32,
            fetched: u32,
            unstaged: u32,
        }
        impl Played {
            fn pump(&mut self) {
                for action in self.session.take_view_actions() {
                    match action {
                        Action::StartView(_) => self.started = true,
                        Action::ToView(text) => self.said.push(text),
                        Action::ReadFile {
                            read,
                            handle,
                            offset,
                            length,
                            ..
                        } => {
                            self.in_the_stream += 1;
                            self.files.read(read, &handle, offset, length);
                        }
                        Action::WriteFile {
                            write,
                            handle,
                            offset,
                            bytes,
                            end,
                        } => {
                            self.in_the_stream += 1;
                            self.files.write(write, &handle, offset, bytes, end);
                        }
                        Action::AbortWrite { handle } => self.files.abort(&handle),
                        Action::StageFile {
                            stage,
                            handle,
                            offset,
                            pipe,
                            ..
                        } => {
                            self.staged += 1;
                            self.files.stage(stage, &handle, offset, &pipe);
                        }
                        Action::FetchFile {
                            fetch,
                            handle,
                            offset,
                            size,
                            pipe,
                        } => {
                            self.fetched += 1;
                            self.files.fetch(fetch, &handle, offset, size, &pipe);
                        }
                        Action::Unstage { transfer } => {
                            self.unstaged += 1;
                            self.files.unstage(transfer);
                        }
                        _ => {}
                    }
                }
            }

            /// The page calls the program; the answer to the call, once it is said.
            fn call(&mut self, id: u32, method: &str, params: &str) {
                let text =
                    format!(r#"{{"call":{{"id":{id},"method":"{method}","params":{params}}}}}"#);
                assert!(self.session.module_message(&text), "the view is open");
            }

            fn answer(&mut self, id: u32) -> String {
                let wanted = format!(r#""response":{{"id":{id},"#);
                let since = std::time::Instant::now();
                loop {
                    self.pump();
                    if let Some(text) = self.said.iter().find(|text| text.contains(&wanted)) {
                        return text.clone();
                    }
                    assert!(
                        since.elapsed() < std::time::Duration::from_secs(60),
                        "no answer to call {id}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
        let mut played = Played {
            session: Arc::clone(&session),
            files: Arc::clone(&files),
            started: false,
            said: Vec::new(),
            in_the_stream: 0,
            staged: 0,
            fetched: 0,
            unstaged: 0,
        };
        wait_until("the view to start", || {
            played.pump();
            played.started
        });
        let content = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|at| u8::try_from((at * 7 + at / 251) % 256).unwrap_or(0))
                .collect()
        };
        let in_folder = || -> Vec<String> {
            std::fs::read_dir(folder.dir())
                .expect("the folder")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name != MARKER)
                .collect()
        };
        let parts = || -> usize {
            std::fs::read_dir(&dir)
                .expect("the directory")
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".pencere-part")
                })
                .count()
        };

        // A file the person gave comes through a pipe, in a few pieces' worth of bytes.
        let source = dir.join("given.bin");
        let body = content((3 << 20) + 4321);
        std::fs::write(&source, &body).expect("a file");
        let given = GivenFile::of(&source).expect("a source");
        let handle = session
            .grant_file(&FileGrant { size: given.size })
            .expect("a handle");
        files.keep_given(&handle, given);
        let into = dir.join("received.bin");
        played.call(
            1,
            "receive",
            &format!(r#"{{"handle":"{handle}","to":"{}"}}"#, into.display()),
        );
        let answer = played.answer(1);
        assert!(
            answer.contains(&format!(r#""size":{}"#, body.len())),
            "{answer}"
        );
        assert!(
            std::fs::read(&into).is_ok_and(|bytes| bytes == body),
            "as it was given"
        );
        assert_eq!(
            (played.staged, played.in_the_stream),
            (1, 0),
            "through the pipe"
        );
        wait_until("the pipe to be gone", || in_folder().is_empty());
        assert_eq!(parts(), 0);

        // A file of the program's goes to the place the person chose, through a pipe.
        let outgoing = dir.join("outgoing.bin");
        let sent = content((2 << 20) + 13);
        std::fs::write(&outgoing, &sent).expect("a file");
        let saved = dir.join("saved.bin");
        let place = session.grant_save().expect("a handle");
        files.keep_save(&place, saved.clone());
        played.call(
            2,
            "send",
            &format!(r#"{{"handle":"{place}","from":"{}"}}"#, outgoing.display()),
        );
        let answer = played.answer(2);
        assert!(
            answer.contains(&format!(r#""size":{}"#, sent.len())),
            "{answer}"
        );
        assert!(
            std::fs::read(&saved).is_ok_and(|bytes| bytes == sent),
            "as it was sent"
        );
        assert_eq!(
            (played.fetched, played.in_the_stream),
            (1, 0),
            "through the pipe"
        );
        wait_until("the pipe to be gone", || in_folder().is_empty());
        assert_eq!(parts(), 0);

        // A file an application asked for of a drag out of the view comes through a pipe too, and
        // where a file is at its name it is given the next free one: the application hears it is
        // kept, the program that it is sent, and what was there stays.
        let view = session.view_id().expect("a view runs");
        let promise = || {
            let (sender, receiver) = std::sync::mpsc::channel();
            let settle = crate::native_view::Settle::new(move |ending| {
                let _ = sender.send(ending);
            });
            (settle, receiver)
        };
        let ended = |receiver: &std::sync::mpsc::Receiver<crate::native_view::Ending>| {
            receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended")
        };
        let landing = dir.join("dropped.bin");
        std::fs::write(&landing, b"the person's own").expect("a file");
        let (settle, kept) = promise();
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "dropped.bin",
            landing.clone(),
            sent.len() as u64,
            settle,
        )
        .expect("a place");
        played.call(
            4,
            "send",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                outgoing.display()
            ),
        );
        let answer = played.answer(4);
        assert!(
            answer.contains(&format!(r#""size":{}"#, sent.len())),
            "{answer}"
        );
        assert_eq!(ended(&kept), crate::native_view::Ending::Done);
        assert_eq!(
            std::fs::read(&landing).expect("the file"),
            b"the person's own"
        );
        assert!(
            std::fs::read(dir.join("dropped 2.bin")).is_ok_and(|bytes| bytes == sent),
            "the next free name"
        );
        assert_eq!(
            (played.fetched, played.in_the_stream),
            (2, 0),
            "through the pipe"
        );
        // A file that is not as long as the view said is told to the program, which is sent no
        // more of it than a pipe asks for; the promise fails and nothing is left.
        let (settle, failed) = promise();
        let short = dir.join("short.bin");
        let place = crate::native_view::place_dropped(
            &session,
            &files,
            view,
            "short.bin",
            short.clone(),
            sent.len() as u64 + 1,
            settle,
        )
        .expect("a place");
        played.call(
            5,
            "send",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                outgoing.display()
            ),
        );
        let answer = played.answer(5);
        assert!(answer.contains(r#""code":"size""#), "{answer}");
        assert!(matches!(
            ended(&failed),
            crate::native_view::Ending::Failed(_)
        ));
        assert!(!short.exists());
        wait_until("the pipe to be gone", || in_folder().is_empty());
        assert_eq!(parts(), 0);

        // The view ends in the middle of a large file: no pipe, no part, and no transfer is left.
        let large = dir.join("large.bin");
        {
            let file = std::fs::File::create(&large).expect("a file");
            file.set_len(512 << 20).expect("a large file");
        }
        let given = GivenFile::of(&large).expect("a source");
        let handle = session
            .grant_file(&FileGrant { size: given.size })
            .expect("a handle");
        files.keep_given(&handle, given);
        let cut = dir.join("cut.bin");
        played.call(
            3,
            "receive",
            &format!(r#"{{"handle":"{handle}","to":"{}"}}"#, cut.display()),
        );
        wait_until("the transfer to begin", || {
            played.pump();
            parts() == 1
                || played
                    .said
                    .iter()
                    .any(|text| text.contains(r#""response":{"id":3,"#))
        });
        session.close_view();
        wait_until("nothing to be left", || {
            played.pump();
            parts() == 0 && in_folder().is_empty() && files.open_transfers() == 0
        });
        // The session asked the pane to take the transfer back, and the file was never whole.
        assert_eq!(played.unstaged, 1);
        assert!(!cut.exists());
        assert_eq!(played.in_the_stream, 0);
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pane's side of a folder a program builds for an application that asked for it: what the
    /// session asks of the pane, done as the pane does it, with a count of what asked for bytes in
    /// the stream and of what went through the pipe.
    struct FolderPane {
        session: Arc<bt_core::Session>,
        files: Arc<crate::native_view::ViewFiles>,
        started: bool,
        said: Vec<String>,
        in_the_stream: u32,
        fetched: u32,
        unstaged: u32,
        made: u32,
        finished: u32,
        aborted: u32,
        calls: u32,
        /// What a program that reads a folder as it is built asked of the pane: the reads in the
        /// stream, the pages, the files opened.
        read: u32,
        staged: u32,
        listed: u32,
        opened: u32,
    }

    impl FolderPane {
        fn new(
            session: &Arc<bt_core::Session>,
            files: &Arc<crate::native_view::ViewFiles>,
        ) -> Self {
            let mut pane = Self {
                session: Arc::clone(session),
                files: Arc::clone(files),
                started: false,
                said: Vec::new(),
                in_the_stream: 0,
                fetched: 0,
                unstaged: 0,
                made: 0,
                finished: 0,
                aborted: 0,
                calls: 0,
                read: 0,
                staged: 0,
                listed: 0,
                opened: 0,
            };
            crate::child::wait_until("the view to start", || {
                pane.pump();
                pane.started
            });
            pane
        }

        fn pump(&mut self) {
            use bt_core::pencere::Action;
            for action in self.session.take_view_actions() {
                match action {
                    Action::StartView(_) => self.started = true,
                    Action::ToView(text) => self.said.push(text),
                    Action::WriteFile {
                        write,
                        handle,
                        offset,
                        bytes,
                        end,
                    } => {
                        self.in_the_stream += 1;
                        self.files.write(write, &handle, offset, bytes, end);
                    }
                    Action::AbortWrite { handle } => self.files.abort(&handle),
                    Action::MakeEntry {
                        make,
                        folder,
                        parts,
                        entry,
                    } => {
                        self.made += 1;
                        self.files.make_entry(make, &folder, parts, entry);
                    }
                    Action::FinishFolder {
                        finish,
                        folder,
                        left,
                    } => {
                        self.finished += 1;
                        self.files.finish_folder(finish, &folder, left);
                    }
                    Action::AbortFolder { folder } => {
                        self.aborted += 1;
                        self.files.abort_folder(&folder);
                    }
                    Action::FetchFile {
                        fetch,
                        handle,
                        offset,
                        size,
                        pipe,
                    } => {
                        self.fetched += 1;
                        self.files.fetch(fetch, &handle, offset, size, &pipe);
                    }
                    Action::Unstage { transfer } => {
                        self.unstaged += 1;
                        self.files.unstage(transfer);
                    }
                    Action::ReadFile {
                        read,
                        handle,
                        offset,
                        length,
                        ..
                    } => {
                        self.read += 1;
                        self.files.read(read, &handle, offset, length);
                    }
                    Action::StageFile {
                        stage,
                        handle,
                        offset,
                        pipe,
                        ..
                    } => {
                        self.staged += 1;
                        self.files.stage(stage, &handle, offset, &pipe);
                    }
                    Action::ListFolder {
                        list,
                        folder,
                        budget,
                    } => {
                        self.listed += 1;
                        self.files.list_folder(list, &folder, budget);
                    }
                    Action::OpenInFolder {
                        open,
                        folder,
                        parts,
                        file,
                    } => {
                        self.opened += 1;
                        self.files.open_in_folder(open, &folder, parts, &file);
                    }
                    Action::LetGo { handles } => self.files.let_go(&handles),
                    _ => {}
                }
            }
        }

        /// As [`Self::answer`], with the pane `other` (the program on the other side of a folder that
        /// crosses) pumped as well: each waits for what the other does.
        fn answer_between(&mut self, id: u32, other: &mut Self) -> String {
            let wanted = format!(r#""response":{{"id":{id},"#);
            let since = std::time::Instant::now();
            loop {
                other.pump();
                self.pump();
                if let Some(text) = self.said.iter().find(|text| text.contains(&wanted)) {
                    return text.clone();
                }
                assert!(
                    since.elapsed() < std::time::Duration::from_secs(120),
                    "no answer to call {id}"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// The page calls the program; the number of the call.
        fn call(&mut self, method: &str, params: &str) -> u32 {
            self.calls += 1;
            let id = self.calls;
            let text = format!(r#"{{"call":{{"id":{id},"method":"{method}","params":{params}}}}}"#);
            assert!(self.session.module_message(&text), "the view is open");
            id
        }

        /// The answer to call `id`, once it is said.
        fn answer(&mut self, id: u32) -> String {
            let wanted = format!(r#""response":{{"id":{id},"#);
            let since = std::time::Instant::now();
            loop {
                self.pump();
                if let Some(text) = self.said.iter().find(|text| text.contains(&wanted)) {
                    return text.clone();
                }
                assert!(
                    since.elapsed() < std::time::Duration::from_secs(60),
                    "no answer to call {id}"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// Pumps until `ready` says it is so.
        fn until(&mut self, message: &str, mut ready: impl FnMut(&mut Self) -> bool) {
            let since = std::time::Instant::now();
            loop {
                self.pump();
                if ready(self) {
                    return;
                }
                assert!(
                    since.elapsed() < std::time::Duration::from_secs(60),
                    "{message}"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// What a tree is, for comparing two: each entry by its path below the root, with what it is
    /// (a folder, a file with its bytes, a link with its target, which is never read).
    fn tree_of(root: &std::path::Path) -> Vec<(String, String)> {
        use std::os::unix::ffi::OsStrExt;
        fn walk(dir: &std::path::Path, rel: &str, into: &mut Vec<(String, String)>) {
            let mut names: Vec<_> = std::fs::read_dir(dir)
                .expect("a folder")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect();
            names.sort();
            for name in names {
                let path = dir.join(&name);
                let here = format!("{rel}/{}", name.to_string_lossy());
                let kind = std::fs::symlink_metadata(&path)
                    .expect("an entry")
                    .file_type();
                if kind.is_symlink() {
                    let target = std::fs::read_link(&path).expect("a link");
                    into.push((
                        here,
                        format!(
                            "link {}",
                            String::from_utf8_lossy(target.as_os_str().as_bytes())
                        ),
                    ));
                } else if kind.is_dir() {
                    into.push((here.clone(), "folder".to_owned()));
                    walk(&path, &here, into);
                } else {
                    let bytes = std::fs::read(&path).expect("a file");
                    let sum = bytes.iter().fold(0u64, |sum, byte| {
                        sum.wrapping_mul(31).wrapping_add(u64::from(*byte))
                    });
                    into.push((here, format!("file {} {sum}", bytes.len())));
                }
            }
        }
        let mut into = Vec::new();
        walk(root, "", &mut into);
        into
    }

    /// The names in `dir`, which nothing but the person's folders are to be among.
    fn names_in(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("a folder")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A tree to send: files of every size the stream cuts in pieces, a name that starts with a dot,
    /// an empty folder, a link that leads nowhere and one that leads outside (neither is read).
    fn make_source(root: &std::path::Path, big: usize) {
        use std::os::unix::fs::symlink;
        let content = |len: usize, seed: usize| -> Vec<u8> {
            (0..len)
                .map(|at| u8::try_from((at * 7 + at / 251 + seed) % 256).unwrap_or(0))
                .collect()
        };
        std::fs::create_dir_all(root.join("deep/er/est")).expect("folders");
        std::fs::create_dir_all(root.join(".hidden")).expect("a folder");
        std::fs::create_dir_all(root.join("empty")).expect("a folder");
        std::fs::write(root.join("a.txt"), b"alpha").expect("a file");
        std::fs::write(root.join("zero.dat"), b"").expect("an empty file");
        std::fs::write(root.join(".hidden/inner.txt"), b"inner").expect("a file");
        std::fs::write(root.join("deep/er/est/big.bin"), content(big, 3)).expect("a file");
        std::fs::write(root.join("deep/er/mid.bin"), content(70_000, 9)).expect("a file");
        symlink("a.txt", root.join("to-a")).expect("a link");
        symlink("/no/such/place/at/all", root.join("to-nowhere")).expect("a link");
    }

    /// A folder an application asked for of a drag out of the view, built by a real program entry by
    /// entry through the stream (`write` messages: no folder is offered the program), end to end:
    /// the tree is the one the program has, named once, the application hears the folder kept; a
    /// name that is taken lands as `name 2` and what was there stays; a folder given up in the
    /// middle leaves nothing and the program is told; and the folder's own place was never named
    /// before it was whole.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_a_real_program_builds_lands_whole_by_write_and_a_given_up_one_leaves_nothing() {
        use crate::native_view::{Ending, Settle, ViewFiles, give_up_place, place_dropped_folder};

        let session = demopen_session("--files");
        let dir = std::env::temp_dir().join(format!("bateri-folders-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (source, out) = (dir.join("source"), dir.join("out"));
        std::fs::create_dir_all(&source).expect("a directory");
        std::fs::create_dir_all(&out).expect("a directory");
        make_source(&source, 600_000);
        let files = Arc::new(ViewFiles::new(
            Arc::new(Arc::downgrade(&session)),
            Arc::new(|_: &std::path::Path| {}),
        ));
        let mut pane = FolderPane::new(&session, &files);
        let view = session.view_id().expect("a view runs");
        let promise = || {
            let (sender, receiver) = std::sync::mpsc::channel();
            let settle = Settle::new(move |ending| {
                let _ = sender.send(ending);
            });
            (settle, receiver)
        };
        let ended = |receiver: &std::sync::mpsc::Receiver<Ending>| {
            receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended")
        };

        // The whole tree lands, named once.
        let (settle, kept) = promise();
        let place =
            place_dropped_folder(&session, &files, view, "photos", out.join("photos"), settle)
                .expect("a place");
        assert_eq!(place.name, "photos");
        let id = pane.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                source.display()
            ),
        );
        let answer = pane.answer(id);
        assert!(
            answer.contains(r#""files":5"#) && answer.contains(r#""links":2"#),
            "{answer}"
        );
        assert_eq!(ended(&kept), Ending::Done);
        assert_eq!(names_in(&out), ["photos"], "and nothing is left beside it");
        assert_eq!(tree_of(&out.join("photos")), tree_of(&source));
        assert!(pane.in_the_stream > 0, "by messages");
        assert_eq!(pane.fetched, 0, "no pipe was offered");
        // Kept: it cannot be given up.
        assert!(!give_up_place(
            &session,
            &files,
            &place.handle,
            Ending::Cancelled
        ));

        // The name is taken: the folder is named `photos 2`, and what was there is as it was.
        let before = tree_of(&out.join("photos"));
        let (settle, again) = promise();
        let place =
            place_dropped_folder(&session, &files, view, "photos", out.join("photos"), settle)
                .expect("a place");
        let id = pane.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                source.display()
            ),
        );
        let answer = pane.answer(id);
        assert!(answer.contains(r#""files":5"#), "{answer}");
        assert_eq!(ended(&again), Ending::Done);
        assert_eq!(names_in(&out), ["photos", "photos 2"]);
        assert_eq!(tree_of(&out.join("photos")), before);
        assert_eq!(tree_of(&out.join("photos 2")), tree_of(&source));

        // The person gives the folder up in the middle: the application hears it did not come,
        // the program is refused what it sends next, and nothing is left, not even the hidden
        // folder the tree was built in.
        let many = dir.join("many");
        std::fs::create_dir_all(&many).expect("a folder");
        for at in 0..400 {
            std::fs::write(many.join(format!("f{at:03}.txt")), format!("file {at}"))
                .expect("a file");
        }
        let (settle, cancelled) = promise();
        let place = place_dropped_folder(&session, &files, view, "many", out.join("many"), settle)
            .expect("a place");
        let id = pane.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                many.display()
            ),
        );
        pane.until("some of the folder to be made", |pane| pane.made >= 20);
        assert!(give_up_place(
            &session,
            &files,
            &place.handle,
            Ending::Cancelled
        ));
        let answer = pane.answer(id);
        assert!(
            answer.contains(r#""error""#),
            "the program is told: {answer}"
        );
        assert_eq!(ended(&cancelled), Ending::Cancelled);
        pane.until("the folder to be thrown away", |pane| {
            pane.aborted >= 1 && names_in(&out) == ["photos", "photos 2"]
        });
        assert_eq!(names_in(&out), ["photos", "photos 2"]);
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder that crosses from the program of one pane to the program of another, both real
    /// (`demopen --files`: `send_folder` and `receive_folder`), **as the first builds it**: the second lists it a
    /// page at a time and reads each file while the first still sends, the tree it gets is the one the first has
    /// (a file larger than the window crossing alone, what the first could not send said to be left out), nothing
    /// is left in the folder of the tree or beside the place, and a folder given up in the middle leaves nothing on
    /// either side and ends both programs.
    ///
    /// The same where each pane offers its program a folder of the terminal's (the real panes do): not a byte of a
    /// file is then in the stream, the bytes cross by the pipes of both, and the files after the one larger than the
    /// window are still let go when the other pane has read it.

    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_crosses_between_two_real_programs_as_it_is_built_and_a_given_up_one_leaves_nothing()
    {
        two_programs_cross_a_folder(false);
    }

    /// See the test above: the pipes.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_crosses_between_two_real_programs_through_the_pipes_of_both_and_the_window_lets_the_next_file_go()
     {
        two_programs_cross_a_folder(true);
    }

    /// A folder of **two small files**, one at its top and one in a folder in it, crosses as the
    /// first builds it: the first is done with all of it before the second has asked for a file.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_crosses_between_two_real_programs_whole() {
        two_programs_cross(false, true, false, Order::Together);
    }

    /// See the test above: the pipes.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_crosses_between_two_real_programs_through_the_pipes_whole() {
        two_programs_cross(true, true, false, Order::Together);
    }

    /// See the test above, where the first is done with the folder before the second asks for it.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_that_is_built_before_it_is_asked_for_crosses_whole() {
        two_programs_cross(false, true, false, Order::SourceFirst);
    }

    /// See the test above: the pipes.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_that_is_built_before_it_is_asked_for_crosses_whole_through_the_pipes()
     {
        two_programs_cross(true, true, false, Order::SourceFirst);
    }

    /// See the test above, where the second asks for the folder first, as a pane's program does.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_that_is_asked_for_before_it_is_built_crosses_whole() {
        two_programs_cross(false, true, false, Order::TargetFirst);
    }

    /// See the test above: the pipes.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_that_is_asked_for_before_it_is_built_crosses_whole_through_the_pipes()
     {
        two_programs_cross(true, true, false, Order::TargetFirst);
    }

    /// The second program is one on a server: the files of the folder are poured to it through the connection as they
    /// come, and a file whose length is not known when the pour begins ends where it does (it ended `gone`).
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_crosses_whole_to_a_program_on_a_server() {
        two_programs_cross(true, true, true, Order::Together);
    }

    /// See the test above, where the first is done with the folder before the second asks for it.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_of_small_files_built_before_it_is_asked_for_crosses_whole_to_a_program_on_a_server()
    {
        two_programs_cross(true, true, true, Order::SourceFirst);
    }

    /// The same of a folder with a file larger than the window, the files after it held until it is read.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_with_a_large_file_crosses_whole_to_a_program_on_a_server() {
        two_programs_cross(true, false, true, Order::Together);
    }

    /// Who of the two programs starts first.
    #[derive(Debug, Clone, Copy)]
    enum Order {
        Together,
        SourceFirst,
        TargetFirst,
    }

    fn two_programs_cross_a_folder(offering: bool) {
        two_programs_cross(offering, false, false, Order::Together);
    }

    /// `served`: the second program is one on a server (its stages go through a connection). `order`: who starts first. `small`: the tree is two files of a few bytes (`ic.txt`, `alt/alt.txt`), nothing larger than
    /// the window, no pipe: the folder is whole in the first program before the second reads.
    fn two_programs_cross(offering: bool, small: bool, served: bool, order: Order) {
        use crate::native_view::{
            Ending, Settle, Tree, ViewFiles, give_up_place, place_relayed_folder,
        };

        use crate::stage::{Offered, prepare_here};

        // The second is a program on a server, whose connection is a real kablo that runs the commands here. It is
        // made before the folder is, so that a test that finds no kablo to start (it returns) leaves nothing behind.
        let here = if served {
            // Each test its own name, short (a socket's path has a limit): the tests of a run go side by side, and
            // a ground by a name that is taken is made again, under the feet of the one that has it.
            let name = format!(
                "two-srv-{}{}",
                if small { 's' } else { 'l' },
                match order {
                    Order::Together => 't',
                    Order::SourceFirst => 's',
                    Order::TargetFirst => 'f',
                }
            );
            let Some(here) = crate::kablo::local::tests::Here::new(&name) else {
                return;
            };
            Some(here)
        } else {
            None
        };
        let dir = std::env::temp_dir().join(format!(
            "bateri-folders-relay-{}-{offering}-{small}-{served}-{order:?}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let (source, out, into) = (dir.join("source"), dir.join("out"), dir.join("into"));
        for folder in [&source, &out, &into] {
            std::fs::create_dir_all(folder).expect("a directory");
        }
        if small {
            std::fs::create_dir_all(source.join("alt")).expect("a folder");
            std::fs::write(source.join("ic.txt"), b"ic").expect("a file");
            std::fs::write(source.join("alt/alt.txt"), b"alt").expect("a file");
        } else {
            // A file larger than the window, so that the files after it are held until the other has read it.
            make_source(
                &source,
                usize::try_from(crate::native_view::WINDOW).expect("a size") + (1 << 20),
            );
            // A pipe of the system is none of what a folder crosses with.
            let fifo = std::ffi::CString::new(source.join("pipe").to_str().expect("a path"))
                .expect("a name");
            // SAFETY: a NUL-terminated path that lives through the call.
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        }
        // What a pane offers its program: a folder of the terminal's on this machine, one for each.
        let offer = |name: &str, token: &str| {
            let folder = prepare_here(&dir.join(name), token)
                .or_else(|_| {
                    std::fs::create_dir_all(dir.join(name))?;
                    prepare_here(&dir.join(name), token)
                })
                .expect("a folder");
            Offered::here(&folder).expect("an offer")
        };
        let src_offer = offer("home-src", "c148d55c");
        let tgt_offer = match &here {
            Some(here) => crate::native_view::transfers::tests::server_offer(
                &dir.join("home-tgt"),
                "c148d55d",
                here.served(),
            ),
            None => offer("home-tgt", "c148d55d"),
        };
        let session_of = |offered: &Offered| {
            let stage = offering.then(|| offered.dir.clone());
            demopen_session_offering("--files", Arc::new(crate::child::SilentWake), stage)
        };
        let (src_session, tgt_session) = (session_of(&src_offer), session_of(&tgt_offer));
        let files_of = |session: &Arc<bt_core::Session>, offered: &Offered| {
            let mut files = ViewFiles::new(
                Arc::new(Arc::downgrade(session)),
                Arc::new(|_: &std::path::Path| {}),
            );
            if offering {
                files = files.with_way(offered.way.clone());
            }
            Arc::new(files)
        };
        let (src_files, tgt_files) = (
            files_of(&src_session, &src_offer),
            files_of(&tgt_session, &tgt_offer),
        );
        let mut src = FolderPane::new(&src_session, &src_files);
        let mut tgt = FolderPane::new(&tgt_session, &tgt_files);
        let view = src_session.view_id().expect("a view runs");
        let promise = || {
            let (sender, receiver) = std::sync::mpsc::channel();
            let settle = Settle::new(move |ending| {
                let _ = sender.send(ending);
            });
            (settle, receiver)
        };
        // What the pane that is given the folder does: a handle for the program that reads, and the tree
        // that joins it to the program that builds.
        let cross = |name: &str, store: &std::path::Path| {
            let (settle, ended) = promise();
            std::fs::create_dir_all(store).expect("a folder");
            let tree = Tree::new(store.to_path_buf());
            let handle = tgt_session.grant_folder().expect("a handle for the folder");
            tgt_files.keep_relay_dir(&handle, Arc::clone(&tree));
            let place = place_relayed_folder(
                &src_session,
                &src_files,
                view,
                name,
                out.join(name),
                settle,
                tree,
            )
            .expect("a place");
            (place, handle, ended)
        };

        // The whole folder crosses.
        let store = dir.join("store-one");
        let (place, handle, kept) = cross("photos", &store);
        let send = format!(
            r#"{{"handle":"{}","from":"{}"}}"#,
            place.handle,
            source.display()
        );
        let receive = format!(
            r#"{{"handle":"{handle}","to":"{}"}}"#,
            into.join("photos").display()
        );
        let (got, said) = match order {
            Order::Together => {
                let sent = src.call("send_folder", &send);
                let received = tgt.call("receive_folder", &receive);
                let got = tgt.answer_between(received, &mut src);
                (got, src.answer_between(sent, &mut tgt))
            }
            Order::SourceFirst => {
                // The first is done with the folder before the second asks for anything of it.
                let sent = src.call("send_folder", &send);
                let said = src.answer(sent);
                let received = tgt.call("receive_folder", &receive);
                (tgt.answer_between(received, &mut src), said)
            }
            Order::TargetFirst => {
                // The second asks first (as a pane's program does: the first is told to build the
                // folder when the second lists it) and waits for the first entry.
                let received = tgt.call("receive_folder", &receive);
                tgt.until("the second to ask for a page", |tgt| tgt.listed >= 1);
                let sent = src.call("send_folder", &send);
                let got = tgt.answer_between(received, &mut src);
                (got, src.answer_between(sent, &mut tgt))
            }
        };
        if small {
            assert!(
                got.contains(r#""files":2"#) && !got.contains("left_out\":[{"),
                "{got}"
            );
        } else {
            assert!(
                got.contains(r#""files":5"#) && got.contains(r#""links":2"#),
                "{got}"
            );
            assert!(
                got.contains(r#""path":"pipe""#) && got.contains(r#""reason":"Special""#),
                "what the first could not send is said to be left out: {got}"
            );
            assert!(
                said.contains(r#""files":5"#) && said.contains(r#""left_out":1"#),
                "{said}"
            );
        }
        assert_eq!(
            kept.recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            Ending::Done
        );
        if !small {
            std::fs::remove_file(source.join("pipe")).expect("the pipe");
        }
        assert_eq!(tree_of(&into.join("photos")), tree_of(&source));
        let opened = if small { 2 } else { 5 };
        assert!(
            tgt.listed >= 1 && tgt.opened == opened,
            "{} {}",
            tgt.listed,
            tgt.opened
        );
        if small {
            // Nothing is asserted of how the bytes crossed: the folder is whole, which is the point.
        } else if offering {
            assert_eq!(
                src.in_the_stream + tgt.read,
                0,
                "not a byte of a file in the stream"
            );
            assert!(
                src.fetched >= 4 && tgt.staged >= 4,
                "by the pipes: {} {}",
                src.fetched,
                tgt.staged
            );
        } else {
            assert!(tgt.read > 0, "by the stream");
            assert_eq!(src.fetched + tgt.staged, 0, "no pipe was offered");
        }
        crate::child::wait_until("nothing is left beside the place", || {
            src.pump();
            tgt.pump();
            names_in(&out).is_empty() && names_in(&store).is_empty()
        });
        // The program lets the folder go: the pane holds nothing of it, and the folder of the tree is gone.
        let forgotten = tgt.call("forget", &format!(r#"{{"handle":"{handle}"}}"#));
        let _ = tgt.answer_between(forgotten, &mut src);
        crate::child::wait_until("the pane to hold nothing of the folder", || {
            tgt.pump();
            tgt_files.rows() == 0 && !store.exists()
        });
        if small {
            src_session.shutdown();
            tgt_session.shutdown();
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        // The folder is given up in the middle (the person stops it): both programs end, nothing is left.
        let many = dir.join("many");
        std::fs::create_dir_all(&many).expect("a folder");
        for at in 0..400 {
            std::fs::write(many.join(format!("f{at:03}.txt")), format!("file {at}"))
                .expect("a file");
        }
        let store = dir.join("store-two");
        let (place, handle, cancelled) = cross("many", &store);
        let sent = src.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                many.display()
            ),
        );
        let received = tgt.call(
            "receive_folder",
            &format!(
                r#"{{"handle":"{handle}","to":"{}"}}"#,
                into.join("many").display()
            ),
        );
        src.until("some of the folder to be made", |src| src.made >= 20);
        assert!(give_up_place(
            &src_session,
            &src_files,
            &place.handle,
            Ending::Cancelled
        ));
        tgt_files.let_go(std::slice::from_ref(&handle));
        let said = src.answer_between(sent, &mut tgt);
        assert!(said.contains(r#""error""#), "{said}");
        let got = tgt.answer_between(received, &mut src);
        assert!(got.contains(r#""error""#), "{got}");
        assert_eq!(
            cancelled
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            Ending::Cancelled
        );
        crate::child::wait_until("nothing to be left", || {
            src.pump();
            tgt.pump();
            names_in(&out).is_empty() && !store.exists() && !into.join("many").exists()
        });
        src_session.shutdown();
        tgt_session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same folder with the pipe a pane offers its program: every file's bytes cross through the
    /// folder the pane prepared and **not a byte of a file is in the stream**, the tree is the
    /// program's, and a view that ends in the middle of a large file leaves no folder, no pipe and no part.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_folder_a_real_program_builds_lands_whole_through_the_pipe_and_the_views_end_leaves_nothing()
     {
        use crate::native_view::{Ending, Settle, ViewFiles, place_dropped_folder};
        use crate::stage::{MARKER, Offered, prepare_here};

        let dir = std::env::temp_dir().join(format!("bateri-folders-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let folder = prepare_here(&dir.join("home"), "c148d55b")
            .or_else(|_| {
                std::fs::create_dir_all(dir.join("home"))?;
                prepare_here(&dir.join("home"), "c148d55b")
            })
            .expect("a folder");
        let offered = Offered::here(&folder).expect("an offer");
        let session = demopen_session_offering(
            "--files",
            Arc::new(crate::child::SilentWake),
            Some(offered.dir.clone()),
        );
        let files = Arc::new(
            ViewFiles::new(
                Arc::new(Arc::downgrade(&session)),
                Arc::new(|_: &std::path::Path| {}),
            )
            .with_way(offered.way.clone()),
        );
        let (source, out) = (dir.join("source"), dir.join("out"));
        std::fs::create_dir_all(&source).expect("a directory");
        std::fs::create_dir_all(&out).expect("a directory");
        make_source(&source, (3 << 20) + 4321);
        let mut pane = FolderPane::new(&session, &files);
        let view = session.view_id().expect("a view runs");
        let in_folder = || -> Vec<String> {
            std::fs::read_dir(folder.dir())
                .expect("the folder")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name != MARKER)
                .collect()
        };
        let (sender, kept) = std::sync::mpsc::channel();
        let settle = Settle::new(move |ending| {
            let _ = sender.send(ending);
        });
        let place =
            place_dropped_folder(&session, &files, view, "photos", out.join("photos"), settle)
                .expect("a place");
        let id = pane.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                source.display()
            ),
        );
        let answer = pane.answer(id);
        assert!(answer.contains(r#""files":5"#), "{answer}");
        assert_eq!(
            kept.recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            Ending::Done
        );
        assert_eq!(names_in(&out), ["photos"]);
        assert_eq!(tree_of(&out.join("photos")), tree_of(&source));
        assert_eq!(pane.in_the_stream, 0, "not a byte of a file in the stream");
        assert!(pane.fetched >= 4, "through the pipe: {}", pane.fetched);
        crate::child::wait_until("the pipes to be gone", || in_folder().is_empty());

        // The view ends in the middle of a large file: the folder, the pipe and the part are gone.
        let large = dir.join("large");
        std::fs::create_dir_all(&large).expect("a folder");
        std::fs::write(large.join("a.txt"), b"first").expect("a file");
        {
            let file = std::fs::File::create(large.join("zz-large.bin")).expect("a file");
            file.set_len(512 << 20).expect("a large file");
        }
        let (sender, cut) = std::sync::mpsc::channel();
        let settle = Settle::new(move |ending| {
            let _ = sender.send(ending);
        });
        let place =
            place_dropped_folder(&session, &files, view, "large", out.join("large"), settle)
                .expect("a place");
        pane.call(
            "send_folder",
            &format!(
                r#"{{"handle":"{}","from":"{}"}}"#,
                place.handle,
                large.display()
            ),
        );
        let fetched = pane.fetched;
        pane.until("the large file to begin", |pane| pane.fetched > fetched);
        session.close_view();
        pane.until("nothing to be left", |pane| {
            names_in(&out) == ["photos"]
                && in_folder().is_empty()
                && pane.files.open_transfers() == 0
        });
        assert_eq!(
            cut.recv_timeout(std::time::Duration::from_secs(10))
                .expect("the promise ended"),
            Ending::Cancelled
        );
        assert_eq!(pane.in_the_stream, 0);
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session with no view of the kind that has files gives no handle for a file the person
    /// gives or a place they save in, and the pane tells the page of none (it takes the drop as
    /// it did): the program here shows a script, and this pane's desk opens none.
    #[test]
    #[ignore = "heavy: starts real processes or waits on a clock; make test-heavy"]
    fn a_session_with_no_view_that_has_files_is_given_no_handle() {
        use crate::native_view::{GivenFile, ViewFiles};
        use bt_core::pencere::FileGrant;

        let session = demopen_session_with("", Arc::new(crate::child::SilentWake), None, None);
        let dir = std::env::temp_dir().join(format!("bateri-views-nofiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"a").expect("a file");
        let size = GivenFile::of(&file).expect("a source").size;
        assert_eq!(session.grant_file(&FileGrant { size }), None);
        assert_eq!(session.grant_save(), None);
        let files = ViewFiles::new(
            Arc::new(Arc::downgrade(&session)),
            Arc::new(|_: &std::path::Path| {}),
        );
        let entries = crate::native_view::entries_given(
            &session,
            &files,
            &[file],
            true,
            &|_: &std::path::Path| String::new(),
        );
        assert!(entries.is_empty(), "{entries:?}");
        assert!(crate::native_view::place_saved(&session, &files, dir.join("b.txt")).is_none());
        session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Frames and drains the demo's page until it rests: frames a sixtieth of a second apart from
    /// `now`, as the link draws them while the page moves. How many frames it took.
    fn rest(
        page: &mut Box<dyn UiPage>,
        handle: &PageHandle,
        renderer: &Renderer,
        theme: &Theme,
        reduce_motion: bool,
        mut now: f64,
    ) -> usize {
        for frames in 0..60 {
            assert!(handle.page().module().flush(Duration::from_secs(30)));
            let drained = handle.page().drain();
            if !drained.redraw && !page.animating() {
                return frames;
            }
            page.build(&UiContext {
                renderer,
                size_px: (2000, 1200),
                scale: 2.0,
                theme,
                now,
                reduce_motion,
                minimum_contrast: MINIMUM_CONTRAST,
            });
            now += 1.0 / 60.0;
        }
        panic!("the page never came to rest");
    }

    /// What the demo answers to what the pane tells it, once its module has.
    fn answer(handle: &PageHandle, input: Input) -> pencere_view::Reply {
        handle.page().input(input);
        assert!(handle.page().module().flush(Duration::from_secs(30)));
        let mut drained = handle.page().drain();
        assert_eq!(drained.replies.len(), 1, "{drained:?}");
        drained.replies.remove(0).reply
    }

    /// The demo through the pane's page and the real renderer: boxes and, where the platform has
    /// proportional text, the glyphs. Skipped where no GPU device can be had.
    #[test]
    fn the_container_list_becomes_boxes_and_glyphs_on_the_renderer() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        let (wake, woken) = woken();
        let (mut page, handle) = containers_demo(opening(&renderer, None), wake);
        build(&mut page, &renderer, &theme, 0.0);
        assert!(wait(&woken), "the demo handed out no page");
        assert!(handle.page().module().flush(Duration::from_secs(30)));
        assert!(handle.page().drain().redraw);
        let list = build(&mut page, &renderer, &theme, 0.1);
        let boxes = boxes(&list);
        let glyphs = list.len() - boxes;
        assert!(
            boxes > 100,
            "the rows, dots, tags and the sparklines: {boxes}"
        );
        if Renderer::ui_text_supported() {
            assert!(glyphs > 300, "the words of the page: {glyphs}");
        } else {
            assert_eq!(glyphs, 0);
        }
    }

    /// What the person's fingers say reaches the page with the modifiers the system holds: the
    /// drive hears a modifier from the host alone (`Page::wheel`, `magnify` and `rotate` tell the
    /// page the ones it last heard), so a ⌘ pressed while another window had the keyboard must be
    /// caught up before a pinch or a turn of the wheel, or the box a ⌘-wheel zooms scrolls instead.
    /// A move and a release carry theirs, and the page knows them from then on.
    #[test]
    fn a_gesture_and_a_wheel_are_told_the_page_with_the_modifiers_held() {
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let command = Mods {
            command: true,
            ..Mods::default()
        };
        let at = Point::new(40.0, 60.0);
        let (_page, handle) = containers_demo(opening(&renderer, None), || {});
        let forget = |handle: &PageHandle| {
            handle.input(Input::Leave, Mods::default());
            assert!(
                !handle.page().mods().command,
                "the page forgot the modifiers"
            );
        };
        type Tell<'a> = &'a dyn Fn(&PageHandle);
        let tells: [(&str, Tell); 3] = [
            ("wheel", &|handle| {
                handle.wheel(at, 0.0, 4.0, Phase::Wheel, false, command);
            }),
            ("pinch", &|handle| {
                handle.magnify(at, 0.1, GesturePhase::Move, command);
            }),
            ("rotation", &|handle| {
                handle.rotate(at, 5.0, GesturePhase::Move, command);
            }),
        ];
        for (name, tell) in tells {
            forget(&handle);
            tell(&handle);
            assert!(
                handle.page().mods().command,
                "a {name} is told with the ⌘ the system holds"
            );
        }
        // The pointer's own events carry them: what the page last heard is what they said.
        forget(&handle);
        handle.input(Input::Move { at, mods: command }, Mods::default());
        assert!(handle.page().mods().command, "a move says ⌘ is held");
        handle.input(
            Input::Release {
                at,
                button: Button::Left,
                mods: Mods::default(),
            },
            Mods::default(),
        );
        assert!(!handle.page().mods().command, "a release says it is let go");
        // A button at the side is the pointer's, too.
        handle.input(
            Input::Extra {
                at,
                button: 4,
                down: true,
                mods: command,
            },
            Mods::default(),
        );
        assert!(handle.page().mods().command);
    }

    /// The demo on the real renderer: it draws when it changed and rests, the fades that start
    /// with the pointer end by themselves, and the pane is told where its field goes. Skipped
    /// where no GPU device can be had.
    #[test]
    fn the_demo_rests_between_the_inputs_that_change_it_and_tells_the_pane_its_field() {
        use pencere_drive::Field;
        use pencere_view::FieldKind;
        let Ok(renderer) = Renderer::system_default() else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let renderer = Rc::new(renderer);
        let theme = Theme::BATERI;
        let (mut page, handle) = containers_demo(opening(&renderer, None), || {});
        let told: Rc<RefCell<Vec<Vec<Field>>>> = Rc::default();
        {
            let told = Rc::clone(&told);
            handle.watch_outline(Box::new(move |outline| {
                told.borrow_mut().push(outline.fields.clone());
            }));
        }
        assert_eq!(
            told.borrow().as_slice(),
            &[Vec::<Field>::new()],
            "told at once"
        );
        build(&mut page, &renderer, &theme, 1.0);
        rest(&mut page, &handle, &renderer, &theme, false, 1.0);
        let field = handle
            .page()
            .fields()
            .first()
            .expect("the filter's field has a place")
            .rect;
        assert_eq!(
            told.borrow().last().cloned(),
            Some(vec![Field {
                id: super::super::containers::FIELD,
                kind: FieldKind::Line,
                rect: field,
                // No border and no padding of its own: the text stands in all of the room.
                padding_box: field,
                text: field,
                // The page's own font, in the host's points at zoom 1.
                font: terminal(ZOOM_TEXT),
                hint: Some(super::super::containers::FIELD_HINT.to_owned()),
                label: None,
                covered: false,
            }]),
            "its place, and what the page says the field says while it is empty"
        );
        assert!(field.y >= 32.0, "below the strip: {field:?}");
        // Laid out again the same way, the pane is not told again.
        let times = told.borrow().len();
        build(&mut page, &renderer, &theme, 1.5);
        assert_eq!(told.borrow().len(), times);
        assert!(!page.animating());

        // A press on the field's box asks for the keyboard for the pane's field.
        let middle = Point::new(field.x + field.w / 2.0, field.y + field.h / 2.0);
        let press = answer(
            &handle,
            Input::Press {
                at: middle,
                button: Button::Left,
                mods: Mods::default(),
                count: 1,
            },
        );
        assert_eq!(
            press.keyboard,
            Some(Keyboard::Field(super::super::containers::FIELD))
        );

        // The pointer over a row: one frame's worth of change, then fades until they end.
        let over_a_row = Point::new(300.0, 32.0 + 150.0);
        assert!(
            answer(
                &handle,
                Input::Move {
                    at: over_a_row,
                    mods: Mods::default()
                }
            )
            .redraw
        );
        let same = answer(
            &handle,
            Input::Move {
                at: Point::new(301.0, 32.0 + 151.0),
                mods: Mods::default(),
            },
        );
        assert!(!same.redraw, "the same row: no frame");
        build(&mut page, &renderer, &theme, 2.0);
        let frames = rest(&mut page, &handle, &renderer, &theme, false, 2.0);
        assert!(frames > 2, "a fade takes a few frames, not one: {frames}");
        // Under Reduce Motion the same change is one frame.
        let (mut page, handle) = containers_demo(opening(&renderer, None), || {});
        page.build(&UiContext {
            renderer: &renderer,
            size_px: (2000, 1200),
            scale: 2.0,
            theme: &theme,
            now: 1.0,
            reduce_motion: true,
            minimum_contrast: MINIMUM_CONTRAST,
        });
        rest(&mut page, &handle, &renderer, &theme, true, 1.0);
        assert!(
            answer(
                &handle,
                Input::Move {
                    at: over_a_row,
                    mods: Mods::default()
                }
            )
            .redraw
        );
        let frames = rest(&mut page, &handle, &renderer, &theme, true, 1.1);
        assert!(frames <= 2, "{frames}");
    }

    /// The demo's list scrolled by the pane, as the drive scrolls every page's boxes: the list is
    /// where the wheel took it and built where it went, the row the cursor goes to is shown by
    /// the next frame (the page's ask), and a turn over what does not scroll is the page's.
    #[test]
    fn the_demos_list_is_scrolled_by_the_drive_and_built_where_it_went() {
        let list_id = super::super::containers::LIST;
        let mut now = 0.0;
        let time = Arc::new(Mutex::new(now));
        let clock = Arc::clone(&time);
        let program = PaneProgram {
            clock: Arc::new(move || *clock.lock().unwrap()),
            ..program_of(None)
        };
        let setup = setup(ModuleLimits::default(), 0.0, program, None, Box::new(Even));
        let mut page = Page::spawn(|| Ok(Demo::new()), setup, || {});
        let mut settle = |page: &mut Page| -> Vec<pencere_sandbox::Answer> {
            let mut replies = Vec::new();
            for _ in 0..100 {
                *time.lock().unwrap() = now;
                page.frame(FrameAt {
                    size: (1000, 330),
                    scale: 1.0,
                    now,
                    reduce_motion: false,
                });
                now += 0.1;
                assert!(page.module().flush(Duration::from_secs(30)));
                let drained = page.drain();
                replies.extend(drained.replies);
                if !drained.redraw && !page.animating() && !page.unsettled() {
                    return replies;
                }
            }
            panic!("the page never came to rest");
        };
        settle(&mut page);
        let list = page
            .laid()
            .and_then(|laid| laid.bounds(list_id))
            .expect("the list");
        let over = Point::new(list.x + list.w / 2.0, list.y + list.h / 2.0);
        page.wheel(over, 0.0, 120.0, Phase::Wheel, false);
        assert!(page.drain().redraw, "a frame is worth drawing");
        settle(&mut page);
        let offset = |page: &Page| {
            page.laid()
                .and_then(|laid| laid.scroll_extent(list_id))
                .map(|extent| (extent.offset.y, extent.max_offset()))
        };
        assert_eq!(
            offset(&page).map(|(y, _)| y),
            Some(120.0),
            "the list is where the wheel took it"
        );
        // The keys move the cursor to the end: the page asks for its row to be shown, and the
        // next frame shows it.
        page.input(Input::Key {
            key: Key::End,
            base: None,
            mods: Mods::default(),
        });
        settle(&mut page);
        let (y, end) = offset(&page).expect("the list");
        assert_eq!(y, end);
        // A wheel over what does not scroll is the page's: answered as the pointer is.
        page.wheel(Point::new(2.0, 2.0), 0.0, 10.0, Phase::Wheel, false);
        let answers = settle(&mut page);
        assert!(
            answers.iter().any(|answer| answer.pointer),
            "the wheel is the page's: {answers:?}"
        );
    }

    /// The time a thread runs on a processor is what a page's call that is cut off says it ran:
    /// work moves it, a wait does not.
    #[test]
    fn the_thread_time_is_the_time_the_thread_ran_and_not_the_time_it_waited() {
        let before = thread_time().expect("the thread's time");
        let until = std::time::Instant::now() + Duration::from_millis(60);
        let mut turns = 0_u64;
        while std::time::Instant::now() < until {
            turns = std::hint::black_box(turns.wrapping_add(1));
        }
        let worked = thread_time().expect("the thread's time") - before;
        assert!(worked >= Duration::from_millis(20), "ran {worked:?}");
        let before = thread_time().expect("the thread's time");
        std::thread::sleep(Duration::from_millis(100));
        let waited = thread_time().expect("the thread's time") - before;
        assert!(waited < Duration::from_millis(20), "waited {waited:?}");
    }

    #[test]
    fn the_pages_read_from_disk_are_counted_and_only_grow() {
        let first = pages_read().expect("the pages read");
        let then = pages_read().expect("the pages read");
        assert!(then >= first);
    }
}
