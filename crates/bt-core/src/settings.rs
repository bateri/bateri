//! The settings model: the pure path from `settings.toml`'s text to
//! [`Settings`].
//!
//! It **doesn't see** the file system: `bt-shell` reads the text, watches it
//! and shows the error in the window. Only the decision is here — the "pure
//! decision + thin system wrapper" pattern of `child.rs` — and this is the
//! defaults' only owner.
//!
//! **There is a single error rule:** if the text can't be parsed as TOML the
//! result is a separate value (the `Err` of [`Settings::parse`]) and no field is
//! invented — what to do is the caller's decision (defaults at startup, nothing
//! on a live reload). If it parses, every key takes either its valid value or
//! its default; a value that isn't accepted leaves a [`Diagnostic`].
//! **The exceptions are `clipboard.osc52`, `remote.integration` and
//! `terminal.restore_windows`:** for a value that isn't accepted they take not
//! the default but the safe side — off, off and `"layout"` (the doc of
//! [`Settings::parse_keeping`]).
//! **An unknown key and section are silently ignored:** a later set's key
//! (`[motion] intensity`) mustn't produce a diagnostic in today's version.
//!
//! The parser sees the previous settings only as the value that stands in for a
//! value that isn't accepted ([`Settings::parse_keeping`], save time); taking the
//! difference is the caller's job ([`Settings::changes`]).
//!
//! The diagnostic type and the TOML helpers are shared with the theme file's
//! parser (`theme`): so that the two files speak the same error language.

use std::collections::BTreeMap;
use std::fmt;

use toml_edit::{Document, Item, TableLike};

use crate::session::{Osc52, TerminalOptions};

mod font_features;
mod hotkey;
mod keys;
mod plain;

pub use hotkey::{
    HOTKEY_DEFAULT_NAME, HOTKEY_SIZE_RANGE, HotkeyPosition, HotkeyScreen, HotkeySpaces,
    HotkeyWindowSettings,
};
pub use keys::{
    Chord, Key, KeyEntry, MAX_SHORTCUTS, Modifier, Mods, NamedKey, Shortcut, ShortcutError,
};
pub use plain::{PlainKey, PlainValue, plain_key, plain_keys};

/// The scrollback's ceiling: the limit of **the alacritty application**.
///
/// The source is `alacritty/src/config/scrolling.rs` → `MAX_SCROLLBACK_LINES =
/// 100_000`; it rejects a value above it when reading the config. The limit is
/// in the application, **not** in `alacritty_terminal` — `Term` takes
/// `scrolling_history` without clamping, so setting the ceiling is our job. It
/// can't be imported (that crate isn't our dependency), the number was copied
/// here with its source; it is not a measured memory budget.
///
/// The ceiling is a rule for user input, not an invariant of `Session` — there
/// is no other gate that clamps `SessionOptions.scrollback` and none is needed,
/// the only value going there passes through this parser. `pub`, because the
/// settings window's field asks for the same ceiling: a second copy could have
/// made the window write a number the parser rejects.
pub const SCROLLBACK_MAX: usize = 100_000;

/// The reserved value of `[appearance] theme`: the system's light/dark
/// appearance picks the theme ([`Settings::theme_for`]).
///
/// **Not** a theme name — so `themes/system.toml` can't be selected and
/// `light_theme`/`dark_theme` don't accept this value (it would be a choice
/// that loops back on itself).
///
/// `pub`: View ▸ Theme ▸ Match System writes this value
/// ([`Settings::with_theme`]); the reading side looks at
/// [`Settings::follows_system`], it doesn't compare the value.
pub const SYSTEM_THEME: &str = "system";

/// `[font]`: the two values that determine the cell size and the glyphs.
///
/// A separate type, because the renderer holds it **as a whole** and takes its
/// startup value from here: the default point size's only owner is this type's
/// `Default`. Had it been the renderer's own constant, a timed run's font (the
/// settings are never read) and a file-less user's would be tied to two separate
/// numbers.
///
/// No `Eq`: the point size is `f64`. The parser leaves only finite and positive
/// values, so NaN doesn't enter the comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct FontOptions {
    /// Family name; `None` → the default font (JetBrains Mono, which ships with the
    /// app; the system's chain, SF Mono else Menlo, where the app's fonts are not
    /// there). Whether it exists on the machine is `bt-atlas`'s question — only
    /// text here.
    pub family: Option<String>,
    /// Logical point size. Clamping its scale-multiplied form is in `bt-atlas`
    /// and is **silent**; the rule here is only "finite and greater than zero".
    pub size: f64,
    /// Line-height multiplier: the cell becomes this multiple of the font's own
    /// `ascent + descent + leading`, and the excess is distributed **equally
    /// below and above** the glyph (the baseline drops by that much too).
    ///
    /// Below `1.0` (down to [`MIN_SPACING`]) the rows tighten but the glyph
    /// is **not clipped**: it is rasterised at the font's own height and its
    /// tails and accents overflow onto the neighbouring row, as in iTerm2.
    pub line_height: f64,
    /// Letter-spacing multiplier — the horizontal twin of
    /// [`FontOptions::line_height`]: the cell becomes this multiple of
    /// the font's own advance and the glyph sits **centred** in it, i.e. the
    /// letters keep their size and the columns open up.
    ///
    /// Below `1.0` (down to [`MIN_SPACING`]) the columns tighten and the
    /// glyph keeps its size, overflowing onto the neighbouring column instead
    /// of being clipped — the line height's rule on the other axis.
    pub letter_spacing: f64,
    /// The OpenType feature choices (`[font.features."Family"]`, one
    /// `tag = true|false` line each), by family. The key is the family name
    /// trimmed and lowercased (the lookup ignores case) and `""` is the default
    /// chain. A choice belongs to its family because `ss01` does another
    /// thing in every font. Read it through [`FontOptions::active_features`] /
    /// [`FontOptions::feature`], which ask for the family in effect.
    pub features: BTreeMap<String, BTreeMap<String, bool>>,
    /// `[font] smoothing`: draw the text the way macOS thickens it
    /// (font smoothing: Terminal.app's heavier strokes) instead of at the
    /// outline's own weight. Off by default, which is what the text looked like
    /// before the key existed. macOS only: the Linux build reads the value and
    /// draws as before.
    pub smoothing: bool,
}

impl FontOptions {
    /// The choices of the family in effect: the file's table of the
    /// family (`family` unset → the default chain's `""`), none when it has none.
    fn family_features(&self) -> Option<&BTreeMap<String, bool>> {
        self.features.get(&font_features::family_key(
            self.family.as_deref().unwrap_or(""),
        ))
    }

    /// What the file says of one feature (`ss01`) for the family in effect:
    /// `Some(true)` on, `Some(false)` off, `None` when it says nothing (the
    /// font's own default).
    pub fn feature(&self, tag: &str) -> Option<bool> {
        self.family_features()?.get(tag).copied()
    }

    /// The feature list of the family in effect, sorted by tag: what the font
    /// is opened with. **The one reader** — the atlas, the palette and the
    /// settings window all ask here. Empty when the file chooses nothing.
    pub fn active_features(&self) -> Vec<(String, bool)> {
        self.family_features()
            .map(|tags| tags.iter().map(|(tag, on)| (tag.clone(), *on)).collect())
            .unwrap_or_default()
    }
}

impl Default for FontOptions {
    /// 13 points was `bt-gpu`'s `POINT_SIZE` constant before settings
    /// existed: a chosen default, not a measured number.
    fn default() -> Self {
        Self {
            family: None,
            size: 13.0,
            line_height: 1.0,
            letter_spacing: 1.0,
            features: BTreeMap::new(),
            smoothing: false,
        }
    }
}

/// `[motion] cursor_motion`: how the cursor travels between cells.
///
/// It lives in the settings model (the precedent of [`FontOptions`] and `Osc52`)
/// but its consumer is `bt-gpu`: `bt-shell` hands the resolved value to the
/// renderer's rhythm. The only information here is **which style**; the owner of
/// the durations and spring coefficients is `bt_gpu::motion` — keeping the
/// numbers in the settings model would make them changeable from two places.
///
/// `Default` is **`Spring`**: the cursor's motion is one of the three things
/// that introduce the product on screen, and making the default `Snap` would
/// have meant shipping the feature off. Because the default has a single
/// owner here, the hermetic timed run (it doesn't read a settings file) gets
/// this value too — `make smoke`'s `motion > 0` requirement leans
/// exactly on this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorMotion {
    /// Instant: the cursor is born in the target cell, the animation never
    /// starts.
    Snap,
    /// Fixed duration, no overshoot — independent of distance.
    Ease,
    /// Critically damped spring; the duration grows with distance.
    #[default]
    Spring,
}

impl CursorMotion {
    /// The **single list** of spellings in the settings file (the rationale of
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("snap", Self::Snap),
        ("ease", Self::Ease),
        ("spring", Self::Spring),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] cursor_blink`: whether the cursor blinks.
///
/// **Three-valued, because there are two questions:** should the application's
/// request be heeded ([`Self::Auto`]) or should what the user said override
/// everything ([`Self::On`]/[`Self::Off`]). Had it been two-valued, whether
/// `false` means "the application can't turn it off either" or "default off"
/// would have stayed ambiguous — and a zsh setup that sends `\e[5 q` in vi mode
/// would have lit the cursor up while the user had written off.
///
/// **The default is [`Self::Off`]** and that is a product decision: a blinking
/// cursor makes the window **permanently non-idle** (two frames per second) and
/// this repo defended "zero frames when idle" across thirteen sets. Its cost
/// should be something the user **chose**, not a default that arrives silently.
/// The hermetic timed run (it doesn't read a settings file) gets this value too,
/// so `make smoke`'s quiet gate is structurally immune.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorBlink {
    /// What the application says: DECSCUSR's odd numbers and DECSET 12 turn it on.
    Auto,
    /// Always blinks; even the application's `\e[2 q` can't stop it.
    On,
    /// Never blinks; even the application's `\e[5 q` can't start it.
    #[default]
    Off,
}

impl CursorBlink {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("auto", Self::Auto), ("on", Self::On), ("off", Self::Off)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }

    /// Combines what the application says with what the user said — the **single
    /// place**, `Session::frame` asks it from here.
    pub(crate) fn resolve(self, requested: bool) -> bool {
        match self {
            Self::Auto => requested,
            Self::On => true,
            Self::Off => false,
        }
    }
}

/// `[terminal] cursor`: the cursor's **shape** — DECSCUSR's three forms.
///
/// The section is **not** `[motion]`: the shape isn't motion, it's a part of the
/// terminal's state machine. It sits in `[terminal]` and in the same section the
/// value lands in `Session` with [`TerminalOptions`], where it becomes
/// alacritty's `default_cursor_style`.
///
/// **That mirror is descriptive, not prescriptive**: `[clipboard] osc52`
/// enters `TerminalOptions` too, while `[terminal] cursor_radius` doesn't. The
/// section names **what the user is setting**, not which struct carries it. The
/// reference keeps the key in its own `[typography]`; we took the name, not
/// the place.
///
/// **This setting only says the default.** An application can change the shape
/// with DECSCUSR (`\e[5 q`) or OSC 50 and that word is heeded: if vim wants a bar
/// in insert mode it becomes a bar. What the user writes here is the state when
/// nobody asked for anything.
///
/// `Hidden` and `HollowBlock` are **not represented**: the first isn't a shape
/// but visibility (`\e[?25l`) and `Cursor::visible` already carries it; the
/// second is the state of lost focus and focus doesn't cross the boundary today.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaretShape {
    /// A block filling the cell — alacritty's default too.
    #[default]
    Block,
    /// A thin line under the cell.
    Underline,
    /// A thin vertical bar at the cell's left.
    Beam,
}

/// The cursor's **corner radius** default, a ratio of the cell height.
///
/// **This is the defaults' only owner** and that is a plumbing decision:
/// `bt-gpu` **imports** the same constant (`Frame::default()` and the pixel
/// guards). Had there been two literals the guards would test their own
/// consistency and pass green even if the shipped cursor had a different size —
/// the recipe for a silent breakage. The precedent is
/// [`FontOptions`]'s doc: *"had it been the renderer's own constant, a timed
/// run's font and a file-less user's would be tied to two separate numbers"*.
///
/// The value is **chosen, not measured** and went down in two rounds of eyeballing
/// (0.18 → 0.10): the block caret is shorter than the cell width and a
/// larger radius turned it from a rectangle into a pill.
pub const CURSOR_RADIUS: f64 = 0.10;

/// The cursor's **glow strength** default; `1.0` = the design's own measure.
///
/// **One number, not two**: the halo margin and its alpha
/// went down in the same two eyeballing rounds **in the same direction**
/// (margin 1.0 → 0.5 → 0.4, alpha 0.35 → 0.14 → 0.10), i.e. the user moved along
/// a single feel, not two axes. Separate keys would also produce meaningless
/// states: `margin = 2, alpha = 0` means a quad that paints the halo of nothing.
///
/// The two constants in `bt-gpu` **stay in place as the base**; this is only
/// their multiplier, so the "no second design constant" rule is kept.
pub const CURSOR_GLOW: f64 = 1.0;

/// The blink's **half period** default, in seconds.
///
/// **The default's only owner is here** (the same reasoning as
/// [`CURSOR_RADIUS`]): `bt-gpu` imports this. The value is **chosen, not
/// measured** — its goal is "noticeable that it blinks but not tiring to the
/// eye" and its cost is linear: 250 ms makes four frames per second.
pub const CURSOR_BLINK_INTERVAL: f64 = 0.5;

/// The accepted range of the blink period, in seconds — **chosen, not measured**.
///
/// The lower end stops the ceiling: a 50 ms half period makes 20 frames per
/// second and going below it would turn the terminal into a strobe. **The gate
/// can't see this** and let that be written down: the timed run never reads the
/// settings file and the blink default is off too, so a broken period will
/// **under no condition** turn `make smoke`'s `quiet=` tier red (the
/// protection is not a token but the default itself). The only protection is
/// this range.
pub const CURSOR_BLINK_RANGE: std::ops::RangeInclusive<f64> = 0.05..=5.0;

/// The accepted range of the radius; half = half the cell, beyond is
/// meaningless.
///
/// The ranges are `pub`: the settings window's controls are built with these
/// ends too, so what the parser accepts and what the window offers come from a
/// single place.
pub const CURSOR_RADIUS_RANGE: std::ops::RangeInclusive<f64> = 0.0..=0.5;

/// The accepted range of the glow multiplier — **chosen, not measured**.
///
/// The multiplier scales **both axes at once** and the ceiling's rationale must
/// count both (found in code review): at 3.0 the alpha is 0.30 (below the 0.35
/// rejected by eye) but the spread is `1.2 × gutter_px`, i.e. **above** the
/// "the whole left margin" that `CARET_GLOW_RATIO`'s doc records as "neon, not a
/// glow".
///
/// The ceiling is still there, because **the default's taste and the ceiling's
/// job are separate**: what was rejected was that image being the *default*. The
/// ceiling leaves room for the end the user picks explicitly and its only job is
/// to cut off unboundedness.
pub const CURSOR_GLOW_RANGE: std::ops::RangeInclusive<f64> = 0.0..=3.0;

/// `[appearance] minimum_contrast`'s default: text a program colours closer to
/// its ground than 3:1 is moved to 3:1 when drawn (`LinearRgba::legible_on`).
///
/// **Chosen, not measured.** 3:1 is the bar the embedded themes already hold
/// their own text to (every text colour that clears it on the background
/// clears it on the selection and the search highlights too). It lifts what
/// cannot be read — white text on a light theme, the light themes' dim
/// colours at 2.2–2.9 — and leaves alone what a theme chose on purpose: the
/// light themes' coloured bright tones stand at 3.5–4.2, and 4.5:1 would
/// repaint them too.
pub const MINIMUM_CONTRAST: f64 = 3.0;

/// The accepted range of `[appearance] minimum_contrast`: WCAG 2's whole
/// scale. `1` turns the rule off — any two colours stand at least 1:1 apart —
/// and 21 is black on white.
pub const MINIMUM_CONTRAST_RANGE: std::ops::RangeInclusive<f64> = 1.0..=21.0;

/// `[terminal] cursor_unfocused`: what the cursor is in an unfocused window.
///
/// The cursor is hollowed out when focus is lost; this key turns that off. **It
/// doesn't touch blink** — blink stopping when unfocused is a separate signal
/// and a separate decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnfocusedCaret {
    /// Hollows out: the frame stays, the fill goes. Today's behavior.
    #[default]
    Hollow,
    /// Never changes; the only sign of being unfocused is blink stopping.
    Solid,
}

impl UnfocusedCaret {
    /// The **single list** of spellings in the settings file: the parser,
    /// [`Self::name`] and the settings window's options all read from here.
    ///
    /// Had it been written in two places, changing one variant's spelling would
    /// produce a diagnostic suggesting the user a value **the parser rejects**.
    /// The order is the diagnostic text's order (`"hollow" or "solid"`).
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("hollow", Self::Hollow), ("solid", Self::Solid)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] confirm_close`: when to ask as a window, tab or the application
/// closes.
///
/// "Running" means a program in the foreground **outside** the shell (vim,
/// `ssh`, Claude Code); a background job and the shell's own loop aren't
/// counted. Detection is in `bt-shell`, from the process table — only the user's
/// choice here.
///
/// It **doesn't enter** `TerminalOptions` and [`Changes`] (precedent
/// [`CaretStyle`]): the value is read from the current settings at close time,
/// so being in effect at save time is free and no path to the sessions is needed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfirmClose {
    /// Never ask.
    Never,
    /// Ask if a program outside the shell is running in the foreground.
    #[default]
    Running,
    /// Ask even when the shell is idle.
    Always,
}

impl ConfirmClose {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("never", Self::Never),
        ("running", Self::Running),
        ("always", Self::Always),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] restore_windows`: what comes back when bateri opens again after
/// quitting — the windows, tabs and splits, and with them each
/// pane's scrollback.
///
/// Read at quit and at launch only, from the current settings — the precedent
/// of [`ConfirmClose`]: it **doesn't enter** `TerminalOptions` and [`Changes`].
/// The unusable-file value is [`RestoreWindows::Layout`]
/// ([`Settings::for_unusable_file`]): writing the scrollback to disk is the
/// invisible side effect, the layout is the visible gain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestoreWindows {
    /// The layout and every pane's scrollback.
    #[default]
    All,
    /// The layout only; no scrollback is written to disk.
    Layout,
    /// Nothing is written and what is left on disk is deleted.
    Off,
}

impl RestoreWindows {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("all", Self::All),
        ("layout", Self::Layout),
        ("off", Self::Off),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] keep_running`: when the programs running in bateri outlive
/// it. The values are **cumulative**: `Crash` keeps them across an update
/// too, `Quit` across an update and a crash.
///
/// The only authority on the programs' lifetime: [`RestoreWindows`] says what
/// is written to disk and how a pane whose program did not live comes back,
/// so `restore_windows = "off"` no longer ends the programs on an update.
///
/// It **doesn't enter** `TerminalOptions` and [`Changes`] (precedent
/// [`ConfirmClose`]): ⌘Q, the quit and the launch after a crash read it at that
/// moment, and the one live part — the permission ⌘Q's reminder needs — is the
/// platform shell's, from the old and the new value. It is an ordinary
/// key: a value that isn't accepted is the default at launch and leaves the
/// value in effect at save time, and an unusable file is the default. A
/// fallback never **turns** the value into `Quit` — the default is `Crash` —
/// because its effect is invisible: the user would think ⌘Q ended the
/// programs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeepRunning {
    /// Only an update's relaunch carries the programs over.
    Update,
    /// A crash or a forced quit leaves them running too; the next bateri
    /// takes them back.
    #[default]
    Crash,
    /// ⌘Q leaves them running as well, without asking; bateri ▸ Quit and
    /// End Programs (⌥⌘Q) is the quit that ends them.
    Quit,
}

impl KeepRunning {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("update", Self::Update),
        ("crash", Self::Crash),
        ("quit", Self::Quit),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// What the `bateri` command may do on a machine (`[commands] level` for this Mac, a `commands`
/// key in a `[remote] hosts` entry for a server): one answer for every program that runs it, an
/// agent or a person, because the command cannot tell them apart.
///
/// `Off` takes the command away from that machine (a program that runs it there stops working);
/// `Own` shows and changes only what is that machine's own — the windows, groups and tabs that
/// hold a pane of it, and a window, group or tab only when every pane in it is — and is the
/// default everywhere, a guard against accidents and not a security boundary; `Screen` shows and
/// changes everything bateri has open; `Full` also starts terminals on other machines and types
/// into and reads them (it hands this Mac's reach to the server, so a server entry takes the
/// host's exact name and no pattern). The decision itself is `agent::level`'s, a pure function.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandLevel {
    Off,
    #[default]
    Own,
    Screen,
    Full,
}

impl CommandLevel {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("own", Self::Own),
        ("screen", Self::Screen),
        ("full", Self::Full),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] scrollbar`: when the scroll bar at the grid's right edge shows.
///
/// It **doesn't enter** `TerminalOptions`: the bar is pure painting plus one
/// geometry decision (in `Always` the grid's columns make room for the
/// track), so the session never sees it. Its own field in [`Changes`] — a
/// change goes to the drawing side and, when `Always` comes or goes, to the
/// grid's size, never to the session's options. An ordinary key: a value that
/// isn't accepted is the default at launch and leaves the value in effect at
/// save time.
///
/// `System` is a request, not a form: the platform shell resolves it from the
/// system's scroll bar preference (macOS's "Show scroll bars"), which already
/// decides "automatically based on mouse or trackpad" for the devices
/// attached — the resolved value is one of the other three.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scrollbar {
    /// Follows the system's scroll bar preference, live.
    #[default]
    System,
    /// Shows while scrolling and fades a second after the last scroll.
    Auto,
    /// Always shown, in a track of its own the text never runs under.
    Always,
    /// Never shown.
    Never,
}

impl Scrollbar {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("system", Self::System),
        ("auto", Self::Auto),
        ("always", Self::Always),
        ("never", Self::Never),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] content_edge`: what the text does where it meets the pane's
/// top edge — the tab bar, or the frame of a split pane.
///
/// One type for the whole road: `bt-gpu` takes it as it is, there is no
/// request to resolve (the precedent of [`CursorMotion`]). The drawing side
/// owns the numbers — how tall the fade is and what it costs the grid — and
/// reads `Line` as `Cut`: the line is the window's chrome, not the grid's.
///
/// It **doesn't enter** `TerminalOptions`: the session never sees it, only
/// the grid's size and the drawing do. Its own field in [`Changes`], for
/// [`Scrollbar`]'s reason. An ordinary key: a value that isn't accepted is
/// the default at launch and leaves the value in effect at save time — a
/// wrong guess here is visible at once and writes nowhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentEdge {
    /// The text fades out as it reaches the top: the pane keeps a strip at
    /// least as tall as the left margin there, a row scrolling or resting in
    /// it thins into the window's background, and a row at rest never enters
    /// it. The cost is a row less at the window heights whose leftover is
    /// shorter than that strip.
    #[default]
    Fade,
    /// The text is cut at the top as in `Cut`, under a hairline in the
    /// divider's colour along the top of the panes.
    Line,
    /// The text is cut where the pane ends, through a letter if it falls so:
    /// every row the height allows, the leftover below the last one.
    Cut,
}

impl ContentEdge {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("fade", Self::Fade),
        ("line", Self::Line),
        ("cut", Self::Cut),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] split_style`: how a split tab sets its panes apart.
///
/// Only the platform shell reads it (the container's layout and look); the
/// session and the drawing never see it. Its own field in [`Changes`], for
/// [`Scrollbar`]'s reason. An ordinary key: a value that isn't accepted is the
/// default at launch and leaves the value in effect at save time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplitStyle {
    /// Every pane a card on the window's ground: a gap round and between
    /// them, rounded corners, no line — a card stands off the ground by its
    /// light and its shadow, the focused one nearer.
    #[default]
    Cards,
    /// The panes touch, one line in the divider's colour between them,
    /// square corners and the plain background: the most room for text.
    Lines,
}

impl SplitStyle {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("cards", Self::Cards), ("lines", Self::Lines)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] tab_details`: whether a row of the side column says where its
/// program stands (the folder and the git branch, or the server) and, while it
/// asks for permission, what it asks — in Activity only, everywhere, or nowhere.
///
/// Only the platform shell reads it (the side column's drawing); its own field
/// in [`Changes`]. An ordinary key: a value that isn't accepted is the default
/// at launch and leaves the value in effect at save time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabDetails {
    /// No details: a row is its name.
    Off,
    /// Details in Activity, where the rows are the programs working for the
    /// user; the plain list stays one line a tab.
    #[default]
    Smart,
    /// Details in every row that has a program to speak of.
    Always,
}

impl TabDetails {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("smart", Self::Smart),
        ("always", Self::Always),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }

    /// Whether a row shows details in the column as it lists now (`activity`).
    pub fn shown(self, activity: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Smart => activity,
            Self::Always => true,
        }
    }
}

/// `[appearance] minimized_panes`: where the capsules of minimized floating panes stand —
/// in a row of their own under the splits, or gathered at the tab's top right corner.
///
/// Only the platform shell reads it (the container's layout and the capsules' drawing); its own
/// field in [`Changes`]. An ordinary key: a value that isn't accepted is the default at launch
/// and leaves the value in effect at save time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MinimizedPanes {
    /// A row under the splits, which slide up to make room for it while a capsule is there and
    /// grow back when the last one goes.
    #[default]
    Strip,
    /// Over the tab's top right corner, under the first pane's bar, standing on the content: the
    /// splits keep their size.
    TopRight,
}

impl MinimizedPanes {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("strip", Self::Strip), ("top_right", Self::TopRight)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] tab_icon_colors`: whether a tab's icon takes the theme's
/// colors or its program's own brand color where it has one.
///
/// Only the platform shell reads it (the tab bar's drawing), with
/// [`Settings::tab_icons`]; the session never sees it. One field of
/// [`Changes`] covers the two, for [`Scrollbar`]'s reason. An ordinary key: a
/// value that isn't accepted is the default at launch and leaves the value in
/// effect at save time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconColors {
    /// The theme's colors only: a raised tile, and a kind's role on the mark.
    #[default]
    Theme,
    /// Programs with a colored brand keep it (a tile takes it as its ground);
    /// the single-color ones and the kinds bateri draws itself don't change.
    Brand,
}

impl IconColors {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("theme", Self::Theme), ("brand", Self::Brand)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] tab_running`: how a tab says a command runs, in the line round its tile.
///
/// Only the platform shell reads it (the tab bar's drawing); the session never sees it. One field
/// of [`Changes`] covers it with [`Settings::tab_icons`], which the shell answers the same way. An
/// ordinary key: a value that isn't accepted is the default at launch and leaves the value in effect
/// at save time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabRunning {
    /// A line with a bright head and a tail that fades, going round.
    #[default]
    Tail,
    /// The same over a faint line that stands all the way round: a running tab is found at a glance.
    TailRing,
    /// The whole line, fading in and out where it stands.
    Breathe,
}

impl TabRunning {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("tail", Self::Tail),
        ("tail_ring", Self::TailRing),
        ("breathe", Self::Breathe),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[appearance] tab_position`: where a window's tabs sit.
///
/// Only the platform shell reads it (the window's layout and the tab list's
/// look); the session and the drawing never see it. Its own field in
/// [`Changes`], for [`Scrollbar`]'s reason. An ordinary key: a value that
/// isn't accepted is the default at launch and leaves the value in effect at
/// save time. One position for every window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabPosition {
    /// A bar in the title row, above the panes.
    #[default]
    Top,
    /// A full-height column at the window's left edge; the title row goes.
    Side,
}

impl TabPosition {
    /// The single list of spellings in the settings file (the same rationale as
    /// [`UnfocusedCaret::NAMES`]).
    pub const NAMES: &'static [(&'static str, Self)] = &[("top", Self::Top), ("side", Self::Side)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[terminal] cursor_radius` and `cursor_glow`: the cursor's **drawing**
/// numbers.
///
/// They **don't enter** `TerminalOptions` and `Session` doesn't see them: both
/// are pure painting, not the terminal's state. The path is the precedent of
/// `cursor_motion` — `Settings::changes` finds the difference, `bt-shell` passes
/// it to `bt_gpu::DisplayLink`, it is applied at save time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaretStyle {
    /// Corner radius, a ratio of the cell **height**.
    ///
    /// `f64`, not `f32`, and the reason is the **diagnostic text**: `ranged_float`
    /// prints the fallen-back value into the message and `f64::from(0.10f32)`
    /// comes to `0.10000000149011612` — the user would see float noise rather
    /// than the number they wrote (found in code review). The narrowing is at the
    /// `bt-gpu` boundary, once rather than per frame.
    pub radius_ratio: f64,
    /// The glow's strength; `0.0` is off, `1.0` is the design's own measure.
    pub glow: f64,
    /// The cursor's state in an unfocused window.
    pub unfocused: UnfocusedCaret,
}

impl Default for CaretStyle {
    fn default() -> Self {
        Self {
            radius_ratio: CURSOR_RADIUS,
            glow: CURSOR_GLOW,
            unfocused: UnfocusedCaret::default(),
        }
    }
}

impl CaretShape {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("block", Self::Block),
        ("underline", Self::Underline),
        ("beam", Self::Beam),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] reduce_motion`: whether animations are reduced.
///
/// **Not a `bool`** and the reason is this file's own rule: the most likely
/// choice is "follow the system" and in a `bool` the only way to express it
/// would be to **delete** the key — keys aren't deleted here, even an unknown key
/// is preserved. A three-valued string keeps all three written down.
///
/// Reading the system's answer is `bt-shell`'s job (`NSWorkspace`); the only
/// information here is **which one** the user wants. The place where the three
/// collapse to a single `bool` is also there, because `bt-gpu` doesn't see
/// AppKit (the crate layering).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReduceMotion {
    /// Follow macOS's Reduce Motion setting.
    #[default]
    System,
    /// Reduce whatever the system says.
    On,
    /// Don't reduce whatever the system says.
    Off,
}

impl ReduceMotion {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("system", Self::System),
        ("on", Self::On),
        ("off", Self::Off),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] smooth_scroll`: whether scrolling in scrollback is smooth or by
/// line steps.
///
/// **Not a `bool`**, the file's string-enum convention ([`ReduceMotion`],
/// `Osc52`): the value is the meaning of the reference's key (`scroll.smooth`),
/// the type is ours.
///
/// Its consumer is `bt-shell` (the precedent of [`CursorMotion`]) and there it
/// collapses **to a single `bool`** with Reduce Motion and `cursor_motion =
/// "snap"`: if one of the three turns motion off, the wheel goes by today's line
/// step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SmoothScroll {
    /// The trackpad follows the finger, the notch glides, at the gesture's end it
    /// settles on a line.
    #[default]
    On,
    /// Line step — the very behavior before `"on"`.
    Off,
}

impl SmoothScroll {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[("on", Self::On), ("off", Self::Off)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] scroll_bounce`: whether what scrolls in a program's view (its lists, its text)
/// is pulled past its ends and springs back, as macOS's own views are, or stops at them.
///
/// **Off by default**, so a program's view stops where the terminal's history stops: the
/// terminal's own scrolling has never bounced, and two feels side by side in one window read
/// as a fault. Pulled past its end, a box also shortens its scroll bar's knob, which is the
/// squeeze people notice. A string enum for the file's convention ([`SmoothScroll`]).
///
/// Its consumer is `bt-shell`, which hands it to the page's drive as a single `bool`
/// (`pencere_drive::Scrolling::elastic`); the terminal's grid does not read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBounce {
    /// Pulled past an end while the fingers hold it, springing back when they let go.
    On,
    /// Stops at the ends.
    #[default]
    Off,
}

impl ScrollBounce {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[("on", Self::On), ("off", Self::Off)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] keypress`: how a glyph typed in the dock arrives.
///
/// **Only drawable names** ([`Self::NAMES`]) and today the reference list in
/// full: names go in as they become drawable — had a name that isn't drawn been
/// accepted in the popup or the file, selecting it would do nothing. The
/// amplitudes are in `bt-gpu`'s
/// `shaders/glyph_fx.wgsl`.
///
/// Its consumer is `bt-gpu` (the precedent of [`CursorMotion`]) and the value
/// goes **raw**: the reduction by `cursor_motion = "snap"` and Reduce Motion is
/// there, in the same place as the cursor's mode. The owner of the durations and
/// the curve is there too.
///
/// The default is **[`Self::Fade`]**: the user explicitly asked for animation
/// and should see it out of the box; the effect that displaces least in the list
/// — the glyph doesn't move from its place, it only appears.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keypress {
    /// The glyph appears instantly.
    Off,
    /// The glyph fades in place from transparent to full color.
    #[default]
    Fade,
    /// The glyph slides up from slightly below the cell and settles into place,
    /// appearing as it slides.
    Rise,
    /// The glyph is born small, for a moment grows a bit past its size and
    /// settles into place.
    Pop,
    /// The glyph emerges extending from its left edge to the right.
    Extrude,
    /// The glyph is born in the theme's `cursor` color and cools to its own color.
    Heat,
    /// The glyph appears in place and a faint copy of it, growing and fading,
    /// disperses over it.
    Echo,
    /// The glyph drops from above the cell, bounces slightly and settles into
    /// place.
    Drop,
    /// First the strokes' core is visible, then the ink spreads to the edges.
    Ink,
    /// The glyph is born squeezed horizontally and stretched vertically, and
    /// opens to its own proportions.
    Squeeze,
}

impl Keypress {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("fade", Self::Fade),
        ("rise", Self::Rise),
        ("pop", Self::Pop),
        ("extrude", Self::Extrude),
        ("heat", Self::Heat),
        ("echo", Self::Echo),
        ("drop", Self::Drop),
        ("ink", Self::Ink),
        ("squeeze", Self::Squeeze),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] erase`: how a glyph erased in the dock goes away.
///
/// [`Keypress`]'s sibling, with the same rules: only drawable names, the raw
/// value to `bt-gpu`. The default is **[`Self::Recede`]** — the departure that
/// displaces least, the glyph shrinks in place and fades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Erase {
    /// The glyph disappears instantly.
    Off,
    /// A circular diaphragm over the glyph closes toward the center.
    Iris,
    /// The glyph is pulled down and toward the caret and fades.
    Undertow,
    /// The glyph grows, disperses outward like a ring and fades.
    Echo,
    /// The glyph's ink disperses: it fades as the edges spread and thin out.
    Bleed,
    /// The glyph splits into horizontal strips, the strips slide sideways in turn
    /// and dissolve.
    Unravel,
    /// The glyph shrinks toward its center, recedes and fades.
    #[default]
    Recede,
    /// The glyph drifts upward as if evaporating, spreading out and fading.
    Sublime,
    /// The glyph breaks into pieces, the pieces rotate slightly, scatter and fall,
    /// and fade.
    Shatter,
}

impl Erase {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("iris", Self::Iris),
        ("undertow", Self::Undertow),
        ("echo", Self::Echo),
        ("bleed", Self::Bleed),
        ("unravel", Self::Unravel),
        ("recede", Self::Recede),
        ("sublime", Self::Sublime),
        ("shatter", Self::Shatter),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[motion] dock_arrival`: how the dock arrives when a new shell gives its
/// first prompt.
///
/// [`Keypress`]'s sibling, with the same rules: only drawable names, the raw
/// value to `bt-gpu` — the reduction by `cursor_motion = "snap"` and Reduce Motion
/// is there, next to the other motion keys.
///
/// The default is **[`Self::Ripple`]**: the user explicitly asked for the arrival
/// to be visible out of the box, not behind a setting.
///
/// A change reaches open panes at save time, but a scene already playing is
/// finished instead of switched; the new kind plays at the next shell's birth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockArrival {
    /// The dock is there from the start, as it always was: the `›` and the
    /// cursor stand while the shell starts, and the path and branch fill in
    /// with the first prompt.
    Off,
    /// Nothing while the shell starts; at the first prompt the dock rises a
    /// little, its lines draw from the left, the `›` pops in, the path and branch
    /// type themselves out and the cursor comes last.
    Type,
    /// Specks of dust drift around the dock while the shell starts; at the
    /// first prompt they are drawn left to right onto the top line, which is
    /// woven behind them.
    Dust,
    /// The top line ripples faintly while the shell starts; at the first prompt
    /// the `›` drops, a ring spreads from where it lands and fades, and the line
    /// settles flat.
    #[default]
    Ripple,
}

impl DockArrival {
    /// The single list of spellings in the settings file, in the order the
    /// settings window lists them.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("type", Self::Type),
        ("dust", Self::Dust),
        ("ripple", Self::Ripple),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[shell] integration`: whether our wrapper is installed into the shell.
///
/// The key's meaning is narrow and deliberately so: **"don't install the
/// wrapper"**. Parsing the marks stays free in every case — seeing a real OSC 133
/// emitted by another tool (or an installation on the far side of SSH) is a gain,
/// not a harm, and that isn't the reason for turning it off either.
///
/// **The only setting not applied at save time** and this is the first exception
/// to the "settings apply at save time" contract: the wrapper is installed at the
/// shell's **birth**, by the time the file is saved the shell is already born.
/// That's why no arm is attached to [`Changes`] and `docs/SETTINGS.md` says in
/// the key's own line that it takes effect **in the next session**.
///
/// Its consumer is `bt-shell` (the precedent of [`CursorMotion`]): it gives the
/// decision, because it is the side that sees which shell is running and where
/// the script is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellIntegration {
    /// If it is a shell we recognize the wrapper is installed; otherwise nothing
    /// happens.
    ///
    /// In zsh and fish the dock opens too and the prompt becomes the terminal's.
    #[default]
    Auto,
    /// The wrapper is installed but the **input line is not taken**: command
    /// blocks and marks work, the dock doesn't open, the prompt is the user's.
    ///
    /// **Not an invented tier, the structure itself.** The dock needs a source
    /// for the line (zsh's ZLE mirror, fish's own drawing read back from the
    /// grid); when the bash (`--rcfile`) script is born, that shell will have
    /// marks but no dock. This value only gives the zsh and fish user the right
    /// to **choose** the same state.
    ///
    /// It replaced `[shell] prompt`: a separate key produced
    /// **two prompts** on screen (the user's in the grid, the dock's below) and
    /// the caret jumped between the two. Saying "the prompt is the user's"
    /// already means "the line is in the grid".
    Blocks,
    /// The wrapper is never installed.
    Off,
}

impl ShellIntegration {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("auto", Self::Auto),
        ("blocks", Self::Blocks),
        ("off", Self::Off),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }

    /// Whether the wrapper will be installed — yes for `auto` and `blocks`.
    pub fn installs_wrapper(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether the dock will open. Whether the shell can mirror is a **separate**
    /// question and `bt-shell` answers it; this is only the user's choice.
    pub fn wants_dock(self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// A remote host's mark: meaning, not color — its color comes
/// from the theme's role ([`crate::Theme::mark_linear`]), so the light/dark
/// switch carries the mark along by itself.
///
/// `None` means "unmarked" (the remote session's `info` today) and **ends** the
/// match in the pattern list ([`host_mark`]): it is the only way to leave a
/// single host caught by a glob unmarked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostMark {
    /// The theme's `error`.
    Production,
    /// The theme's `warning`.
    Staging,
    /// The theme's `success`.
    Development,
    /// Unmarked: the theme's `info`.
    #[default]
    None,
    /// A direct color, `0xRRGGBB` (`"#rrggbb"`). It doesn't change with the theme
    /// and nobody checks that it will be legible on the light theme — the cost is
    /// accepted; the menu never writes it.
    Rgb(u32),
}

/// How a name meets the `[remote] hosts` patterns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MarkSubject {
    /// A host as ssh is given it: a pattern without `@` sees the part after
    /// the last `@` — `deploy@prod` and `prod` are the same machine — and the
    /// menu writes the host without its `user@`.
    #[default]
    Host,
    /// A name whose `@` is no user's: a Kubernetes context names a user and
    /// a cluster as **one** name (kubeadm's `kubernetes-admin@kubernetes`).
    /// Every pattern sees all of it and the menu writes all of it — taken as
    /// a host, an ssh entry for `kubernetes` would color the context, and
    /// the menu would rewrite that entry.
    Whole,
}

impl MarkSubject {
    /// The name a pattern without `@` is matched against, and the one the
    /// menu shows and writes: the host without `user@`, or the whole name.
    pub fn name(self, host: &str) -> &str {
        match self {
            Self::Host => bare_host(host),
            Self::Whole => host,
        }
    }
}

impl HostMark {
    /// The spellings of the named marks in the settings file; `Rgb` isn't a name,
    /// it is the `"#rrggbb"` format.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("production", Self::Production),
        ("staging", Self::Staging),
        ("development", Self::Development),
        ("none", Self::None),
    ];

    /// The spelling in the settings file: the named mark's name ([`Self::NAMES`]),
    /// the direct color's `"#rrggbb"` — the inverse of what the parser reads.
    pub fn written(self) -> String {
        match self {
            Self::Rgb(hex) => format!("#{hex:06x}"),
            named => Self::NAMES
                .iter()
                .find(|(_, mark)| *mark == named)
                .map_or_else(String::new, |(name, _)| (*name).to_owned()),
        }
    }
}

/// One entry of the `[remote] hosts` array: a pattern and its mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRule {
    /// `*` (any string, empty included) and `?` (a single character), case
    /// insensitive; if it carries `@` it matches the whole host, if not the part
    /// after the last `@` ([`host_mark`]).
    pub pattern: String,
    /// `None` when the entry writes only `integration`: it then takes
    /// no part in the mark's match ([`host_mark`]).
    pub mark: Option<HostMark>,
    /// `integration`: the remote shell integration for this host;
    /// `None` leaves it to the mark and the `[remote] integration` key
    /// ([`Settings::integration_for`]). Resolved separately from the mark,
    /// each by its own first matching entry: turning a host's integration off
    /// must not take its color away.
    pub integration: Option<bool>,
    /// `commands`: what the `bateri` command may do on this host ([`CommandLevel`]); `None`
    /// leaves it to the next entry that writes it, and then to `own`. Resolved by
    /// [`Settings::commands_for`], which reads a `full` on a pattern as `own`.
    pub commands: Option<CommandLevel>,
    /// `profiles`: whether the browser profiles of a program that runs on this host are kept at
    /// the host too, so that every Mac that connects to it shares them; `None` leaves it to
    /// the next entry that writes it, and then to `true`. Resolved by [`Settings::profiles_for`].
    pub profiles: Option<bool>,
}

/// The host's mark: that of `rules`'s **first** matching entry, or
/// [`HostMark::None`] if none matches.
///
/// The input is the host the remote session shows (as the user typed it,
/// scheme and port dropped). If the pattern has no `@`, the part of the input
/// after the last `@` is matched — `deploy@prod` and `prod` are the same machine;
/// if the pattern has `@`, the whole input, so `root@*` can be written. The
/// order is in the array, because a TOML table's keys are semantically
/// unordered. A `None` entry ends the match there and the result is `None` too.
///
/// Pure and not on the frame path: `Session` calls it only at the two edges
/// where the remote state and the list change.
pub fn host_mark(rules: &[HostRule], host: &str) -> HostMark {
    subject_mark(rules, host, MarkSubject::Host)
}

/// [`host_mark`] for a name met as `subject` says — a Kubernetes context
/// whole ([`MarkSubject::Whole`]).
pub fn subject_mark(rules: &[HostRule], name: &str, subject: MarkSubject) -> HostMark {
    matching(rules, name, subject)
        .find_map(|(_, rule)| rule.mark)
        .unwrap_or(HostMark::None)
}

/// The first entry matching `host` that writes `integration`, and its
/// index — [`Settings::integration_for`]'s match and the menu's carry.
fn integration_rule(rules: &[HostRule], host: &str, subject: MarkSubject) -> Option<(usize, bool)> {
    matching(rules, host, subject).find_map(|(index, rule)| rule.integration.map(|on| (index, on)))
}

/// The entries of `rules` matching `host`, in order, with their indices — the
/// one match of [`subject_mark`] and [`integration_rule`].
fn matching<'a>(
    rules: &'a [HostRule],
    host: &'a str,
    subject: MarkSubject,
) -> impl Iterator<Item = (usize, &'a HostRule)> + 'a {
    let bare = subject.name(host);
    rules.iter().enumerate().filter(move |(_, rule)| {
        let subject = if rule.pattern.contains('@') {
            host
        } else {
            bare
        };
        glob_matches(&rule.pattern, subject)
    })
}

/// Whether a host entry is a pattern and not a name: it carries `*` or `?`.
fn is_pattern(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// A pattern with `*` and `?`, case insensitive; no class (`[a-z]`) or set
/// (`{a,b}`) — those would mean a separate glob library.
///
/// Both sides are lowered to lowercase **once** and the comparison is over
/// character sequences: case folding can expand one character into several
/// (`İ`), so folding character by character would shift what `?` counts.
/// Backtracking goes only to the last `*` — the classic linear matcher.
fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0, 0);
    // The last `*`'s position in the pattern and how far into the text it has
    // swallowed at that moment.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((at, swallowed)) => {
                    p = at + 1;
                    t = swallowed + 1;
                    star = Some((at, swallowed + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// `[remote] download_conflict`: what a download does when its name already
/// exists in the target folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DownloadConflict {
    /// The sheet asks: Keep both / Replace.
    #[default]
    Ask,
    /// The new item takes a free name (`report 2.pdf`).
    KeepBoth,
    /// The new item replaces the old one.
    Replace,
}

impl DownloadConflict {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("ask", Self::Ask),
        ("keep_both", Self::KeepBoth),
        ("replace", Self::Replace),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// A folder key's text (`"~/Downloads"`) → the path, `~` expanded to `home`.
/// `None` if the text names no absolute folder (the parser already rejected it)
/// or it starts with `~` and there is no home directory.
pub fn expand_home(text: &str, home: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    if text == "~" {
        return home.map(std::path::Path::to_path_buf);
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    text.starts_with('/')
        .then(|| std::path::PathBuf::from(text))
}

/// `[remote]`'s remote file keys: downloading. (The keys of the preview a ⌘-click used to
/// make, `preview_*`, are no longer read: a file that still has them keeps them, silently.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFiles {
    /// `download_dir`: where "Download to Downloads" puts an item, as written.
    pub download_dir: String,
    /// `download_conflict`: an existing name in the target folder.
    pub download_conflict: DownloadConflict,
    /// `download_notify`: a transfer that ends while bateri is in the background
    /// sends a notification.
    pub download_notify: bool,
}

impl Default for RemoteFiles {
    fn default() -> Self {
        Self {
            download_dir: "~/Downloads".to_owned(),
            download_conflict: DownloadConflict::default(),
            download_notify: true,
        }
    }
}

/// `[remote] stats`: how the remote host's load shows at the right of the ssh
/// status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteStatsMode {
    /// `cpu ▂▃▅▇▅▃▂▁ 23%  mem 61%` — the last eight CPU samples and the numbers.
    Sparkline,
    /// `cpu 23%  mem 61%`.
    Numbers,
    /// Nothing while nothing is past its threshold, then only the values that
    /// are: the dock stays quiet about a server that is fine, and the server's
    /// card (the click on `host`) has the numbers.
    #[default]
    Alerts,
    /// No indicator and no sampling.
    Off,
}

impl RemoteStatsMode {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] = &[
        ("sparkline", Self::Sparkline),
        ("numbers", Self::Numbers),
        ("alerts", Self::Alerts),
        ("off", Self::Off),
    ];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }
}

/// `[remote] stats_interval`'s accepted range, in seconds — a **design
/// constant**, not a measurement. The lower end keeps the
/// sampling far below the display's rate (zero frames when idle:
/// at most one frame per sample) and one request per round trip on the shared
/// helper session; above a minute the sparkline's eight samples would span
/// most of ten minutes and stop reading as "now".
pub const STATS_INTERVAL_RANGE: std::ops::RangeInclusive<u8> = 2..=60;

/// `[remote] stats` and `stats_interval`: the load indicator of
/// the ssh status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteStatsSettings {
    /// `stats`: the indicator's form, or off.
    pub mode: RemoteStatsMode,
    /// `stats_interval`, seconds between two samples, within
    /// [`STATS_INTERVAL_RANGE`].
    pub interval: u8,
}

impl Default for RemoteStatsSettings {
    /// Three seconds: `uptime`'s feel — a change shows within a breath, and
    /// eight samples cover the last half minute. A design constant.
    fn default() -> Self {
        Self {
            mode: RemoteStatsMode::default(),
            interval: 3,
        }
    }
}

/// Retired keys: they stay in the file, are **not read**, and leave a
/// diagnostic when seen.
///
/// The repo's rule is "an unknown key is preserved, a key is not deleted";
/// retirement is that rule's third state. Silently ignoring would be wrong — the
/// user would think the line they wrote does something; deleting would be wrong
/// too, because we don't touch the file. The diagnostic is between the two: the
/// line stays in place and the subtitle says where to look.
const RETIRED: &[(&str, &str)] = &[(
    "prompt",
    // `[shell] prompt` as a separate key produced two prompts on
    // screen; the choice moved to `integration`'s third value.
    "`shell.prompt` is no longer read; use `shell.integration = \"blocks\"` \
     to keep your own prompt",
)];

/// Everything the user can change — parsed and validated.
///
/// The fields are `pub`: the type is a record, it carries no behavior. The path
/// that establishes the value's validity is [`Settings::parse`]; a `Settings`
/// built by hand can skip these rules and that is deliberately allowed (the
/// tests build them that way).
///
/// No `Eq`: [`FontOptions::size`] is `f64`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `[terminal] scrollback`: the rows kept in history, `0..=SCROLLBACK_MAX`.
    pub scrollback: usize,
    /// `[terminal] cursor`: the cursor's **default** shape; an application can
    /// override it with DECSCUSR ([`CaretShape`]).
    pub cursor: CaretShape,
    /// `[terminal] cursor_blink`: whether the cursor blinks ([`CursorBlink`]).
    pub cursor_blink: CursorBlink,
    /// `[terminal] cursor_radius` + `cursor_glow` + `cursor_unfocused`:
    /// the cursor's drawing numbers ([`CaretStyle`]). Doesn't enter
    /// `TerminalOptions`.
    pub caret: CaretStyle,
    /// `[terminal] cursor_blink_interval`: the blink's **half period**, in seconds.
    ///
    /// A field separate from [`Self::caret`], because the destination is
    /// separate: the drawing numbers go to `Frame`, this goes to `bt_gpu::blink`.
    /// `Changes::caret` carries both — the precedent of `Changes::motion`'s two
    /// keys.
    pub blink_interval: f64,
    /// `[appearance] theme`: [`SYSTEM_THEME`] or a theme **name** —
    /// `themes/{name}.toml` or an embedded theme. The name is valid in form (not
    /// empty, no `/`); whether it exists requires the file system and is in
    /// `bt-shell`'s name resolution.
    pub theme: String,
    /// `[appearance] light_theme`: the light appearance's theme when
    /// `theme = "system"`. A **separate** key from `theme`: choosing a fixed
    /// theme from the menu writes only `theme` ([`Settings::with_theme`]) and the
    /// user's light/dark pair stays in place.
    pub light_theme: String,
    /// `[appearance] dark_theme`: the dark appearance's theme when
    /// `theme = "system"`.
    pub dark_theme: String,
    /// `[appearance] content_edge`: what the text does at the pane's top edge
    /// ([`ContentEdge`]). Doesn't enter `TerminalOptions`.
    pub content_edge: ContentEdge,
    /// `[appearance] minimum_contrast`: the least contrast ratio a program's
    /// text keeps against its own ground when drawn, `1` = off
    /// ([`MINIMUM_CONTRAST_RANGE`]). Goes to every session
    /// (`Session::set_minimum_contrast`); doesn't enter `TerminalOptions`.
    pub minimum_contrast: f64,
    /// `[appearance] dim_unfocused_splits`: whether the panes of a split tab
    /// that don't hold the focus sit under a veil of the theme's background.
    /// Off by default: a split tab tells its focused pane by the pane itself
    /// (a card standing nearer, the cursor). Doesn't enter `TerminalOptions`.
    pub dim_unfocused_splits: bool,
    /// `[appearance] focus_frame`: whether the focused pane of a split tab is
    /// drawn with a line in the accent round it (`Theme::focus_frame_srgb`).
    /// Off by default: a card standing nearer and the cursor tell it. Doesn't
    /// enter `TerminalOptions`.
    pub focus_frame: bool,
    /// `[appearance] split_style`: cards on a ground or panes divided by a
    /// line ([`SplitStyle`]). Doesn't enter `TerminalOptions`.
    pub split_style: SplitStyle,
    /// `[appearance] tab_details`: what a row of the side column says beyond its
    /// name ([`TabDetails`]). Doesn't enter `TerminalOptions`.
    pub tab_details: TabDetails,
    /// `[appearance] minimized_panes`: where the capsules of minimized floating panes stand
    /// ([`MinimizedPanes`]). Doesn't enter `TerminalOptions`.
    pub minimized_panes: MinimizedPanes,
    /// `[appearance] resize_in_steps`: whether a window dragged by its edge
    /// grows and shrinks a whole cell at a time, so a lone pane's text keeps
    /// the same margin on both sides and the top edge's strip its least
    /// height. Off by default: the window follows the pointer, and what the
    /// width leaves under a column stays inside the right margin. Doesn't
    /// enter `TerminalOptions`.
    pub resize_in_steps: bool,
    /// `[appearance] tab_icons`: whether a tab's chip shows the program it
    /// runs as an icon before its title — the program's mark on a tile, like
    /// an application's icon, a split tab's as a deck — or, off, only the small
    /// indicator a tab had before icons (a question, a ring, a tick, a dot, an
    /// arrow). On by default. Doesn't enter `TerminalOptions`.
    pub tab_icons: bool,
    /// `[appearance] tab_icon_colors`: theme colors or brand colors for the
    /// icon ([`IconColors`]). Doesn't enter `TerminalOptions`.
    pub tab_icon_colors: IconColors,
    /// `[appearance] tab_running`: how a tab says a command runs ([`TabRunning`]). Doesn't enter
    /// `TerminalOptions`.
    pub tab_running: TabRunning,
    /// `[appearance] tab_position`: the tabs in a bar at the top or in a column
    /// at the left ([`TabPosition`]). Doesn't enter `TerminalOptions`.
    pub tab_position: TabPosition,
    /// `[font] family` and `size`.
    pub font: FontOptions,
    /// `[clipboard] osc52`: `"copy"` or `"off"`.
    pub osc52: Osc52,
    /// `[motion] cursor_motion`: the cursor's glide style.
    pub cursor_motion: CursorMotion,
    /// `[motion] reduce_motion`: whether animations are reduced.
    pub reduce_motion: ReduceMotion,
    /// `[motion] smooth_scroll`: whether scrolling in scrollback is smooth.
    pub smooth_scroll: SmoothScroll,
    /// `[motion] scroll_bounce`: whether a program view's boxes bounce at their ends.
    pub scroll_bounce: ScrollBounce,
    /// `[motion] keypress`: the effect of a glyph typed in the dock.
    pub keypress: Keypress,
    /// `[motion] erase`: the effect of a glyph erased in the dock.
    pub erase: Erase,
    /// `[motion] dock_arrival`: how the dock arrives at a new shell's first
    /// prompt ([`DockArrival`]).
    pub dock_arrival: DockArrival,
    /// `[shell] integration`: whether the shell wrapper is installed. Takes effect
    /// **in the next session** ([`ShellIntegration`]).
    pub shell_integration: ShellIntegration,
    /// `[shell] completion_list`: whether the shell hands Tab's matches to the
    /// terminal to show ([`crate::Session::completion`]). A shell started while it is
    /// off never does; one that does is told no from the moment it is turned
    /// off. Doesn't enter `TerminalOptions`.
    pub shell_completion_list: bool,
    /// `[shell] ports`: whether the dock's context row shows the TCP ports the
    /// pane's programs listen on (`↗ :3000`), and Shell ▸ Open Port ▸ lists
    /// them. Takes effect at once. Doesn't enter `TerminalOptions`.
    pub shell_ports: bool,
    /// `[shell] python_env`: whether the dock's context row starts with the
    /// active Python environment, as `activate` puts it in front of the
    /// prompt (`(.venv) 3.12`). Takes effect at once. Doesn't enter
    /// `TerminalOptions`.
    pub shell_python_env: bool,
    /// `[shell] node_version`: whether the dock's context row shows the Node
    /// version that runs, after the branch, in a Node project
    /// (`node 22.11`). Takes effect at once. Doesn't enter `TerminalOptions`.
    pub shell_node_version: bool,
    /// `[terminal] confirm_close`: when to ask on close ([`ConfirmClose`]).
    /// Doesn't enter `TerminalOptions`.
    pub confirm_close: ConfirmClose,
    /// `[terminal] restore_windows`: what comes back after quitting
    /// ([`RestoreWindows`]). Doesn't enter `TerminalOptions`.
    pub restore_windows: RestoreWindows,
    /// `[terminal] keep_running`: when the programs outlive bateri
    /// ([`KeepRunning`]). Doesn't enter `TerminalOptions`.
    pub keep_running: KeepRunning,
    /// `[commands] level`: what the `bateri` command may do on this Mac ([`CommandLevel`]).
    pub commands_level: CommandLevel,
    /// `[agents] claude_integration`: whether bateri works with Claude Code; today, its last reply under its tab
    /// (`bateri message`, from a hook the shell function adds to the sessions it starts).
    /// On by default; the file turns it off, and then nothing is added to a session. Doesn't
    /// enter `TerminalOptions`.
    pub agents_claude_integration: bool,
    /// `[agents] claude_skill`: whether the Claude Code sessions bateri starts are taught the
    /// `bateri` command, by a skill the session alone is given (`--plugin-dir`; nothing is written
    /// to Claude Code's own files). Off by default; the file turns it on. Doesn't enter
    /// `TerminalOptions`.
    pub agents_claude_skill: bool,
    /// `[feedback] haptics`: whether the trackpad vibrates at all, for a program's view and for
    /// the `bateri haptic` command. On by default. Doesn't enter `TerminalOptions`.
    pub feedback_haptics: bool,
    /// `[feedback] sounds`: whether sounds play at all, for a program's view and for the
    /// `bateri sound` command. On by default. Doesn't enter `TerminalOptions`.
    pub feedback_sounds: bool,
    /// `[feedback] apps`: whether the programs' views may vibrate and play sounds; off, only what
    /// the person runs themselves (`bateri haptic`, `bateri sound`) and what bateri plays of its
    /// own does. On by default. Doesn't enter `TerminalOptions`.
    pub feedback_apps: bool,
    /// `[terminal] scrollbar`: when the scroll bar shows ([`Scrollbar`]).
    /// Doesn't enter `TerminalOptions`.
    pub scrollbar: Scrollbar,
    /// `[remote] hosts`: the remote hosts' mark patterns, in the file's order
    /// (matching is [`host_mark`]). Empty by default.
    pub remote_hosts: Vec<HostRule>,
    /// `[remote]`'s download keys ([`RemoteFiles`]).
    pub remote_files: RemoteFiles,
    /// `[remote] stats` and `stats_interval` ([`RemoteStatsSettings`]).
    pub remote_stats: RemoteStatsSettings,
    /// `[hotkey_window]`: the window a shortcut slides in from the edge of the screen
    /// ([`HotkeyWindowSettings`]). Doesn't enter `TerminalOptions`.
    pub hotkey_window: HotkeyWindowSettings,
    /// `[remote] integration`: whether a plain `ssh` sets up the shell
    /// integration on the server, and whether it asks first. The host's own
    /// entry comes first ([`Self::integration_for`]). Like `osc52`, a
    /// value that is not accepted and an unusable file turn it **off**: a wrong
    /// guess here writes to servers silently. The `true` and `false` of the
    /// earlier versions read as `"ask"` and `"off"`.
    pub remote_integration: RemoteIntegration,
    /// `[apps] sources`: where the programs bateri keeps up to date publish their releases, as
    /// written (`user/repo`, an `https://` address or a `file:///` one — [`app_source_address`]
    /// reads them), in the file's order. `["bateri/textpen"]` unless the file writes the key;
    /// written, even empty, the file's list is the list.
    pub apps_sources: Vec<String>,
    /// Whether `apps_sources` is **all** that the file wrote: `false` when an entry was dropped
    /// (it names nothing) or the key was not accepted and the list is the previous one (or the
    /// default). A program is deleted from the computer because it left the list, and a list that
    /// is not the person's whole one must not do that: a typed address with a mistake in it would
    /// otherwise delete the program it was meant to be, with the key approved for it.
    pub apps_sources_whole: bool,
    /// `[apps] open_with`: the program that opens a file or a folder clicked in a terminal, by its
    /// name (what `pencere_host::apps::is_name` says a name is); `"textpen"` unless the file writes
    /// the key. Empty is `Nothing`: no path is a link. A value that is neither is not accepted and
    /// the previous one stays ([`app_open_with`]).
    pub apps_open_with: String,
    /// `[apps] open_links_with`: the program that opens a web address (`http`, `https`) ⌘-clicked in
    /// a terminal, by its name (`"browserpen"`); `""` is the system browser. `None` when the file
    /// does not write the key: the person has not decided, and the first such click asks
    /// ([`app_open_links_with`]). A value that is neither a name nor `""` is not accepted and the
    /// previous one stays.
    pub apps_open_links_with: Option<String>,
    /// `[keys]`: the shortcuts the file gives the commands, by the command's fixed name, in the
    /// file's order. A command that has no entry has its default; the names are the shell
    /// layer's, and an entry for a name it does not know is kept here and reported there.
    pub keys: Vec<KeyEntry>,
}

impl Default for Settings {
    /// The values in effect when there is no file and when a key is missing.
    ///
    /// `scrollback` was `bt-shell`'s `SCROLLBACK` constant before settings
    /// existed; the value stayed the same, its owner moved here. The theme follows the system's
    /// appearance: the embedded `bateri-light` on light, the embedded `bateri` on
    /// dark.
    ///
    /// OSC 52 is **on** (`copy`): vim over ssh having its copy arrive in the
    /// local clipboard is expected behavior from a terminal and alacritty's
    /// default too. The cost: a remote program running in the background can
    /// write to the clipboard too; it can't read. It is not the startup value in
    /// an unusable file ([`Settings::for_unusable_file`]).
    fn default() -> Self {
        Self {
            scrollback: 10_000,
            cursor: CaretShape::default(),
            cursor_blink: CursorBlink::default(),
            caret: CaretStyle::default(),
            blink_interval: CURSOR_BLINK_INTERVAL,
            theme: SYSTEM_THEME.to_owned(),
            light_theme: "bateri-light".to_owned(),
            dark_theme: "bateri".to_owned(),
            content_edge: ContentEdge::default(),
            minimum_contrast: MINIMUM_CONTRAST,
            dim_unfocused_splits: false,
            focus_frame: false,
            split_style: SplitStyle::default(),
            tab_details: TabDetails::default(),
            minimized_panes: MinimizedPanes::default(),
            resize_in_steps: false,
            tab_icons: true,
            tab_icon_colors: IconColors::default(),
            tab_running: TabRunning::default(),
            tab_position: TabPosition::default(),
            font: FontOptions::default(),
            osc52: Osc52::Copy,
            cursor_motion: CursorMotion::default(),
            reduce_motion: ReduceMotion::default(),
            smooth_scroll: SmoothScroll::default(),
            scroll_bounce: ScrollBounce::default(),
            keypress: Keypress::default(),
            erase: Erase::default(),
            dock_arrival: DockArrival::default(),
            shell_integration: ShellIntegration::default(),
            shell_completion_list: true,
            shell_ports: true,
            shell_python_env: true,
            shell_node_version: true,
            confirm_close: ConfirmClose::default(),
            restore_windows: RestoreWindows::default(),
            keep_running: KeepRunning::default(),
            commands_level: CommandLevel::default(),
            agents_claude_integration: true,
            agents_claude_skill: false,
            feedback_haptics: true,
            feedback_sounds: true,
            feedback_apps: true,
            scrollbar: Scrollbar::default(),
            remote_hosts: Vec::new(),
            remote_files: RemoteFiles::default(),
            remote_stats: RemoteStatsSettings::default(),
            hotkey_window: HotkeyWindowSettings::default(),
            remote_integration: RemoteIntegration::default(),
            apps_sources: DEFAULT_APP_SOURCES
                .iter()
                .map(|source| (*source).to_owned())
                .collect(),
            apps_sources_whole: true,
            apps_open_with: DEFAULT_APP_OPEN_WITH.to_owned(),
            apps_open_links_with: None,
            keys: Vec::new(),
        }
    }
}

/// `[remote] integration`: whether a plain `ssh` puts bateri's files on a
/// server, and whether bateri asks first.
///
/// What a host's own entry says (`integration = true | false`) comes before
/// this ([`Settings::integration_for`]), and a server bateri already put its
/// files on is not asked about again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteIntegration {
    /// Sets the server up without asking.
    Auto,
    /// Asks in the terminal the first time a server is reached from this Mac,
    /// before anything is written there. The answer is kept.
    #[default]
    Ask,
    /// Never writes to a server.
    Off,
}

impl RemoteIntegration {
    /// The single list of spellings in the settings file.
    pub const NAMES: &'static [(&'static str, Self)] =
        &[("auto", Self::Auto), ("ask", Self::Ask), ("off", Self::Off)];

    /// The spelling in the settings file.
    pub fn name(self) -> &'static str {
        name_in(Self::NAMES, self)
    }

    /// Whether a plain `ssh` may be taken over at all: yes for `auto` and `ask`.
    pub fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// The result of a file that could be parsed: the values and the ones not
/// accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub settings: Settings,
    /// Not in the file's order but **in key reading order**; if empty the file
    /// is clean.
    pub diagnostics: Vec<Diagnostic>,
    /// `[remote] integration` is still the `true`/`false` of the earlier
    /// versions. It reads as `"ask"`/`"off"` already; the file says so after
    /// [`SettingsEdit::RemoteIntegrationUpdated`].
    pub legacy_remote_integration: bool,
}

/// Why a setting wasn't accepted.
///
/// The text is **English**: it appears in the window's subtitle, so it is a UI
/// string; stderr prints a copy of the same text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Dotted key path (`terminal.scrollback`); `None` on a syntax error.
    pub key: Option<&'static str>,
    /// The 1-based line; `None` if the parser gave no position.
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    /// A single line: the window's subtitle is drawn **on the same line** as the
    /// title (a window without a toolbar, checked by eye), a long and
    /// multi-line text would be cut off there.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        f.write_str(&self.message)
    }
}

/// The new value of a single key — what the settings window writes to the file
/// ([`Settings::with_edit`]).
///
/// Typed, not a string: the section, key and TOML type derive from the variant,
/// so the window can't write to the wrong section or with the wrong type. The
/// value's **range** isn't checked — the window's controls take the ranges from
/// here ([`CURSOR_RADIUS_RANGE`] …); even if they didn't, the parser rejects
/// when reading.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsEdit {
    Scrollback(usize),
    Cursor(CaretShape),
    CursorBlink(CursorBlink),
    CursorRadius(f64),
    CursorGlow(f64),
    CursorUnfocused(UnfocusedCaret),
    BlinkInterval(f64),
    ConfirmClose(ConfirmClose),
    RestoreWindows(RestoreWindows),
    KeepRunning(KeepRunning),
    CommandLevel(CommandLevel),
    /// The settings window's "Show its last reply" of Claude Code: `[agents] claude_integration`.
    AgentsClaudeIntegration(bool),
    /// The settings window's "bateri command" of Claude Code ("Teach Claude Code to open panes and
    /// read terminals"): `[agents] claude_skill`.
    AgentsClaudeSkill(bool),
    /// The settings window's "Trackpad vibrations": `[feedback] haptics`.
    FeedbackHaptics(bool),
    /// The settings window's "Sounds": `[feedback] sounds`.
    FeedbackSounds(bool),
    /// The settings window's "Programs": `[feedback] apps`.
    FeedbackApps(bool),
    Scrollbar(Scrollbar),
    Theme(String),
    LightTheme(String),
    DarkTheme(String),
    ContentEdge(ContentEdge),
    MinimumContrast(f64),
    /// An empty string is the default family (the chain): the parser reads
    /// `family = ""` that way and the key isn't deleted.
    FontFamily(String),
    FontSize(f64),
    LineHeight(f64),
    LetterSpacing(f64),
    /// The settings window's and the palette's "Bolder text": `[font] smoothing`.
    FontSmoothing(bool),
    Osc52(Osc52),
    CursorMotion(CursorMotion),
    ReduceMotion(ReduceMotion),
    SmoothScroll(SmoothScroll),
    ScrollBounce(ScrollBounce),
    Keypress(Keypress),
    Erase(Erase),
    DockArrival(DockArrival),
    ShellIntegration(ShellIntegration),
    /// The settings window's "Completion list": `[shell] completion_list`.
    ShellCompletionList(bool),
    /// The settings window's "Show listening ports": `[shell] ports`.
    ShellPorts(bool),
    /// The settings window's "Show Python environment": `[shell] python_env`.
    ShellPythonEnv(bool),
    /// The settings window's "Show Node version": `[shell] node_version`.
    ShellNodeVersion(bool),
    /// The settings window's "Dim unfocused splits": `[appearance]
    /// dim_unfocused_splits`.
    DimUnfocusedSplits(bool),
    /// The settings window's "Focus frame": `[appearance] focus_frame`.
    FocusFrame(bool),
    /// The settings window's "Split style": `[appearance] split_style`.
    SplitStyle(SplitStyle),
    /// The settings window's "Tab details": `[appearance] tab_details`.
    TabDetails(TabDetails),
    /// The settings window's "Minimized panes": `[appearance] minimized_panes`.
    MinimizedPanes(MinimizedPanes),
    /// The settings window's "Resize in steps": `[appearance]
    /// resize_in_steps`.
    ResizeInSteps(bool),
    /// The settings window's "Tab icons": `[appearance] tab_icons`.
    TabIcons(bool),
    /// The settings window's "Icon colors": `[appearance] tab_icon_colors`.
    IconColors(IconColors),
    /// The settings window's "Running tab": `[appearance] tab_running`.
    TabRunning(TabRunning),
    /// View ▸ Tabs ▸ and the settings window's "Tabs": `[appearance]
    /// tab_position`.
    TabPosition(TabPosition),
    /// Shell ▸ Mark … as ▸: the `[remote] hosts` edit that makes
    /// `host`'s mark `mark`. Not a single key's value but the array's entries —
    /// the rule is in this arm of [`Settings::with_edit`]. `host` is the form the
    /// remote session shows (`user@` included, the match's input); the pattern
    /// written is its part without `user@` — or, for a [`MarkSubject::Whole`]
    /// name (a Kubernetes context), all of it. [`HostMark::None`] is the
    /// menu's "None".
    RemoteHostMark {
        host: String,
        mark: HostMark,
        subject: MarkSubject,
    },
    /// The settings window's "Set up shell integration on servers":
    /// `[remote] integration`.
    RemoteIntegration(RemoteIntegration),
    /// The file's `[remote] integration` is still the earlier versions'
    /// `true` or `false`: writes what it reads as (`"ask"` or `"off"`), and
    /// the template's comment above it too when that is the template's own,
    /// byte for byte. Changes nothing in a file that has no such value, so the
    /// edit that [`Parsed::legacy_remote_integration`] asks for ends once it
    /// is written.
    RemoteIntegrationUpdated,
    /// Shell ▸ Set Up bateri on “{host}” (on), where the settings say no for
    /// the host: the `[remote] hosts`
    /// edit after which `host`'s first matching entry that writes
    /// `integration` writes `on` — an explicit choice for this host, even
    /// when it equals what the mark and `[remote] integration` would give.
    /// An entry names a host without its port, so what is said of one server
    /// is kept under that server's own key and not here: a "no" (a *Plain
    /// ssh*, a removal) always, and the yes of Set Up wherever the settings
    /// do not refuse the host. The application writes no `off` with it.
    /// The rule is in [`with_host_integration`]; `host` is as in
    /// [`Self::RemoteHostMark`].
    RemoteHostIntegration {
        host: String,
        on: bool,
    },
    /// As written in the file (`~` unexpanded).
    DownloadDir(String),
    DownloadConflict(DownloadConflict),
    DownloadNotify(bool),
    RemoteStats(RemoteStatsMode),
    /// Seconds.
    StatsInterval(u8),
    /// `[hotkey_window] depth`, in percent of the screen: a drag of any edge of the window writes
    /// it, and `span` with it ([`HOTKEY_SIZE_RANGE`]).
    HotkeyDepth(u8),
    /// `[hotkey_window] span`, in percent of the screen ([`HOTKEY_SIZE_RANGE`]).
    HotkeySpan(u8),
    /// `[hotkey_window] shortcut`: `None` writes `""` (no shortcut). The Settings page writes it
    /// by recording a key (`bateri config` refuses the path: a key for every application is
    /// the person's to give).
    HotkeyShortcut(Option<Shortcut>),
    /// `[hotkey_window] position`.
    HotkeyPosition(HotkeyPosition),
    /// `[hotkey_window] screen`.
    HotkeyScreen(HotkeyScreen),
    /// `[hotkey_window] spaces`.
    HotkeySpaces(HotkeySpaces),
    /// `[hotkey_window] hide_on_click_away`.
    HotkeyHideOnClickAway(bool),
    /// `[hotkey_window] animate`.
    HotkeyAnimate(bool),
    /// One feature choice of `family` (`ss01 = true` under `[font.features."Family"]`):
    /// `Some` writes the line, `None` removes it (the font's own default again). The family
    /// is found ignoring case and written as given when its table is new. Everything else in
    /// the file — comments, other families, unknown keys — stays where it is.
    FontFeature {
        family: String,
        tag: String,
        on: Option<bool>,
    },
    /// Settings ▸ Keyboard: the `[keys]` line of the command `name`. `None` removes the line (the
    /// command is back to its default); an empty list writes `""` (no shortcut); one shortcut a
    /// string, two a list. The name is the shell layer's: it is written as given.
    Shortcut {
        name: String,
        shortcuts: Option<Vec<Shortcut>>,
    },
    /// Settings ▸ Keyboard's Restore Defaults…: removes the `[keys]` lines of these names — the
    /// ones the shell layer knows. A comment and a line of another name stay.
    DefaultShortcuts {
        names: Vec<String>,
    },
    /// Settings ▸ Apps: the whole `[apps] sources` list, as the window wants it written (an entry
    /// added, one taken out). Written as given; the entries are the window's to have checked
    /// ([`app_source_address`] reads them back).
    AppsSources(Vec<String>),
    /// Settings ▸ Apps ▸ Files ▸ Open with: the program's name, or the empty text for `Nothing`.
    AppsOpenWith(String),
    /// Settings ▸ Apps ▸ Links, and the answer to the one-time note: the program that opens a web
    /// address, by its name, or the empty text for the system browser.
    AppsOpenLinksWith(String),
}

impl SettingsEdit {
    /// The edited key's dotted path (`terminal.cursor`) — the same as
    /// [`Diagnostic::key`] that appears in the parser's diagnostic; the settings
    /// window finds its row with this.
    pub fn path(&self) -> &'static str {
        self.place().2
    }

    /// The section, the key and the dotted path the diagnostic carries
    /// (`Diagnostic::key` wants `'static`, so all three are constants).
    fn place(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Scrollback(_) => ("terminal", "scrollback", "terminal.scrollback"),
            Self::Cursor(_) => ("terminal", "cursor", "terminal.cursor"),
            Self::CursorBlink(_) => ("terminal", "cursor_blink", "terminal.cursor_blink"),
            Self::CursorRadius(_) => ("terminal", "cursor_radius", "terminal.cursor_radius"),
            Self::CursorGlow(_) => ("terminal", "cursor_glow", "terminal.cursor_glow"),
            Self::CursorUnfocused(_) => {
                ("terminal", "cursor_unfocused", "terminal.cursor_unfocused")
            }
            Self::BlinkInterval(_) => (
                "terminal",
                "cursor_blink_interval",
                "terminal.cursor_blink_interval",
            ),
            Self::ConfirmClose(_) => ("terminal", "confirm_close", "terminal.confirm_close"),
            Self::RestoreWindows(_) => ("terminal", "restore_windows", "terminal.restore_windows"),
            Self::KeepRunning(_) => ("terminal", "keep_running", "terminal.keep_running"),
            Self::CommandLevel(_) => ("commands", "level", "commands.level"),
            Self::AgentsClaudeIntegration(_) => {
                ("agents", "claude_integration", "agents.claude_integration")
            }
            Self::AgentsClaudeSkill(_) => ("agents", "claude_skill", "agents.claude_skill"),
            Self::FeedbackHaptics(_) => ("feedback", "haptics", "feedback.haptics"),
            Self::FeedbackSounds(_) => ("feedback", "sounds", "feedback.sounds"),
            Self::FeedbackApps(_) => ("feedback", "apps", "feedback.apps"),
            Self::Scrollbar(_) => ("terminal", "scrollbar", "terminal.scrollbar"),
            Self::Theme(_) => ("appearance", "theme", "appearance.theme"),
            Self::LightTheme(_) => ("appearance", "light_theme", "appearance.light_theme"),
            Self::DarkTheme(_) => ("appearance", "dark_theme", "appearance.dark_theme"),
            Self::ContentEdge(_) => ("appearance", "content_edge", "appearance.content_edge"),
            Self::MinimumContrast(_) => (
                "appearance",
                "minimum_contrast",
                "appearance.minimum_contrast",
            ),
            Self::DimUnfocusedSplits(_) => (
                "appearance",
                "dim_unfocused_splits",
                "appearance.dim_unfocused_splits",
            ),
            Self::FocusFrame(_) => ("appearance", "focus_frame", "appearance.focus_frame"),
            Self::SplitStyle(_) => ("appearance", "split_style", "appearance.split_style"),
            Self::TabDetails(_) => ("appearance", "tab_details", "appearance.tab_details"),
            Self::MinimizedPanes(_) => (
                "appearance",
                "minimized_panes",
                "appearance.minimized_panes",
            ),
            Self::ResizeInSteps(_) => (
                "appearance",
                "resize_in_steps",
                "appearance.resize_in_steps",
            ),
            Self::TabIcons(_) => ("appearance", "tab_icons", "appearance.tab_icons"),
            Self::IconColors(_) => (
                "appearance",
                "tab_icon_colors",
                "appearance.tab_icon_colors",
            ),
            Self::TabRunning(_) => ("appearance", "tab_running", "appearance.tab_running"),
            Self::TabPosition(_) => ("appearance", "tab_position", "appearance.tab_position"),
            Self::FontFamily(_) => ("font", "family", "font.family"),
            Self::FontSize(_) => ("font", "size", "font.size"),
            Self::LineHeight(_) => ("font", "line_height", "font.line_height"),
            Self::LetterSpacing(_) => ("font", "letter_spacing", "font.letter_spacing"),
            Self::FontSmoothing(_) => ("font", "smoothing", "font.smoothing"),
            Self::Osc52(_) => ("clipboard", "osc52", "clipboard.osc52"),
            Self::CursorMotion(_) => ("motion", "cursor_motion", "motion.cursor_motion"),
            Self::ReduceMotion(_) => ("motion", "reduce_motion", "motion.reduce_motion"),
            Self::SmoothScroll(_) => ("motion", "smooth_scroll", "motion.smooth_scroll"),
            Self::ScrollBounce(_) => ("motion", "scroll_bounce", "motion.scroll_bounce"),
            Self::Keypress(_) => ("motion", "keypress", "motion.keypress"),
            Self::Erase(_) => ("motion", "erase", "motion.erase"),
            Self::DockArrival(_) => ("motion", "dock_arrival", "motion.dock_arrival"),
            Self::ShellIntegration(_) => ("shell", "integration", "shell.integration"),
            Self::ShellCompletionList(_) => ("shell", "completion_list", "shell.completion_list"),
            Self::ShellPorts(_) => ("shell", "ports", "shell.ports"),
            Self::ShellPythonEnv(_) => ("shell", "python_env", "shell.python_env"),
            Self::ShellNodeVersion(_) => ("shell", "node_version", "shell.node_version"),
            Self::RemoteHostMark { .. } | Self::RemoteHostIntegration { .. } => {
                ("remote", "hosts", "remote.hosts")
            }
            Self::RemoteIntegration(_) | Self::RemoteIntegrationUpdated => {
                ("remote", "integration", "remote.integration")
            }
            Self::AppsSources(_) => ("apps", "sources", "apps.sources"),
            Self::AppsOpenWith(_) => ("apps", "open_with", "apps.open_with"),
            Self::AppsOpenLinksWith(_) => ("apps", "open_links_with", "apps.open_links_with"),
            Self::DownloadDir(_) => ("remote", "download_dir", "remote.download_dir"),
            Self::DownloadConflict(_) => {
                ("remote", "download_conflict", "remote.download_conflict")
            }
            Self::DownloadNotify(_) => ("remote", "download_notify", "remote.download_notify"),
            Self::RemoteStats(_) => ("remote", "stats", "remote.stats"),
            Self::StatsInterval(_) => ("remote", "stats_interval", "remote.stats_interval"),
            Self::HotkeyDepth(_) => ("hotkey_window", "depth", "hotkey_window.depth"),
            Self::HotkeySpan(_) => ("hotkey_window", "span", "hotkey_window.span"),
            Self::HotkeyShortcut(_) => ("hotkey_window", "shortcut", "hotkey_window.shortcut"),
            Self::HotkeyPosition(_) => ("hotkey_window", "position", "hotkey_window.position"),
            Self::HotkeyScreen(_) => ("hotkey_window", "screen", "hotkey_window.screen"),
            Self::HotkeySpaces(_) => ("hotkey_window", "spaces", "hotkey_window.spaces"),
            Self::HotkeyHideOnClickAway(_) => (
                "hotkey_window",
                "hide_on_click_away",
                "hotkey_window.hide_on_click_away",
            ),
            Self::HotkeyAnimate(_) => ("hotkey_window", "animate", "hotkey_window.animate"),
            // The key is the command's name, which a constant cannot hold: the writers
            // ([`keys::with_shortcut`], [`keys::without_shortcuts`]) take it from the variant.
            Self::Shortcut { .. } | Self::DefaultShortcuts { .. } => ("keys", "", "keys"),
            // The key is the feature's tag, under a table named for the family: the writer
            // ([`font_features::with_feature`]) takes both from the variant.
            Self::FontFeature { .. } => ("font", "features", "font.features"),
        }
    }

    /// The value to be written to the file. Rounded to two decimals: so the
    /// window's slider doesn't write `0.30000000000000004`, and so the value read
    /// is the very value written.
    fn value(&self) -> toml_edit::Value {
        let decimal = |value: f64| toml_edit::Value::from((value * 100.0).round() / 100.0);
        match self {
            // A row count that doesn't fit `i64` is far beyond the ceiling anyway.
            Self::Scrollback(lines) => i64::try_from(*lines).unwrap_or(i64::MAX).into(),
            Self::Cursor(shape) => shape.name().into(),
            Self::CursorBlink(blink) => blink.name().into(),
            Self::CursorUnfocused(unfocused) => unfocused.name().into(),
            Self::ConfirmClose(confirm) => confirm.name().into(),
            Self::RestoreWindows(restore) => restore.name().into(),
            Self::KeepRunning(keep) => keep.name().into(),
            Self::CommandLevel(level) => level.name().into(),
            Self::Scrollbar(scrollbar) => scrollbar.name().into(),
            Self::ContentEdge(edge) => edge.name().into(),
            Self::SplitStyle(style) => style.name().into(),
            Self::TabDetails(details) => details.name().into(),
            Self::MinimizedPanes(place) => place.name().into(),
            Self::IconColors(colors) => colors.name().into(),
            Self::TabRunning(running) => running.name().into(),
            Self::TabPosition(position) => position.name().into(),
            Self::Osc52(mode) => mode.name().into(),
            Self::CursorMotion(motion) => motion.name().into(),
            Self::ReduceMotion(reduce) => reduce.name().into(),
            Self::SmoothScroll(smooth) => smooth.name().into(),
            Self::ScrollBounce(bounce) => bounce.name().into(),
            Self::Keypress(keypress) => keypress.name().into(),
            Self::Erase(erase) => erase.name().into(),
            Self::DockArrival(arrival) => arrival.name().into(),
            Self::ShellIntegration(integration) => integration.name().into(),
            // Not the array itself, but the written entry's `mark`.
            Self::RemoteHostMark { mark, .. } => mark.written().into(),
            // Not the array itself, but the written entry's `integration`.
            Self::RemoteHostIntegration { on, .. } => (*on).into(),
            Self::DownloadConflict(conflict) => conflict.name().into(),
            Self::RemoteStats(mode) => mode.name().into(),
            Self::StatsInterval(seconds) => i64::from(*seconds).into(),
            Self::HotkeyDepth(percent) | Self::HotkeySpan(percent) => i64::from(*percent).into(),
            // The text the file reads back ([`Shortcut::parse_global`]); none is `""`.
            Self::HotkeyShortcut(shortcut) => shortcut
                .map(|shortcut| shortcut.to_string())
                .unwrap_or_default()
                .into(),
            Self::HotkeyPosition(position) => position.name().into(),
            Self::HotkeyScreen(screen) => screen.name().into(),
            Self::HotkeySpaces(spaces) => spaces.name().into(),
            // The line's value; a removal writes none and never asks.
            Self::Shortcut { shortcuts, .. } => keys::value_of(shortcuts.as_deref()),
            Self::DefaultShortcuts { .. } => String::new().into(),
            Self::AppsSources(sources) => sources_value(sources),
            // The line's value; a removal writes none and never asks.
            Self::FontFeature { on, .. } => on.unwrap_or_default().into(),
            Self::RemoteIntegration(mode) => mode.name().into(),
            // Decided from the text in `with_edit`, which is the only caller.
            Self::RemoteIntegrationUpdated => String::new().into(),
            Self::DownloadNotify(on)
            | Self::ShellCompletionList(on)
            | Self::ShellPorts(on)
            | Self::ShellPythonEnv(on)
            | Self::ShellNodeVersion(on)
            | Self::AgentsClaudeIntegration(on)
            | Self::AgentsClaudeSkill(on)
            | Self::FeedbackHaptics(on)
            | Self::FeedbackSounds(on)
            | Self::FeedbackApps(on)
            | Self::DimUnfocusedSplits(on)
            | Self::FocusFrame(on)
            | Self::HotkeyHideOnClickAway(on)
            | Self::HotkeyAnimate(on)
            | Self::ResizeInSteps(on)
            | Self::FontSmoothing(on)
            | Self::TabIcons(on) => (*on).into(),
            Self::CursorRadius(value)
            | Self::CursorGlow(value)
            | Self::BlinkInterval(value)
            | Self::MinimumContrast(value)
            | Self::FontSize(value)
            | Self::LineHeight(value)
            | Self::LetterSpacing(value) => decimal(*value),
            Self::Theme(name)
            | Self::LightTheme(name)
            | Self::DarkTheme(name)
            | Self::FontFamily(name)
            | Self::AppsOpenWith(name)
            | Self::AppsOpenLinksWith(name)
            | Self::DownloadDir(name) => name.as_str().into(),
        }
    }
}

/// The `[apps] sources` value: one line while it fits, one entry a line (with the trailing comma
/// the template's own lists use) once it does not.
fn sources_value(sources: &[String]) -> toml_edit::Value {
    const ONE_LINE: usize = 64;
    let mut array: toml_edit::Array = sources.iter().map(String::as_str).collect();
    let written: usize = sources.iter().map(|source| source.len() + 4).sum();
    if written > ONE_LINE {
        for value in array.iter_mut() {
            value.decor_mut().set_prefix("\n  ");
            value.decor_mut().set_suffix("");
        }
        array.set_trailing_comma(true);
        array.set_trailing("\n");
    }
    array.into()
}

impl Settings {
    /// The `settings.toml` that "Settings…" creates when there is no file: every
    /// key with its description and default value.
    ///
    /// Its owner is the owner of the defaults, i.e. here: a test ties it so that,
    /// once parsed, it gives [`Settings::default`] with no diagnostics. The keys
    /// are **written**, not in a comment — the user changes the value in place,
    /// and choosing a theme from the menu writes the line in place too
    /// ([`Settings::with_theme`]). The cost: if a default changes one day, a user
    /// who has opened the template stays on the old one. Only `family`, which has
    /// no default, is an example in a comment.
    ///
    /// The section headers aren't in a comment: if a key whose comment was
    /// removed were left without a header it would become a root key and would be
    /// **silently** ignored as an unrecognized key.
    ///
    /// The text is English: the file the user opens is a UI string.
    pub const TEMPLATE: &str = r##"# bateri settings. Changes apply as soon as you save this file.
# A key you delete goes back to its default. Values are case-sensitive; one that
# is not understood leaves its key alone and says so under the title — except
# clipboard.osc52 and remote.integration, which turn off instead, and
# terminal.restore_windows, which falls to "layout".

[terminal]
# 0 to 100000. Lines of history kept above the screen.
scrollback = 10000
# "system" | "auto" | "always" | "never". The scroll bar at the right edge:
# system follows "Show scroll bars" in System Settings > Appearance, auto
# shows it while you scroll and fades it a second later, always keeps it on
# screen in a track of its own that the text makes room for, never hides it.
scrollbar = "system"
# "block" | "underline" | "beam". The cursor's default shape: block fills the
# cell, underline sits below it, beam stands at its left edge. Programs such as
# vim may ask for a different shape while they run; this is the shape when none
# is asked for.
cursor = "block"
# "auto" | "on" | "off". Whether the cursor blinks: auto blinks until a program
# asks it to stop (vim in normal mode does), on blinks whatever the program
# says, off never blinks. Blinking asks for two frames a second, so it is off
# unless you choose it; with it on, it stops on its own 15 seconds after the
# window last drew anything and comes back with the next output or keystroke.
cursor_blink = "off"
# 0.0 to 0.5. How round the cursor's corners are, as a fraction of the cell's
# height: 0 is a sharp rectangle, 0.5 rounds a block into a stadium. It scales
# with the font size, so a larger point size keeps the same look.
cursor_radius = 0.10
# 0.0 to 3.0. How strong the soft shadow around the cursor is: 0 turns it off,
# 1 is the designed amount. It scales both how far the shadow reaches and how
# dark it is, because those two are one feeling, not two.
cursor_glow = 1.0
# "hollow" | "solid". What the cursor does while the window is not focused:
# hollow empties it to an outline, solid leaves it as it is. Either way a
# blinking cursor stops blinking until the window is focused again.
cursor_unfocused = "hollow"
# 0.05 to 5.0. Half the blink period in seconds: the cursor stays lit this
# long, then dark this long. Shorter costs more frames — 0.25 asks for four a
# second — and 0.5 is a blink you notice without it tiring the eye.
cursor_blink_interval = 0.5
# "never" | "running" | "always". When closing a tab or window, or quitting,
# asks first: running asks only while a program other than the shell is in
# the foreground (vim, ssh, a build) and names it, always asks even at an idle
# prompt, never closes without asking. Typing exit never asks, and neither do
# programs left running in the background.
confirm_close = "running"
# "all" | "layout" | "off". What comes back when bateri opens again: all
# brings back the windows, tabs and splits, with each pane's scrollback after
# a quit or a restart; layout brings back the windows without the scrollback
# (nothing you saw is written to disk); off writes nothing and deletes what
# was saved. A pane whose program was kept running (keep_running) comes back
# with it under every value; the others start a new shell, or with off do not
# come back.
restore_windows = "all"
# "update" | "crash" | "quit". When the programs running in bateri (vim, a
# build, a session over ssh) outlive it: update keeps them only across an
# update, crash also when bateri crashes or is forced to quit, quit also when
# you quit it — then quitting asks nothing, and Quit and End Programs (⌥⌘Q)
# ends them. The next bateri takes them back with their screens and
# scrollback. Restarting the Mac or logging out ends them.
keep_running = "crash"

[appearance]
# "system" or a theme name. "system" follows the macOS light/dark appearance;
# any other value is a theme used in both — a file themes/NAME.toml next to
# this one, or a built-in theme: "bateri" or "ultraviolet" (dark),
# "bateri-light" or "linen" (light), or a well-known palette such as
# "catppuccin-mocha" or "nord" (the whole list is in View > Theme).
theme = "system"
# Theme names, used while theme = "system".
light_theme = "bateri-light"
dark_theme = "bateri"
# "fade" | "line" | "cut". Where the text meets the tab bar, or the frame
# of a split pane: fade thins a line scrolling up into a strip at least as
# tall as the left margin, so no letter is cut in half — at some window
# heights that costs one line; line cuts the text under a thin line in the
# divider's color; cut cuts it where the pane ends, as before.
content_edge = "fade"
# 1 to 21. The least contrast a program's text keeps against its own
# background: text colored closer than this — white text on a light theme — is
# drawn darker or lighter until it reads. Backgrounds keep their color, and
# box, block and Powerline characters are left as they are, since programs draw
# pictures with them. 1 turns it off; 4.5 and 7 are stricter.
minimum_contrast = 3.0
# true | false. Dims the panes of a split tab that don't have the focus under
# a veil of the theme's background. Off: every pane reads at full strength and
# the focused one is told by the card standing nearer and by the cursor.
dim_unfocused_splits = false
# true | false. Draws a 2 pt line in the theme's accent round the focused pane
# of a split tab. Off: the card standing nearer and the cursor tell it.
focus_frame = false
# "cards" | "lines". How a tab sets its panes apart: cards stand on a ground
# of their own with a gap round them, rounded and lit from above, one pane's
# too; lines lets the panes touch with one thin line between them, for the
# most room.
split_style = "cards"
# "off" | "smart" | "always". What a row of the side column says beyond its
# name: where its program stands (the folder and the git branch, or the
# server) and, while it asks for permission, what it asks. "smart" says it in
# Activity only, "always" in every row with a program to speak of.
tab_details = "smart"
# "strip" | "top_right". Where the capsules of minimized floating panes stand:
# "strip" in a row of their own under the splits, which slide up to make room
# for it; "top_right" over the tab's top right corner, under the first pane's
# bar, where the splits keep their size.
minimized_panes = "strip"
# true | false. Resizes a window a whole cell at a time while you drag its
# edge, so a lone pane's text keeps the same margin on both sides and the
# strip at its top its least height. Off: the window follows the pointer, and
# what the width leaves under a column stays inside the right margin.
resize_in_steps = false
# true | false. Shows the program a tab runs as an icon before its title: the
# program's mark on a tile, like an application's icon, with a line running
# round the tile's edge while a command runs; a split tab shows a deck of
# tiles. Off: no icon, only the small indicator a tab had before icons.
tab_icons = true
# "theme" | "brand". Whether the icon takes the theme's colors, or the program's
# own where it has a colored brand (Claude, Antigravity, Gemini, Qwen); the
# single-color ones and the kinds bateri draws itself stay as they are.
tab_icon_colors = "theme"
# "tail" | "tail_ring" | "breathe". How a tab says a command runs, in the line round
# its icon: a line with a fading tail going round, the same over a faint line that
# stands all the way round, or the whole line fading in and out where it stands.
tab_running = "tail"
# "top" | "side". Where a window's tabs sit: a bar along the top, in the title
# row, or a full-height column at the window's left edge, where the title row
# goes and the traffic lights sit at the column's head. One place for every
# window.
tab_position = "top"

[font]
# A family name as shown in Font Book. Without it bateri uses JetBrains Mono,
# which comes with the app. A character the family lacks is drawn from the
# system font chain when it fits one cell, and a symbol of the private use area
# (a git branch, a folder) from the symbol font that comes with the app; emoji,
# CJK and other wide glyphs stay as boxes.
# family = "Menlo"
# Greater than 0. Size in points.
size = 13
# 0.5 to 2. Line spacing as a multiple of the font's own: 1 is the font's own
# spacing, 1.4 is airy. Below 1 the rows tighten; letters are not clipped, their
# tails and accents overflow onto the neighbouring row.
line_height = 1.0
# 0.5 to 2. Letter spacing as a multiple of the font's own: 1 is the font's own
# spacing, 1.2 opens the columns a little. Letters keep their size and sit in
# the middle of the cell; below 1 they overflow onto the neighbouring column.
letter_spacing = 1.0
# true | false. Draws the text the way macOS thickens it (font smoothing), as
# Terminal.app does: heavier strokes. false is the outline's own weight.
# macOS only; the Linux build reads the value and draws as before.
smoothing = false
# OpenType features of a font, one table per family: the family's name (case
# does not matter; "" is the default font) and a `tag = true|false` line for
# each feature to change. `ss01` or `cv02` does another thing in every font,
# so a choice belongs to its family; a tag the font lacks changes nothing, and
# a feature left out stays as the font ships it.
# [font.features."JetBrains Mono"]
# calt = false

[clipboard]
# "copy" | "off". Lets programs in the terminal, also over ssh, copy text to
# the clipboard (OSC 52): copy allows it, off does not. They can never read it.
osc52 = "copy"

[motion]
# "snap" | "ease" | "spring". How the cursor travels between cells: spring
# glides and eases into place, ease glides for a fixed time, snap jumps there
# at once.
cursor_motion = "spring"
# "system" | "on" | "off". Whether to tone animations down to a short fade:
# system follows the macOS Reduce Motion setting, on and off decide it here.
reduce_motion = "system"
# "on" | "off". How scrolling back through history moves: on follows your
# fingers on a trackpad pixel by pixel, lets a flick coast to a stop, glides a
# mouse wheel notch and settles on a whole line when you let go; off moves
# line by line. Reduce Motion and cursor_motion = "snap" also move line by
# line.
smooth_scroll = "on"
# "on" | "off". Whether lists and text in a program's view, such as a file tree
# or an editor, are pulled past their ends and spring back, as macOS's own
# windows do. off stops them at the end, as the terminal's history does, and
# keeps their scroll bars from squeezing.
scroll_bounce = "off"
# "off" | "fade" | "rise" | "pop" | "extrude" | "heat" | "echo" | "drop" |
# "ink" | "squeeze". How a letter you type in the dock at the bottom of the
# window appears: fade brings it in from clear, rise slides it up into place,
# pop springs it out from small, extrude stretches it out from its left edge,
# heat starts it in the cursor color and cools it to its own, echo sends a
# faint copy of it rippling outward, drop lets it fall into place with a small
# bounce, ink fills it from the middle of its strokes outward, squeeze starts
# it narrow and tall and lets it spring into shape. off shows it at once.
keypress = "fade"
# "off" | "iris" | "undertow" | "echo" | "bleed" | "unravel" | "recede" |
# "sublime" | "shatter". How a letter you delete in the dock goes: iris closes
# a round shutter over it, undertow pulls it down toward the cursor, echo
# swells it outward like a ripple, bleed lets its ink spread thin, unravel
# slides it apart in strips, recede shrinks it away, sublime lets it drift up
# like vapor, shatter breaks it into falling pieces. off removes it at once.
# Pasting, history and deleting a whole word or line are instant. cursor_motion = "snap" turns both off; Reduce Motion
# keeps only a fade for typing.
erase = "recede"
# "off" | "type" | "dust" | "ripple". How the dock at the bottom of a new
# window or tab arrives. Until the shell shows its first prompt the dock waits
# empty, with no prompt mark, no cursor, no folder and no branch. type then
# lifts it a little, draws its lines from the left, pops the prompt mark in,
# types the folder and branch out and brings the cursor last. dust lets
# specks of dust drift around the dock while it waits, then draws them onto
# the top line, which is woven behind them.
# ripple lets the top line ripple faintly while it waits, then drops the
# prompt mark onto it and sends a ring out from where it lands. off shows the
# dock as it is, from the start. Pressing a key, or leaving the window, ends
# it at once; a change applies to windows and tabs opened afterwards.
# cursor_motion = "snap" turns it off; Reduce Motion keeps only a short fade.
dock_arrival = "ripple"

[shell]
# "auto" | "blocks" | "off". Whether bateri sets up the shell so it can report
# where prompts and commands begin and end. auto does it for shells bateri
# knows, and on those shells it also moves the line you type into the dock at
# the bottom of the window and draws the prompt itself. blocks keeps command
# blocks and marks but leaves the line and the prompt to your shell, the way a
# terminal normally works. off never sets anything up.
# Unlike every other key here, this one only takes effect in shells started
# after the change; shells already open keep what they were started with.
integration = "auto"
# true | false. Shows what Tab offers in a list at the cursor: type to narrow
# it, move with the arrows, Return or Tab puts the choice on the line, Esc
# closes it. false leaves the matches to your shell, which prints them under
# the line. A Tab you gave to something else (fzf-tab, a widget of your own)
# is never taken. Turning it off works at once; turning it on, in shells
# started after the change.
completion_list = true
# true | false. Shows the ports your programs listen on at the right of the
# dock's bottom line, like ↗ :3000 for a dev server, and lists them under
# Shell > Open Port. Click one to see them all, Command-click a port to open
# it in your browser. Every program started in the tab counts, in the
# background too; a container's ports and programs run with sudo don't show.
ports = true
# true | false. Starts the dock's bottom line with the Python environment you
# activated, the way activate shows it in front of a prompt: (.venv) 3.12 for
# a virtual environment, (ml) 3.11 for conda. conda's base shows when conda
# shows it in your prompt (its changeps1 setting).
python_env = true
# true | false. Shows the Node version that runs, after the branch, while you
# are in a Node project (a package.json, .nvmrc or .node-version here or above,
# up to the repository's root): node 22.11. It turns yellow when the project's
# .nvmrc or .node-version asks for another version.
node_version = true

[commands]
# "off" | "own" | "screen" | "full". What the bateri command may do from a
# program running on this Mac, an agent or you: "off" takes the command away
# (a program that runs it stops working), "own" lets it see and change this
# Mac's own panes and the windows, groups and tabs made of them only,
# "screen" everything bateri has open, other machines' panes included, and
# "full" also lets it start terminals on other machines and type into or read
# them. Other machines have a level of their own: a commands key in their
# [remote] hosts entry, written like integration below. Turning it off ends
# a program that is using the command here; "full" on a server lets that
# server run commands on this Mac and on your other machines if it is ever
# taken over (bateri runs them for it), and is not given to a pattern like
# prod-*, only to a host's exact name.
level = "own"

[agents]
# true | false. bateri's integration with Claude Code: it shows the last thing
# Claude Code said right under its tab's title, above its status and its folder,
# in the side column's Activity and in the tab list
# (where [appearance] tab_details shows details). It is told by a hook that
# only the Claude Code sessions started from a bateri terminal after the change
# get, for that session alone: nothing is written to Claude Code's own files.
# The terminal's shell (zsh, bash or fish; a server's too, once bateri has set
# its shell up there) starts it with the hook through its `claude` command.
# A `claude` function of your own, an alias that names the program by its path,
# a --settings you pass yourself and a Claude Code started from inside another
# one are left exactly as they are. A Claude Code that a program of yours or the
# `bateri` command starts in a terminal (`bateri split -- claude`) gets the hook too.
claude_integration = true
# true | false. Teaches Claude Code the `bateri` command: a skill that tells it
# how to open a pane beside itself, run something there and read what another
# pane shows. With it, Claude Code also starts a dev server or a watcher in a
# capsule you can open with a click, and opens a login it cannot answer in a
# floating pane for you to type in. The skill reaches only the Claude Code
# sessions started from a bateri terminal after the change, for that session
# alone: nothing is written to Claude Code's own files. It needs the `bateri`
# command ([commands] level is not "off"), and a Claude Code started from inside
# another one is left as it is.
claude_skill = false

[feedback]
# true | false. The trackpad vibrates: what a program's view asks for and what
# `bateri haptic` plays. A trackpad's motor is felt only while a finger is on its
# glass, and only the trackpad the finger is on vibrates. Turning it off ends a
# vibration that is playing.
haptics = true
# true | false. Sounds play, at the system's volume (nothing plays while
# it is muted): what a program's view asks for, in any tab or window, and what
# `bateri sound` plays. Turning it off ends the sounds that are playing.
sounds = true
# true | false. Programs may vibrate the trackpad and play sounds from their view.
# Off, only what you run yourself (`bateri haptic`, `bateri sound`) and what
# bateri plays of its own does, and what a program's view is playing ends. An
# agent that presses a button in a program's view is told what the program asked
# for, whatever this says.
apps = true

[remote]
# Colors the dock of an ssh or mosh session by the host it is on, so a
# production machine is never mistaken for another. A database client (psql,
# mysql, redis-cli, mongosh) is colored by its server's host the same way, and
# kubectl by its Kubernetes context.
# Each entry names a host pattern and a mark: "production" (red), "staging"
# (yellow), "development" (green), "none" (no mark), or a color like
# "#c678dd". In a pattern * stands for any run of characters and ? for one,
# ignoring case; a pattern without @ matches the host after any user@ (a
# context is always matched whole). The first entry that matches wins, so put
# exact names before wide patterns; "none" stops the search. Shell > Mark
# "host" as writes the entry for the host of the ssh tab, the database client
# or the Kubernetes context you are in.
# An entry may also carry commands = "off" | "own" | "screen" | "full", the
# level of the bateri command on that host (see [commands]), alone or with a
# mark.
# And profiles = false: a program that runs on a server has its browsers'
# sign-ins (cookies, local storage) kept at the server too, so that your other
# Macs open it signed in; the copy there is not encrypted and the account bateri
# uses on the server can read it. profiles = false keeps them on this Mac alone:
# the copy at that server is deleted and every Mac that connects leaves it be.
# hosts = [
#   { host = "prod-*", mark = "production" },
#   { host = "*.staging.example.com", mark = "staging" },
#   { host = "rasp", commands = "screen" },
#   { host = "shared-box", profiles = false },
# ]
hosts = []
# "auto" | "ask" | "off". Whether a plain ssh sets up shell integration on
# the server, so the folder (and later command blocks) follow you there too, and
# a terminal there keeps running when the connection drops. bateri writes a few
# small files under ~/.local/share/bateri on the server and never touches its
# rc files. "ask" asks the first time you reach a server from this Mac, once you
# have signed in: the row under the terminal offers Set Up (Enter) or Plain ssh
# (Esc), and Plain ssh keeps that server off for good; "auto" never asks; "off"
# never sets anything up. An entry of hosts decides for its own host:
# integration = true or false.
integration = "ask"
# Folders start with / or ~/.
# Where "Download to Downloads" puts a remote file or folder.
download_dir = "~/Downloads"
# "ask" | "keep_both" | "replace". What a download does when the name already
# exists: ask, keep both (the new one gets a number), or replace the old one.
download_conflict = "ask"
# true | false. Notify when a transfer ends while bateri is in the background.
download_notify = true
# "sparkline" | "numbers" | "alerts" | "off". The remote machine's load at
# the right of the ssh status bar (Linux servers): alerts nothing until a
# value passes its threshold, sparkline shows the last CPU samples and the
# numbers, numbers only the numbers, off nothing and no sampling. Disk joins
# past 85%.
stats = "alerts"
# Seconds between two samples, 2 to 60.
stats_interval = 3

[apps]
# Programs bateri keeps up to date for you, such as the textpen editor. Each
# entry says where a program publishes its releases: user/repo for a GitHub
# project (its latest release), or the full https:// address of an app.json.
# A program runs with your rights on this computer, so a program signed with a
# key you have not approved waits for your approval and is not downloaded.
# Remove in the Apps page of Settings takes the program off this computer at
# once; the servers keep their copies (bateri package remove takes one off).
# An entry taken out of this file by hand only leaves the list: the copy that
# runs here stays until bateri package remove.
sources = ["bateri/textpen"]
# The program that opens a file or a folder you Command-click in a terminal,
# in a floating pane, on the computer the path is on: the name of a program
# from the list above that opens files, or "" for none. Where the program is
# not installed, or with "", a path is not a link.
open_with = "textpen"
# The program that opens a web address you Command-click in a terminal, beside
# the terminal and on the computer the terminal is on: "browserpen", or "" for
# your own browser. Left out, the first click asks. Where browserpen is not
# installed, the address opens in your own browser.
# open_links_with = "browserpen"

[hotkey_window]
# A bateri window, with its tabs, that slides in from the edge of the screen on a
# shortcut, in any application, and goes away on the same shortcut. What runs in it
# keeps running while it is away. Settings > Hotkey Window records the shortcut.
# Window > Show Hotkey Window, the command palette and `bateri hotkey` open it too.
# A key with a modifier (ctrl, option or cmd; shift alone is not enough) such as
# "option+space", a function key (f1 to f20), or one modifier named alone, "option",
# for tapping it twice. "" is none.
shortcut = ""
# "top" | "bottom" | "left" | "right" | "center". The edge it slides in from; "center"
# opens it in the middle of the screen.
position = "top"
# How far in from the edge, in percent of the screen (10 to 100): its height at the top
# and at the bottom and in the center, its width at the left and at the right. Dragging
# an edge of the window writes it and span.
depth = 50
# How far along the edge, in percent of the screen (10 to 100): its width at the top,
# at the bottom and in the center, its height at the left and at the right.
span = 100
# "pointer" | "primary". The screen it opens on: the one the pointer is on, or the one
# with the menu bar.
screen = "pointer"
# "follow" | "stay". "follow" opens it in the Space in front, "stay" in the one it was
# opened in.
spaces = "follow"
# true | false. Hide it when another window or another application is clicked; Window >
# Pin Hotkey Window keeps it until you unpin it, the window closes or bateri quits.
hide_on_click_away = true
# true | false. Slide in and out; off, it appears and goes away at once. Reduce motion
# turns it off too. Where the way in is another screen, it fades in place instead.
animate = true

[keys]
# A command's shortcut, by the command's name (Settings > Keyboard lists them
# all). A name left out keeps the command's own shortcut, "" leaves it with
# none, and a list gives it two. Modifiers: ctrl, option, shift, cmd; the key
# comes last: a character, or left, right, up, down, tab, return, space,
# escape, backspace, delete, home, end, pageup, pagedown, f1 to f20, plus.
# A shortcut of only modifiers (select_tab = "option") sets the modifiers of
# every item of a family such as the tabs' digits. One modifier twice
# ("shift+shift") is that key tapped twice.
# copy_last_output = "shift+cmd+o"
# show_all_tabs = ""
# show_next_tab = ["shift+cmd+]", "ctrl+tab"]
# select_tab = "option"
# command_palette = ["shift+cmd+p", "shift+shift"]
"##;

    /// The startup settings when the file **exists but is unusable** (can't be
    /// read or invalid TOML): the defaults, with only OSC 52 **off**.
    ///
    /// The file may hold the user's `osc52 = "off"` and an unreadable file can't
    /// say so: the clipboard falls to off for a remote program, not to on
    /// A wrong guess on every other key is harmless
    /// and visible (theme, point size); OSC 52's is silent. When the file is
    /// fixed and saved, the live reload applies the value in the file.
    ///
    /// When the file **doesn't exist** it isn't this but [`Settings::default`]:
    /// the user said nothing. The one that decides (`bt-shell`'s loader)
    /// separates the two; the value's owner is here, because it is the defaults'
    /// owner.
    pub fn for_unusable_file() -> Self {
        Self {
            osc52: Osc52::Off,
            // The file may hold `integration = false`; writing to a
            // server is the unsafe direction of the guess, as the clipboard is.
            remote_integration: RemoteIntegration::Off,
            // The file may hold `restore_windows = "off"` (or
            // `"layout"`); writing the scrollback to disk is the invisible side
            // effect, the layout is the visible gain.
            restore_windows: RestoreWindows::Layout,
            ..Self::default()
        }
    }

    /// `settings.toml`'s text → values + diagnostics, or it couldn't be parsed.
    ///
    /// `Err` **only** on invalid TOML; every key-level problem falls into `Ok`'s
    /// diagnostic list and that key takes its default (`osc52` takes off,
    /// [`Settings::parse_keeping`]).
    ///
    /// Wider than invalid TOML syntax: a duplicate key and a number exceeding
    /// TOML's integer limit (`i64`) also drop the whole document —
    /// `scrollback = 99999999999999999999` can't be clamped to the ceiling,
    /// because the value can't be read at all. `docs/SETTINGS.md` says this.
    pub fn parse(text: &str) -> Result<Parsed, Diagnostic> {
        Self::parse_keeping(text, &Settings::default())
    }

    /// [`Settings::parse`], but a value that is **not accepted** takes
    /// `fallback`'s rather than the default — the save-time rule: the caller
    /// supplies the current settings (`bt-shell`'s live reload).
    ///
    /// The reason is the application that can't be undone: if a mistakenly saved
    /// `scrollback = "100000"` fell to the default (ten thousand) while it was
    /// `scrollback = 100000`, ninety thousand rows of history would be deleted at
    /// that moment and fixing the file wouldn't bring them back. The diagnostic
    /// also says the value fallen back to ("using 100000").
    ///
    /// Only a value that isn't accepted: a key that is **not in** the file takes
    /// its default (the file says nothing, a user who deleted the key wants the
    /// default) and a value above the ceiling is clamped to the ceiling (the
    /// intent is clear). If a section has the wrong type (`terminal = 5`) all of
    /// the section's keys count as not accepted.
    ///
    /// **The exceptions are `clipboard.osc52`, `remote.integration` and
    /// `terminal.restore_windows`:** a value that isn't accepted takes the safe
    /// side — `"off"`, `false` and `"layout"` —, not `fallback`'s, even when the
    /// section has the wrong type. The rule's reason was the application that
    /// can't be undone and turning OSC 52 off is reversible; the opposite, a
    /// turn-off mistyped as `"of"` silently keeping the clipboard on, is not
    /// The same holds for writing to a server
    /// and for writing the scrollback to disk: `"layout"` still brings the
    /// windows back, the visible half.
    pub fn parse_keeping(text: &str, fallback: &Settings) -> Result<Parsed, Diagnostic> {
        let doc = document(text)?;
        let mut parsed = Parsed {
            settings: Settings::default(),
            diagnostics: Vec::new(),
            legacy_remote_integration: false,
        };
        let root = doc.as_table();
        match section(text, root, "terminal", &mut parsed.diagnostics) {
            Some(terminal) => {
                if let Some(item) = terminal.get("scrollback") {
                    parsed.settings.scrollback =
                        scrollback(text, item, fallback.scrollback, &mut parsed.diagnostics);
                }
                if let Some(item) = terminal.get("cursor") {
                    parsed.settings.cursor = named_enum(
                        text,
                        item,
                        "terminal.cursor",
                        CaretShape::NAMES,
                        fallback.cursor,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("cursor_blink") {
                    parsed.settings.cursor_blink = named_enum(
                        text,
                        item,
                        "terminal.cursor_blink",
                        CursorBlink::NAMES,
                        fallback.cursor_blink,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("cursor_radius") {
                    parsed.settings.caret.radius_ratio = ranged_float(
                        text,
                        item,
                        "terminal.cursor_radius",
                        CURSOR_RADIUS_RANGE,
                        fallback.caret.radius_ratio,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("cursor_blink_interval") {
                    parsed.settings.blink_interval = ranged_float(
                        text,
                        item,
                        "terminal.cursor_blink_interval",
                        CURSOR_BLINK_RANGE,
                        fallback.blink_interval,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("cursor_unfocused") {
                    parsed.settings.caret.unfocused = named_enum(
                        text,
                        item,
                        "terminal.cursor_unfocused",
                        UnfocusedCaret::NAMES,
                        fallback.caret.unfocused,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("cursor_glow") {
                    parsed.settings.caret.glow = ranged_float(
                        text,
                        item,
                        "terminal.cursor_glow",
                        CURSOR_GLOW_RANGE,
                        fallback.caret.glow,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("confirm_close") {
                    parsed.settings.confirm_close = named_enum(
                        text,
                        item,
                        "terminal.confirm_close",
                        ConfirmClose::NAMES,
                        fallback.confirm_close,
                        &mut parsed.diagnostics,
                    );
                }
                // `fallback` is deliberately not read, as for `osc52`: a value
                // that isn't accepted keeps the layout and writes no scrollback.
                if let Some(item) = terminal.get("restore_windows") {
                    parsed.settings.restore_windows = named_enum(
                        text,
                        item,
                        "terminal.restore_windows",
                        RestoreWindows::NAMES,
                        RestoreWindows::Layout,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("keep_running") {
                    parsed.settings.keep_running = named_enum(
                        text,
                        item,
                        "terminal.keep_running",
                        KeepRunning::NAMES,
                        fallback.keep_running,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = terminal.get("scrollbar") {
                    parsed.settings.scrollbar = named_enum(
                        text,
                        item,
                        "terminal.scrollbar",
                        Scrollbar::NAMES,
                        fallback.scrollbar,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("terminal") => {
                parsed.settings.scrollback = fallback.scrollback;
                parsed.settings.cursor = fallback.cursor;
                parsed.settings.cursor_blink = fallback.cursor_blink;
                parsed.settings.caret = fallback.caret;
                parsed.settings.blink_interval = fallback.blink_interval;
                parsed.settings.confirm_close = fallback.confirm_close;
                parsed.settings.restore_windows = RestoreWindows::Layout;
                parsed.settings.keep_running = fallback.keep_running;
                parsed.settings.scrollbar = fallback.scrollbar;
            }
            None => {}
        }
        // The second is the dotted path in the diagnostic (`Diagnostic::key` wants
        // `'static`), the same idiom as `theme.rs`'s `ANSI_KEYS`; the last is the
        // one that stands in for a value that isn't accepted.
        let names = [
            (
                "theme",
                "appearance.theme",
                &mut parsed.settings.theme,
                &fallback.theme,
            ),
            (
                "light_theme",
                "appearance.light_theme",
                &mut parsed.settings.light_theme,
                &fallback.light_theme,
            ),
            (
                "dark_theme",
                "appearance.dark_theme",
                &mut parsed.settings.dark_theme,
                &fallback.dark_theme,
            ),
        ];
        match section(text, root, "appearance", &mut parsed.diagnostics) {
            Some(appearance) => {
                for (key, path, slot, kept) in names {
                    if let Some(item) = appearance.get(key) {
                        let accepts_system = key == "theme";
                        let diagnostics = &mut parsed.diagnostics;
                        *slot = theme_name(text, item, path, kept, accepts_system, diagnostics)
                            .unwrap_or_else(|| kept.clone());
                    }
                }
                if let Some(item) = appearance.get("content_edge") {
                    parsed.settings.content_edge = named_enum(
                        text,
                        item,
                        "appearance.content_edge",
                        ContentEdge::NAMES,
                        fallback.content_edge,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("minimum_contrast") {
                    parsed.settings.minimum_contrast = ranged_float(
                        text,
                        item,
                        "appearance.minimum_contrast",
                        MINIMUM_CONTRAST_RANGE,
                        fallback.minimum_contrast,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("dim_unfocused_splits") {
                    parsed.settings.dim_unfocused_splits = boolean(
                        text,
                        item,
                        "appearance.dim_unfocused_splits",
                        fallback.dim_unfocused_splits,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("focus_frame") {
                    parsed.settings.focus_frame = boolean(
                        text,
                        item,
                        "appearance.focus_frame",
                        fallback.focus_frame,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("split_style") {
                    parsed.settings.split_style = named_enum(
                        text,
                        item,
                        "appearance.split_style",
                        SplitStyle::NAMES,
                        fallback.split_style,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("tab_details") {
                    parsed.settings.tab_details = named_enum(
                        text,
                        item,
                        "appearance.tab_details",
                        TabDetails::NAMES,
                        fallback.tab_details,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("minimized_panes") {
                    parsed.settings.minimized_panes = named_enum(
                        text,
                        item,
                        "appearance.minimized_panes",
                        MinimizedPanes::NAMES,
                        fallback.minimized_panes,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("resize_in_steps") {
                    parsed.settings.resize_in_steps = boolean(
                        text,
                        item,
                        "appearance.resize_in_steps",
                        fallback.resize_in_steps,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("tab_icons") {
                    parsed.settings.tab_icons = boolean(
                        text,
                        item,
                        "appearance.tab_icons",
                        fallback.tab_icons,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("tab_icon_colors") {
                    parsed.settings.tab_icon_colors = named_enum(
                        text,
                        item,
                        "appearance.tab_icon_colors",
                        IconColors::NAMES,
                        fallback.tab_icon_colors,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("tab_running") {
                    parsed.settings.tab_running = named_enum(
                        text,
                        item,
                        "appearance.tab_running",
                        TabRunning::NAMES,
                        fallback.tab_running,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = appearance.get("tab_position") {
                    parsed.settings.tab_position = named_enum(
                        text,
                        item,
                        "appearance.tab_position",
                        TabPosition::NAMES,
                        fallback.tab_position,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("appearance") => {
                for (_, _, slot, kept) in names {
                    slot.clone_from(kept);
                }
                parsed.settings.content_edge = fallback.content_edge;
                parsed.settings.minimum_contrast = fallback.minimum_contrast;
                parsed.settings.dim_unfocused_splits = fallback.dim_unfocused_splits;
                parsed.settings.focus_frame = fallback.focus_frame;
                parsed.settings.split_style = fallback.split_style;
                parsed.settings.tab_details = fallback.tab_details;
                parsed.settings.minimized_panes = fallback.minimized_panes;
                parsed.settings.resize_in_steps = fallback.resize_in_steps;
                parsed.settings.tab_icons = fallback.tab_icons;
                parsed.settings.tab_icon_colors = fallback.tab_icon_colors;
                parsed.settings.tab_running = fallback.tab_running;
                parsed.settings.tab_position = fallback.tab_position;
            }
            None => {}
        }
        match section(text, root, "font", &mut parsed.diagnostics) {
            Some(font) => {
                let diagnostics = &mut parsed.diagnostics;
                if let Some(item) = font.get("family") {
                    parsed.settings.font.family =
                        font_family(text, item, &fallback.font.family, diagnostics);
                }
                if let Some(item) = font.get("size") {
                    parsed.settings.font.size =
                        font_size(text, item, fallback.font.size, diagnostics);
                }
                if let Some(item) = font.get("line_height") {
                    parsed.settings.font.line_height =
                        line_height(text, item, fallback.font.line_height, diagnostics);
                }
                if let Some(item) = font.get("letter_spacing") {
                    parsed.settings.font.letter_spacing =
                        letter_spacing(text, item, fallback.font.letter_spacing, diagnostics);
                }
                if let Some(item) = font.get("features") {
                    parsed.settings.font.features =
                        font_features::read(text, item, &fallback.font.features, diagnostics);
                }
                if let Some(item) = font.get("smoothing") {
                    parsed.settings.font.smoothing = boolean(
                        text,
                        item,
                        "font.smoothing",
                        fallback.font.smoothing,
                        diagnostics,
                    );
                }
            }
            None if root.contains_key("font") => {
                parsed.settings.font.clone_from(&fallback.font);
            }
            None => {}
        }
        // `fallback` is deliberately not read: a value that isn't accepted falls
        // to off (the exception in the doc above).
        match section(text, root, "clipboard", &mut parsed.diagnostics) {
            Some(clipboard) => {
                if let Some(item) = clipboard.get("osc52") {
                    parsed.settings.osc52 = named_enum(
                        text,
                        item,
                        "clipboard.osc52",
                        Osc52::NAMES,
                        Osc52::Off,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("clipboard") => {
                parsed.settings.osc52 = Osc52::Off;
            }
            None => {}
        }
        match section(text, root, "motion", &mut parsed.diagnostics) {
            Some(motion) => {
                if let Some(item) = motion.get("cursor_motion") {
                    parsed.settings.cursor_motion = named_enum(
                        text,
                        item,
                        "motion.cursor_motion",
                        CursorMotion::NAMES,
                        fallback.cursor_motion,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("reduce_motion") {
                    parsed.settings.reduce_motion = named_enum(
                        text,
                        item,
                        "motion.reduce_motion",
                        ReduceMotion::NAMES,
                        fallback.reduce_motion,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("smooth_scroll") {
                    parsed.settings.smooth_scroll = named_enum(
                        text,
                        item,
                        "motion.smooth_scroll",
                        SmoothScroll::NAMES,
                        fallback.smooth_scroll,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("scroll_bounce") {
                    parsed.settings.scroll_bounce = named_enum(
                        text,
                        item,
                        "motion.scroll_bounce",
                        ScrollBounce::NAMES,
                        fallback.scroll_bounce,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("keypress") {
                    parsed.settings.keypress = named_enum(
                        text,
                        item,
                        "motion.keypress",
                        Keypress::NAMES,
                        fallback.keypress,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("erase") {
                    parsed.settings.erase = named_enum(
                        text,
                        item,
                        "motion.erase",
                        Erase::NAMES,
                        fallback.erase,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = motion.get("dock_arrival") {
                    parsed.settings.dock_arrival = named_enum(
                        text,
                        item,
                        "motion.dock_arrival",
                        DockArrival::NAMES,
                        fallback.dock_arrival,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("motion") => {
                parsed.settings.cursor_motion = fallback.cursor_motion;
                parsed.settings.reduce_motion = fallback.reduce_motion;
                parsed.settings.smooth_scroll = fallback.smooth_scroll;
                parsed.settings.scroll_bounce = fallback.scroll_bounce;
                parsed.settings.keypress = fallback.keypress;
                parsed.settings.erase = fallback.erase;
                parsed.settings.dock_arrival = fallback.dock_arrival;
            }
            None => {}
        }
        match section(text, root, "shell", &mut parsed.diagnostics) {
            Some(shell) => {
                if let Some(item) = shell.get("integration") {
                    parsed.settings.shell_integration = named_enum(
                        text,
                        item,
                        "shell.integration",
                        ShellIntegration::NAMES,
                        fallback.shell_integration,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = shell.get("completion_list") {
                    parsed.settings.shell_completion_list = boolean(
                        text,
                        item,
                        "shell.completion_list",
                        fallback.shell_completion_list,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = shell.get("ports") {
                    parsed.settings.shell_ports = boolean(
                        text,
                        item,
                        "shell.ports",
                        fallback.shell_ports,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = shell.get("python_env") {
                    parsed.settings.shell_python_env = boolean(
                        text,
                        item,
                        "shell.python_env",
                        fallback.shell_python_env,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = shell.get("node_version") {
                    parsed.settings.shell_node_version = boolean(
                        text,
                        item,
                        "shell.node_version",
                        fallback.shell_node_version,
                        &mut parsed.diagnostics,
                    );
                }
                // Retired keys: the value isn't read, its presence is reported.
                for (key, message) in RETIRED {
                    if let Some(item) = shell.get(key) {
                        parsed.diagnostics.push(Diagnostic {
                            key: None,
                            line: item.span().and_then(|span| line_of(text, span.start)),
                            message: (*message).to_owned(),
                        });
                    }
                }
            }
            None if root.contains_key("shell") => {
                parsed.settings.shell_integration = fallback.shell_integration;
                parsed.settings.shell_completion_list = fallback.shell_completion_list;
                parsed.settings.shell_ports = fallback.shell_ports;
                parsed.settings.shell_python_env = fallback.shell_python_env;
                parsed.settings.shell_node_version = fallback.shell_node_version;
            }
            None => {}
        }
        // `fallback` is deliberately not read, as for `restore_windows`: a value that isn't
        // accepted is the default, `own`, and never a wider level a broken file left behind.
        match section(text, root, "commands", &mut parsed.diagnostics) {
            Some(commands) => {
                if let Some(item) = commands.get("level") {
                    parsed.settings.commands_level = named_enum(
                        text,
                        item,
                        "commands.level",
                        CommandLevel::NAMES,
                        CommandLevel::Own,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("commands") => {
                parsed.settings.commands_level = CommandLevel::Own;
            }
            None => {}
        }
        match section(text, root, "agents", &mut parsed.diagnostics) {
            Some(agents) => {
                if let Some(item) = agents.get("claude_integration") {
                    parsed.settings.agents_claude_integration = boolean(
                        text,
                        item,
                        "agents.claude_integration",
                        fallback.agents_claude_integration,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = agents.get("claude_skill") {
                    parsed.settings.agents_claude_skill = boolean(
                        text,
                        item,
                        "agents.claude_skill",
                        fallback.agents_claude_skill,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("agents") => {
                parsed.settings.agents_claude_integration = fallback.agents_claude_integration;
                parsed.settings.agents_claude_skill = fallback.agents_claude_skill;
            }
            None => {}
        }
        match section(text, root, "feedback", &mut parsed.diagnostics) {
            Some(feedback) => {
                for (key, path, value, kept) in [
                    (
                        "haptics",
                        "feedback.haptics",
                        &mut parsed.settings.feedback_haptics,
                        fallback.feedback_haptics,
                    ),
                    (
                        "sounds",
                        "feedback.sounds",
                        &mut parsed.settings.feedback_sounds,
                        fallback.feedback_sounds,
                    ),
                    (
                        "apps",
                        "feedback.apps",
                        &mut parsed.settings.feedback_apps,
                        fallback.feedback_apps,
                    ),
                ] {
                    if let Some(item) = feedback.get(key) {
                        *value = boolean(text, item, path, kept, &mut parsed.diagnostics);
                    }
                }
            }
            None if root.contains_key("feedback") => {
                parsed.settings.feedback_haptics = fallback.feedback_haptics;
                parsed.settings.feedback_sounds = fallback.feedback_sounds;
                parsed.settings.feedback_apps = fallback.feedback_apps;
            }
            None => {}
        }
        match section(text, root, "remote", &mut parsed.diagnostics) {
            Some(remote) => {
                let before = parsed.diagnostics.len();
                if let Some(item) = remote.get("hosts") {
                    parsed.settings.remote_hosts =
                        host_rules(text, item, &fallback.remote_hosts, &mut parsed.diagnostics);
                }
                // A rejected list keeps the previous one, and at launch that is
                // empty: the production marks and every `integration = false`
                // would be gone. The integration turns off instead.
                let hosts_rejected = parsed.diagnostics.len() > before;
                for rule in &parsed.settings.remote_hosts {
                    if rule.commands == Some(CommandLevel::Full) && is_pattern(&rule.pattern) {
                        parsed.diagnostics.push(Diagnostic {
                            key: Some("remote.hosts"),
                            line: None,
                            message: format!(
                                "`commands = \"full\"` on the pattern {:?} is read as \"own\": \
                                 \"full\" is given to a host by its exact name",
                                rule.pattern
                            ),
                        });
                    }
                }
                parsed.settings.remote_files = remote_files(
                    text,
                    remote,
                    &fallback.remote_files,
                    &mut parsed.diagnostics,
                );
                parsed.settings.remote_stats = remote_stats(
                    text,
                    remote,
                    &fallback.remote_stats,
                    &mut parsed.diagnostics,
                );
                // `fallback` is deliberately not read, as for `osc52`: a value
                // that isn't accepted turns the integration off.
                if let Some(item) = remote.get("integration") {
                    parsed.settings.remote_integration = match item.as_bool() {
                        // The earlier versions' spelling: what the file meant then is
                        // what it means now, with the question the new default adds.
                        Some(on) => {
                            parsed.legacy_remote_integration = true;
                            legacy_integration(on)
                        }
                        None => named_enum(
                            text,
                            item,
                            "remote.integration",
                            RemoteIntegration::NAMES,
                            RemoteIntegration::Off,
                            &mut parsed.diagnostics,
                        ),
                    };
                }
                if hosts_rejected {
                    parsed.settings.remote_integration = RemoteIntegration::Off;
                }
            }
            None if root.contains_key("remote") => {
                parsed
                    .settings
                    .remote_hosts
                    .clone_from(&fallback.remote_hosts);
                parsed
                    .settings
                    .remote_files
                    .clone_from(&fallback.remote_files);
                parsed.settings.remote_stats = fallback.remote_stats;
                parsed.settings.remote_integration = RemoteIntegration::Off;
            }
            None => {}
        }
        match section(text, root, "apps", &mut parsed.diagnostics) {
            Some(apps) => {
                if let Some(item) = apps.get("sources") {
                    let (list, whole) =
                        app_sources(text, item, &fallback.apps_sources, &mut parsed.diagnostics);
                    parsed.settings.apps_sources = list;
                    parsed.settings.apps_sources_whole = whole;
                }
                if let Some(item) = apps.get("open_with") {
                    parsed.settings.apps_open_with = app_open_with(
                        text,
                        item,
                        &fallback.apps_open_with,
                        &mut parsed.diagnostics,
                    );
                }
                if let Some(item) = apps.get("open_links_with") {
                    parsed.settings.apps_open_links_with = app_open_links_with(
                        text,
                        item,
                        &fallback.apps_open_links_with,
                        &mut parsed.diagnostics,
                    );
                }
            }
            None if root.contains_key("apps") => {
                parsed
                    .settings
                    .apps_sources
                    .clone_from(&fallback.apps_sources);
                parsed.settings.apps_sources_whole = false;
                parsed
                    .settings
                    .apps_open_with
                    .clone_from(&fallback.apps_open_with);
                parsed
                    .settings
                    .apps_open_links_with
                    .clone_from(&fallback.apps_open_links_with);
            }
            None => {}
        }
        // A key of `[hotkey_window]` that cannot be read keeps what `fallback` had for it, alone;
        // a section that is the wrong kind reads nothing and the whole of it stays.
        match section(text, root, "hotkey_window", &mut parsed.diagnostics) {
            Some(hotkey) => {
                parsed.settings.hotkey_window = hotkey::read(
                    text,
                    hotkey,
                    &fallback.hotkey_window,
                    &mut parsed.diagnostics,
                );
            }
            None if root.contains_key("hotkey_window") => {
                parsed.settings.hotkey_window = fallback.hotkey_window;
            }
            None => {}
        }
        // A line of `[keys]` that cannot be read is dropped alone and its command keeps what
        // `fallback` had for it — the shortcut it was running with, or its default if it had
        // none (the first read has no `fallback` entries); the other lines are read as usual.
        // A `keys` that is no section at all (`keys = 5`) reads nothing, and then all the
        // shortcuts in use stay, like the other sections that are written as the wrong kind.
        match section(text, root, "keys", &mut parsed.diagnostics) {
            Some(keys) => {
                parsed.settings.keys =
                    keys::read(text, keys, &fallback.keys, &mut parsed.diagnostics);
            }
            None if root.contains_key("keys") => {
                parsed.settings.keys.clone_from(&fallback.keys);
            }
            None => {}
        }
        Ok(parsed)
    }

    /// Whether a plain `ssh` to `host` (as typed, like [`host_mark`]'s input)
    /// sets up the remote shell integration: the first matching
    /// `[remote] hosts` entry that writes `integration` (`true` is a yes that
    /// asks nothing, `false` a no); otherwise the `[remote] integration` key.
    /// "The first match wins" as for the mark, per key. The host's mark does
    /// not take part: a production host is colored, not treated differently.
    pub fn integration_for(&self, host: &str) -> RemoteIntegration {
        match integration_rule(&self.remote_hosts, host, MarkSubject::Host) {
            Some((_, true)) => RemoteIntegration::Auto,
            Some((_, false)) => RemoteIntegration::Off,
            None => self.remote_integration,
        }
    }

    /// Whether the browser profiles of a program that runs on the server `host` (as typed) are
    /// kept at the server besides this Mac: the first `[remote] hosts` entry that matches and
    /// writes `profiles`, else `true`. A pattern may say `false` (a profile kept at a server is
    /// readable by the account bateri uses there, and a pattern that keeps fewer is safe).
    pub fn profiles_for(&self, host: &str) -> bool {
        matching(&self.remote_hosts, host, MarkSubject::Host)
            .find_map(|(_, rule)| rule.profiles)
            .unwrap_or(true)
    }

    /// What the `bateri` command may do on the server `host` (as typed): the first
    /// `[remote] hosts` entry that matches and writes `commands`, else `own`. A `full` written
    /// on a pattern (`prod-*`) is read as `own`: it would hand this Mac's reach to every host
    /// the pattern ever matches ([`CommandLevel`]); the file read says so
    /// ([`Settings::TEMPLATE`]'s comment, and a diagnostic at load).
    pub fn commands_for(&self, host: &str) -> CommandLevel {
        let found = matching(&self.remote_hosts, host, MarkSubject::Host)
            .find_map(|(_, rule)| rule.commands.map(|level| (level, rule)));
        match found {
            Some((CommandLevel::Full, rule)) if is_pattern(&rule.pattern) => CommandLevel::Own,
            Some((level, _)) => level,
            None => CommandLevel::Own,
        }
    }

    /// The **name** of the theme to use: `light_theme` or `dark_theme` by
    /// appearance if `theme = "system"`, otherwise `theme` itself — independent
    /// of the appearance.
    ///
    /// Pure: `bt-shell` reads the appearance, and name resolution is there too.
    pub fn theme_for(&self, dark: bool) -> &str {
        match (self.follows_system(), dark) {
            (false, _) => &self.theme,
            (true, true) => &self.dark_theme,
            (true, false) => &self.light_theme,
        }
    }

    /// Whether the theme is tied to the system's appearance. If not, an
    /// appearance change doesn't touch the theme and the caller needn't re-read
    /// the file.
    pub fn follows_system(&self) -> bool {
        self.theme == SYSTEM_THEME
    }

    /// The session's terminal options — **all of them** go to `Session` with this,
    /// both at startup and on a live change ([`TerminalOptions`]'s doc).
    pub fn terminal(&self) -> TerminalOptions {
        TerminalOptions {
            scrollback: self.scrollback,
            osc52: self.osc52,
            cursor: self.cursor,
            blink: self.cursor_blink,
        }
    }

    /// What changed from `self` (the previous) to `new` — the live reload's gate:
    /// a part that didn't change isn't applied.
    ///
    /// Pure; the caller (`bt-shell`) holds the previous value. There is no
    /// separate merging mechanism: if one save causes several events the second
    /// gives an empty difference.
    pub fn changes(&self, new: &Settings) -> Changes {
        Changes {
            terminal: self.terminal() != new.terminal(),
            font: self.font != new.font,
            motion: self.cursor_motion != new.cursor_motion
                || self.reduce_motion != new.reduce_motion
                || self.smooth_scroll != new.smooth_scroll
                || self.scroll_bounce != new.scroll_bounce
                || self.keypress != new.keypress
                || self.erase != new.erase
                || self.dock_arrival != new.dock_arrival,
            caret: self.caret != new.caret || self.blink_interval != new.blink_interval,
            remote: self.remote_hosts != new.remote_hosts || self.remote_files != new.remote_files,
            stats: self.remote_stats != new.remote_stats,
            hotkey: self.hotkey_window != new.hotkey_window,
            scrollbar: self.scrollbar != new.scrollbar,
            content_edge: self.content_edge != new.content_edge,
            contrast: self.minimum_contrast != new.minimum_contrast,
            dim_splits: self.dim_unfocused_splits != new.dim_unfocused_splits,
            focus_frame: self.focus_frame != new.focus_frame,
            split_style: self.split_style != new.split_style,
            tab_details: self.tab_details != new.tab_details
                || self.agents_claude_integration != new.agents_claude_integration,
            minimized_panes: self.minimized_panes != new.minimized_panes,
            resize_in_steps: self.resize_in_steps != new.resize_in_steps,
            tab_icons: self.tab_icons != new.tab_icons
                || self.tab_icon_colors != new.tab_icon_colors
                || self.tab_running != new.tab_running,
            tab_position: self.tab_position != new.tab_position,
            ports: self.shell_ports != new.shell_ports,
            completion_list: self.shell_completion_list != new.shell_completion_list,
            environment: self.shell_python_env != new.shell_python_env
                || self.shell_node_version != new.shell_node_version,
            keys: self.keys != new.keys,
            feedback: self.feedback_haptics != new.feedback_haptics
                || self.feedback_sounds != new.feedback_sounds
                || self.feedback_apps != new.feedback_apps,
        }
    }

    /// The menu's theme choice (View ▸ Theme ▸): makes `[appearance] theme`
    /// `name` — the theme form of [`Settings::with_edit`].
    ///
    /// It doesn't touch `light_theme` and `dark_theme`: a user who chose a fixed
    /// theme finds their pair again when they return to `"system"`. The name's
    /// format isn't checked: the menu gives only the names of the embedded
    /// themes and of the files in `themes/`; even if it didn't, the parser
    /// rejects the name when reading.
    pub fn with_theme(text: &str, name: &str) -> Result<String, Diagnostic> {
        Self::with_edit(text, &SettingsEdit::Theme(name.to_owned()))
    }

    /// Makes a single key in `settings.toml`'s text `edit`'s value and leaves
    /// **every other byte** in place — comments, blank lines, key order, keys we
    /// don't recognize, the comment next to the value. `bt-shell` reads and
    /// writes the file; the writers are the menu and the settings window.
    ///
    /// - If the section is missing it is appended at the end, if the key is
    ///   missing it is added inside the section; the section's spelling (header,
    ///   inline table, dotted key) is preserved.
    /// - **Text that can't be parsed is `Err`**, no new text is produced: the
    ///   file is the user's half-finished work and writing over it would erase
    ///   it. For the same reason a section that isn't a section (`appearance = 1`,
    ///   `[[appearance]]`) and a key that is a section (`[appearance.theme]`,
    ///   `theme = { … }`) are `Err` too: writing in their place would erase
    ///   their contents. A value of a type that isn't accepted (`theme = 3`)
    ///   does change — the user chose a value.
    ///
    /// [`SettingsEdit::RemoteHostMark`] and [`SettingsEdit::RemoteHostIntegration`]
    /// write the array's entries, not a single value; their rules are in
    /// [`with_host_mark`] and [`with_host_integration`], with the same contract (text
    /// that can't be parsed and a broken array are `Err`, every other byte stays
    /// in place). [`SettingsEdit::Shortcut`] and [`SettingsEdit::DefaultShortcuts`] are the
    /// two edits that **remove** a line: the `[keys]` line of the command (Reset) or of
    /// every command named (Restore Defaults…); a comment, a blank line and a line they do not
    /// name stay (`keys.rs`).
    pub fn with_edit(text: &str, edit: &SettingsEdit) -> Result<String, Diagnostic> {
        match edit {
            SettingsEdit::RemoteHostMark {
                host,
                mark,
                subject,
            } => {
                return with_host_mark(text, host, *mark, *subject);
            }
            SettingsEdit::RemoteHostIntegration { host, on } => {
                return with_host_integration(text, host, *on);
            }
            SettingsEdit::RemoteIntegrationUpdated => {
                return updated_remote_integration(text);
            }
            SettingsEdit::Shortcut { name, shortcuts } => {
                return keys::with_shortcut(text, name, shortcuts.as_deref());
            }
            SettingsEdit::DefaultShortcuts { names } => {
                return keys::without_shortcuts(text, names);
            }
            SettingsEdit::FontFeature { family, tag, on } => {
                return font_features::with_feature(text, family, tag, *on);
            }
            _ => {}
        }
        let (section_name, key, path) = edit.place();
        write_value(text, section_name, key, path, edit.value())
    }
}

/// [`Settings::with_edit`]'s writer of one value: `section_name`'s `key` (`path` in a refusal)
/// takes `value`, every other byte of `text` stays. `bateri config` writes through it too
/// ([`Settings::with_plain`]).
fn write_value(
    text: &str,
    section_name: &'static str,
    key: &str,
    path: &'static str,
    value: toml_edit::Value,
) -> Result<String, Diagnostic> {
    let parsed = document(text)?;
    // On the document with positions for the rejection: `into_mut` drops the
    // positions, the diagnostic's line comes from them.
    let mut refused = Vec::new();
    // An inline table (`theme = { … }`) is a section too: `is_value` would let
    // it through and writing in its place would in this spelling silently
    // delete the content that `[appearance.theme]` is rejected for
    // (a code-review finding).
    if let Some(table) = section(text, parsed.as_table(), section_name, &mut refused)
        && let Some(item) = table
            .get(key)
            .filter(|item| !item.is_value() || item.is_inline_table())
    {
        let expected = match value {
            toml_edit::Value::String(_) => "a string",
            toml_edit::Value::Integer(_) => "an integer",
            toml_edit::Value::Boolean(_) => "a boolean",
            toml_edit::Value::Array(_) => "a list",
            _ => "a number",
        };
        refused.push(Diagnostic {
            key: Some(path),
            line: item.span().and_then(|span| line_of(text, span.start)),
            message: format!("`{path}` must be {expected}, found {}", kind(item)),
        });
    }
    if let Some(diagnostic) = refused.pop() {
        return Err(diagnostic);
    }
    let mut doc = parsed.into_mut();
    ensure_section(&mut doc, section_name);
    // There is no `else` arm: a section that isn't a section was rejected
    // above, and a missing one was just added as a table.
    if let Some(table) = doc.get_mut(section_name).and_then(Item::as_table_like_mut) {
        match table.get_mut(key).and_then(Item::as_value_mut) {
            // The decor (the space after `=`, the comment at line end) sits on
            // the value; if the new value doesn't inherit it the comment would
            // be dropped.
            Some(old) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            None => {
                table.insert(key, Item::Value(value));
            }
        }
    }
    Ok(rendered(text, &doc))
}

/// Adds an empty `[name]` to the document if the section is missing; if present
/// leaves it alone.
///
/// A comment at the end of the document is the document's tail in `toml_edit`
/// and the new section would be written in front of it: the `# family = "Menlo"`
/// under the last section would pass to `[appearance]`, and the line of a user
/// who uncommented it would be silently ignored. The tail is taken in front of
/// the new header, i.e. it stays in the section it was written in.
fn ensure_section(doc: &mut toml_edit::DocumentMut, name: &str) {
    if doc.contains_key(name) {
        return;
    }
    let mut table = toml_edit::Table::new();
    let trailing = doc.trailing().as_str().unwrap_or_default().to_owned();
    if !trailing.trim().is_empty() {
        table.decor_mut().set_prefix(format!("{trailing}\n"));
        doc.set_trailing("");
    }
    doc.insert(name, Item::Table(table));
}

/// The edited document's text, with `text`'s line endings.
///
/// `toml_edit` writes line endings as LF. A file whose first line is CRLF stays
/// CRLF; otherwise a single selection would show the whole file as changed in a
/// dotfile repository. A file with mixed line endings takes the first line's.
///
/// It is first lowered to LF and then converted (a code-review finding):
/// `toml_edit` leaves a `\r\n` **inside** a multi-line string as it is and a
/// direct conversion would turn it into `\r\r\n` — invalid TOML, so the file
/// couldn't be written again and no save would be applied.
fn rendered(text: &str, doc: &toml_edit::DocumentMut) -> String {
    let crlf = text
        .find('\n')
        .is_some_and(|end| text.as_bytes()[..end].ends_with(b"\r"));
    let written = doc.to_string();
    if crlf {
        written.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        written
    }
}

/// What [`with_host_mark`] will do to the array ([`host_mark_plan`]).
#[derive(Debug, PartialEq, Eq)]
struct MarkPlan {
    /// The entry at this index has its `mark` changed in place.
    in_place: Option<usize>,
    /// The deleted entries, in ascending order.
    remove: Vec<usize>,
    /// `{ host = <the subject's name>, mark }` goes at the start of the array —
    /// the host without `user@`, a whole name all of it ([`MarkSubject::name`]).
    prepend: bool,
    /// The prepended entry also writes `mark` (an entry that only carries
    /// `integration` has none).
    prepend_mark: bool,
    /// The prepended entry carries this `integration`: the removed exact
    /// entry was the one deciding the host's integration, and the new first
    /// entry keeps that answer.
    integration: Option<bool>,
}

/// The menu's writing rule, pure: the edit that disturbs `rules`
/// the least so that `host`'s resolution becomes `mark`; `None` (a no-op) if the
/// resolution is already `mark`.
///
/// - The first entry that writes exactly this host (the pattern equals, case
///   insensitive, the host without `user@` or the full host) has its mark changed
///   **in place** — the order the user set isn't disturbed.
/// - If the in-place change doesn't give the result (there is no entry, or a
///   glob that gives another mark stands in front of it) the exact entries are
///   deleted and the new one is written **at the start**: the user said "this
///   machine is prod", that sentence mustn't stay behind a glob and look
///   ineffective. The decision says "at the start if there is none"; an exact
///   entry with a glob in front of it is moved to the start for the same reason.
/// - **None** deletes the exact entries; if a glob still gives a mark afterwards
///   `mark = "none"` is written at the start.
/// - **`integration` is not lost**: a deleted exact entry that decided
///   the host's integration hands its value to the entry written at the start
///   (an `integration`-only one when no mark is needed), so the host's answer
///   stays what it was. An exact entry is changed in place even if it carries
///   only `integration` — it gets a `mark`.
fn host_mark_plan(
    rules: &[HostRule],
    host: &str,
    mark: HostMark,
    subject: MarkSubject,
) -> Option<MarkPlan> {
    if subject_mark(rules, host, subject) == mark {
        return None;
    }
    let exact = exact_entries(rules, host, subject);
    if mark != HostMark::None
        && let Some(&first) = exact.first()
    {
        let mut edited = rules.to_vec();
        edited[first].mark = Some(mark);
        if subject_mark(&edited, host, subject) == mark {
            return Some(MarkPlan {
                in_place: Some(first),
                remove: Vec::new(),
                prepend: false,
                prepend_mark: false,
                integration: None,
            });
        }
    }
    let kept: Vec<HostRule> = rules
        .iter()
        .enumerate()
        .filter(|(index, _)| !exact.contains(index))
        .map(|(_, rule)| rule.clone())
        .collect();
    let integration = integration_rule(rules, host, subject)
        .filter(|(index, _)| exact.contains(index))
        .map(|(_, on)| on);
    let prepend_mark = subject_mark(&kept, host, subject) != mark;
    Some(MarkPlan {
        in_place: None,
        prepend: prepend_mark || integration.is_some(),
        prepend_mark,
        integration,
        remove: exact,
    })
}

/// The indices of the entries that write exactly `host`: the pattern equals,
/// case insensitive, the host without `user@` or the full host — the full
/// name alone for a [`MarkSubject::Whole`] one — the menu's "this host's own
/// entry" ([`host_mark_plan`], [`host_integration_plan`]).
fn exact_entries(rules: &[HostRule], host: &str, subject: MarkSubject) -> Vec<usize> {
    let bare = subject.name(host).to_lowercase();
    let full = host.to_lowercase();
    rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| {
            let pattern = rule.pattern.to_lowercase();
            pattern == bare || pattern == full
        })
        .map(|(index, _)| index)
        .collect()
}

/// What [`with_host_integration`] will do to the array
/// ([`host_integration_plan`]).
#[derive(Debug, PartialEq, Eq)]
struct IntegrationPlan {
    /// The entry at this index gets `integration = on` in place.
    in_place: Option<usize>,
    /// These exact entries lose their `integration` (they keep their `mark`).
    strip: Vec<usize>,
    /// These exact entries are deleted: they carried only `integration`, and
    /// an entry with neither key would reject the whole list.
    remove: Vec<usize>,
    /// `{ host = <host without user@>, integration = on }` goes at the start.
    prepend: bool,
}

/// The menu's integration rule, pure — [`host_mark_plan`]'s twin:
/// the least disturbing edit after which `host`'s first matching entry that
/// writes `integration` ([`integration_rule`]) writes `on`; `None` (a no-op)
/// if it already does.
///
/// - The first exact entry ([`exact_entries`]) gets `integration = on` **in
///   place**, a mark-only entry included — the order the user set isn't
///   disturbed and the mark stays where it is.
/// - If that doesn't give the result (no exact entry, or a glob that writes
///   `integration` stands in front of it) an `integration`-only entry is
///   written **at the start**, and the exact entries lose their now shadowed
///   `integration` — one that carried nothing else is deleted, because an
///   entry with neither `mark` nor `integration` rejects the whole list (and
///   with it every production mark). Marks are resolved separately, so no
///   host's mark changes.
fn host_integration_plan(rules: &[HostRule], host: &str, on: bool) -> Option<IntegrationPlan> {
    if integration_rule(rules, host, MarkSubject::Host).map(|(_, value)| value) == Some(on) {
        return None;
    }
    let exact = exact_entries(rules, host, MarkSubject::Host);
    if let Some(&first) = exact.first() {
        let mut edited = rules.to_vec();
        edited[first].integration = Some(on);
        if integration_rule(&edited, host, MarkSubject::Host).map(|(_, value)| value) == Some(on) {
            return Some(IntegrationPlan {
                in_place: Some(first),
                strip: Vec::new(),
                remove: Vec::new(),
                prepend: false,
            });
        }
    }
    let (strip, remove) = exact
        .into_iter()
        .filter(|&index| rules[index].integration.is_some())
        .partition(|&index| rules[index].mark.is_some());
    Some(IntegrationPlan {
        in_place: None,
        strip,
        remove,
        prepend: true,
    })
}

/// The host's part without `user@`: the match's input when the pattern has no
/// `@` ([`host_mark`]) and the name in the menu's title.
pub fn bare_host(host: &str) -> &str {
    host.rsplit('@').next().unwrap_or(host)
}

/// The writing of [`SettingsEdit::RemoteHostMark`]: applies [`host_mark_plan`]
/// to `[remote] hosts`. Both spellings (the inline array and `[[remote.hosts]]`)
/// stay in their own form; if the section or key is missing it is born as an
/// inline array. Text that can't be parsed and a broken array are `Err` —
/// leaving a broken entry in place and writing in front of it would be guessing
/// the list's meaning.
fn with_host_mark(
    text: &str,
    host: &str,
    mark: HostMark,
    subject: MarkSubject,
) -> Result<String, Diagnostic> {
    let (parsed, rules) = remote_rules(text)?;
    let Some(plan) = host_mark_plan(&rules, host, mark, subject) else {
        return Ok(text.to_owned());
    };
    let pattern = subject.name(host);
    let written = mark.written();
    let mut doc = parsed.into_mut();
    ensure_section(&mut doc, "remote");
    // There is no `else` arm: a section that isn't a section was rejected above,
    // and a missing one was just added.
    if let Some(remote) = doc.get_mut("remote").and_then(Item::as_table_like_mut) {
        match remote.get_mut("hosts") {
            Some(Item::ArrayOfTables(tables)) => {
                if let Some(index) = plan.in_place
                    && let Some(table) = tables.get_mut(index)
                {
                    // An entry that writes only `integration` has no
                    // `mark` line to change: it gets one.
                    if table.contains_key("mark") {
                        set_keeping_decor(table.get_mut("mark"), &written);
                    } else {
                        table.insert("mark", toml_edit::value(written.as_str()));
                    }
                }
                for &index in plan.remove.iter().rev() {
                    // An entry that says more than the mark and `integration` (its
                    // `commands`, a key we don't know) is not the menu's to delete:
                    // dropping it would drop that, and `off` would become `own`. It
                    // loses what the new entry shadows and stays.
                    let keeps = tables.get(index).is_some_and(|table| {
                        table
                            .iter()
                            .any(|(key, _)| !matches!(key, "host" | "mark" | "integration"))
                    });
                    if keeps {
                        if let Some(table) = tables.get_mut(index) {
                            table.remove("mark");
                            if plan.integration.is_some() {
                                table.remove("integration");
                            }
                        }
                    } else {
                        tables.remove(index);
                    }
                }
                if plan.prepend {
                    let mark = plan.prepend_mark.then_some(written.as_str());
                    prepend_table(tables, pattern, mark, plan.integration);
                }
            }
            Some(Item::Value(toml_edit::Value::Array(array))) => {
                if let Some(index) = plan.in_place
                    && let Some(entry) = array
                        .get_mut(index)
                        .and_then(toml_edit::Value::as_inline_table_mut)
                {
                    match entry.get_mut("mark") {
                        Some(old) => {
                            let decor = old.decor().clone();
                            *old = written.as_str().into();
                            *old.decor_mut() = decor;
                        }
                        // An `integration`-only entry gets a mark.
                        None => inline_insert(entry, "mark", written.as_str().into()),
                    }
                }
                for &index in plan.remove.iter().rev() {
                    // As above: an entry with a key besides the mark and `integration` stays.
                    let keeps = array
                        .get(index)
                        .and_then(toml_edit::Value::as_inline_table)
                        .is_some_and(|entry| {
                            entry
                                .iter()
                                .any(|(key, _)| !matches!(key, "host" | "mark" | "integration"))
                        });
                    if keeps {
                        if let Some(entry) = array
                            .get_mut(index)
                            .and_then(toml_edit::Value::as_inline_table_mut)
                        {
                            entry.remove("mark");
                            if plan.integration.is_some() {
                                entry.remove("integration");
                            }
                        }
                    } else {
                        array.remove(index);
                    }
                }
                if plan.prepend {
                    let mark = plan.prepend_mark.then_some(written.as_str());
                    prepend_entry(array, pattern, mark, plan.integration);
                }
            }
            // No key (as if the array were empty): only writing at the start is
            // possible.
            _ => {
                let mut array = toml_edit::Array::new();
                if plan.prepend {
                    let mark = plan.prepend_mark.then_some(written.as_str());
                    prepend_entry(&mut array, pattern, mark, plan.integration);
                }
                remote.insert("hosts", Item::Value(array.into()));
            }
        }
    }
    Ok(rendered(text, &doc))
}

/// The parsed text and its `[remote] hosts` list — the input of the two menu
/// edits. Text that can't be parsed and a broken list are `Err`.
fn remote_rules(text: &str) -> Result<(Document<&str>, Vec<HostRule>), Diagnostic> {
    let parsed = document(text)?;
    let mut refused = Vec::new();
    let rules = match section(text, parsed.as_table(), "remote", &mut refused)
        .and_then(|remote| remote.get("hosts"))
    {
        Some(item) => host_rules(text, item, &[], &mut refused),
        None => Vec::new(),
    };
    if let Some(diagnostic) = refused.pop() {
        return Err(diagnostic);
    }
    Ok((parsed, rules))
}

/// The writing of [`SettingsEdit::RemoteHostIntegration`]: applies
/// [`host_integration_plan`] to `[remote] hosts`, with [`with_host_mark`]'s
/// contract (both spellings stay in their form, a missing key is born as an
/// inline array, unparseable text and a broken array are `Err`).
fn with_host_integration(text: &str, host: &str, on: bool) -> Result<String, Diagnostic> {
    let (parsed, rules) = remote_rules(text)?;
    let Some(plan) = host_integration_plan(&rules, host, on) else {
        return Ok(text.to_owned());
    };
    let pattern = bare_host(host);
    let mut doc = parsed.into_mut();
    ensure_section(&mut doc, "remote");
    // No `else` arm: as in `with_host_mark`.
    if let Some(remote) = doc.get_mut("remote").and_then(Item::as_table_like_mut) {
        match remote.get_mut("hosts") {
            Some(Item::ArrayOfTables(tables)) => {
                if let Some(table) = plan.in_place.and_then(|index| tables.get_mut(index)) {
                    match table.get_mut("integration").and_then(Item::as_value_mut) {
                        Some(old) => {
                            let decor = old.decor().clone();
                            *old = on.into();
                            *old.decor_mut() = decor;
                        }
                        None => {
                            table.insert("integration", toml_edit::value(on));
                        }
                    }
                }
                // An entry planned for deletion that carries a key we don't
                // know stays as it is: deleting it would drop the user's key
                // (a code-review finding), stripping it would leave an entry
                // with neither `mark` nor `integration` and reject the list.
                // Its `integration` is shadowed by the prepended entry.
                let remove: Vec<usize> = plan
                    .remove
                    .iter()
                    .copied()
                    .filter(|&index| {
                        tables.get(index).is_some_and(|table| {
                            table
                                .iter()
                                .all(|(key, _)| key == "host" || key == "integration")
                        })
                    })
                    .collect();
                for &index in &plan.strip {
                    if let Some(table) = tables.get_mut(index) {
                        table.remove("integration");
                    }
                }
                for &index in remove.iter().rev() {
                    tables.remove(index);
                }
                if plan.prepend {
                    prepend_table(tables, pattern, None, Some(on));
                }
            }
            Some(Item::Value(toml_edit::Value::Array(array))) => {
                if let Some(entry) = plan.in_place.and_then(|index| {
                    array
                        .get_mut(index)
                        .and_then(toml_edit::Value::as_inline_table_mut)
                }) {
                    match entry.get_mut("integration") {
                        Some(old) => {
                            let decor = old.decor().clone();
                            *old = on.into();
                            *old.decor_mut() = decor;
                        }
                        None => inline_insert(entry, "integration", on.into()),
                    }
                }
                // As above: an unknown key keeps its entry untouched.
                let remove: Vec<usize> = plan
                    .remove
                    .iter()
                    .copied()
                    .filter(|&index| {
                        array
                            .get(index)
                            .and_then(toml_edit::Value::as_inline_table)
                            .is_some_and(|entry| {
                                entry
                                    .iter()
                                    .all(|(key, _)| key == "host" || key == "integration")
                            })
                    })
                    .collect();
                for &index in &plan.strip {
                    if let Some(entry) = array
                        .get_mut(index)
                        .and_then(toml_edit::Value::as_inline_table_mut)
                    {
                        inline_remove(entry, "integration");
                    }
                }
                for &index in remove.iter().rev() {
                    array.remove(index);
                }
                if plan.prepend {
                    prepend_entry(array, pattern, None, Some(on));
                }
            }
            _ => {
                let mut array = toml_edit::Array::new();
                if plan.prepend {
                    prepend_entry(&mut array, pattern, None, Some(on));
                }
                remote.insert("hosts", Item::Value(array.into()));
            }
        }
    }
    Ok(rendered(text, &doc))
}

/// Adds `key = value` at the end of an inline table keeping its spacing: the
/// space before `}` sits on the last value's decor and `toml_edit` would leave
/// it there (`mark = "production" , integration = true }`); it passes to the
/// new last value.
fn inline_insert(entry: &mut toml_edit::InlineTable, key: &str, mut value: toml_edit::Value) {
    let last = entry.iter().last().map(|(last, _)| last.to_owned());
    if let Some(old) = last.as_deref().and_then(|last| entry.get_mut(last)) {
        let suffix = old.decor().suffix().cloned();
        old.decor_mut().set_suffix("");
        value.decor_mut().set_prefix(" ");
        if let Some(suffix) = suffix {
            value.decor_mut().set_suffix(suffix);
        }
    }
    entry.insert(key, value);
}

/// Removes `key` from an inline table keeping its spacing: if it was the last
/// value, the space before `}` it carried passes to the new last one.
fn inline_remove(entry: &mut toml_edit::InlineTable, key: &str) {
    let was_last = entry.iter().last().is_some_and(|(last, _)| last == key);
    let Some(removed) = entry.remove(key) else {
        return;
    };
    if was_last {
        let last = entry.iter().last().map(|(last, _)| last.to_owned());
        if let (Some(old), Some(suffix)) = (
            last.as_deref().and_then(|last| entry.get_mut(last)),
            removed.decor().suffix(),
        ) {
            old.decor_mut().set_suffix(suffix.clone());
        }
    }
}

/// Writes `[[remote.hosts]] host, mark, integration` at the start of an array
/// of tables. The old first section's place and the comment above it pass to
/// the new one (writing order is by position; at equal position the array's
/// order), the old one is separated by a blank line.
fn prepend_table(
    tables: &mut toml_edit::ArrayOfTables,
    pattern: &str,
    mark: Option<&str>,
    integration: Option<bool>,
) {
    let mut table = toml_edit::Table::new();
    table.insert("host", toml_edit::value(pattern));
    if let Some(mark) = mark {
        table.insert("mark", toml_edit::value(mark));
    }
    if let Some(on) = integration {
        table.insert("integration", toml_edit::value(on));
    }
    if let Some(first) = tables.get_mut(0) {
        table.set_position(first.position());
        *table.decor_mut() = first.decor().clone();
        first.decor_mut().set_prefix("\n");
    }
    tables.insert(0, table);
}

/// If `item` is a value, makes it `written`, preserving its decor (the comment
/// next to it) — the `mark = "…"` line of a `[[remote.hosts]]` entry.
fn set_keeping_decor(item: Option<&mut Item>, written: &str) {
    if let Some(old) = item.and_then(Item::as_value_mut) {
        let decor = old.decor().clone();
        *old = written.into();
        *old.decor_mut() = decor;
    }
}

/// Writes `{ host, mark, integration }` (the last two when given) at the start
/// of an inline array and keeps the array's spelling: the new entry takes the
/// old first entry's decor (the `\n  ` indentation in a multi-line array); the
/// old first entry gains a space after the comma in a single-line array,
/// otherwise `{…},{…}` would stick together.
fn prepend_entry(
    array: &mut toml_edit::Array,
    pattern: &str,
    mark: Option<&str>,
    integration: Option<bool>,
) {
    let mut entry = toml_edit::InlineTable::new();
    entry.insert("host", pattern.into());
    if let Some(mark) = mark {
        entry.insert("mark", mark.into());
    }
    if let Some(on) = integration {
        entry.insert("integration", on.into());
    }
    entry.fmt();
    let mut value = toml_edit::Value::InlineTable(entry);
    if let Some(first) = array.get_mut(0) {
        *value.decor_mut() = first.decor().clone();
        let multiline = first
            .decor()
            .prefix()
            .and_then(|prefix| prefix.as_str())
            .is_some_and(|prefix| prefix.contains('\n'));
        if !multiline {
            first.decor_mut().set_prefix(" ");
        }
    }
    array.insert_formatted(0, value);
}

/// The difference between two [`Settings`] ([`Settings::changes`]).
///
/// **The theme isn't here**, deliberately: on a live reload the theme is
/// re-resolved on every event, because the active theme file is itself a source
/// and its change isn't visible in the settings text's difference. A field for
/// the theme name would be a second, half gate; swapping the same theme is a
/// no-op anyway (`Session::set_theme`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// [`Settings::terminal`] changed: the options go to `Session` **in full**.
    pub terminal: bool,
    /// [`Settings::font`] changed: goes to the renderer, the cell size and grid
    /// are recomputed.
    pub font: bool,
    /// The `[motion]` section changed: goes to the rhythm that drives the frame
    /// (`bt_gpu::DisplayLink::set_cursor_motion`,
    /// `bt_gpu::DisplayLink::set_reduce_motion`). A field separate from terminal
    /// and font, because motion concerns neither the session nor the cell size —
    /// had it been tied to either, a style change would have caused the grid to
    /// be rebuilt.
    ///
    /// Three keys in **one** field: all three are resolved at the same call site
    /// and separate fields would make the caller write three `if`s instead of
    /// one. Since [`Settings::reduce_motion`] is three-valued `bt-shell` has to
    /// resolve it anyway, and [`Settings::smooth_scroll`] collapses with the
    /// other two to a single `bool` (for the view's wheel); the difference only
    /// says "something changed". [`Settings::scroll_bounce`] rides along: the
    /// same loop over the panes hands it to their pages.
    pub motion: bool,
    /// [`Settings::caret`] changed: the cursor's drawing numbers go to `bt-gpu`
    /// (`bt_gpu::DisplayLink::set_caret_style`).
    ///
    /// **A field separate from `terminal`** and this is a must: `changes.terminal`
    /// today is exactly `self.terminal() != new.terminal()`, i.e. the difference
    /// of `TerminalOptions`. These two keys **don't enter** there; had they
    /// shared the field, a radius change would send `TerminalOptions` to
    /// `Session` anew.
    pub caret: bool,
    /// [`Settings::remote_hosts`] or [`Settings::remote_files`] changed: the
    /// pattern list goes to every session (`Session::set_host_marks`) and the
    /// active remote host's mark is resolved again; the remote file
    /// keys are read where they are used. One field for the section: a
    /// remote file key's change re-sends the same marks, which is a no-op.
    pub remote: bool,
    /// [`Settings::remote_stats`] changed: the load indicator's form and the
    /// sampling interval go to every pane. **Not** folded into
    /// [`Self::remote`]: that field re-sends the pattern list to every session.
    pub stats: bool,
    /// [`Settings::hotkey_window`] changed: the platform shell registers the shortcut again and
    /// the window takes its place and size (an open one at once). A field of its own, for
    /// [`Self::caret`]'s reason.
    pub hotkey: bool,
    /// [`Settings::scrollbar`] changed: the platform shell resolves it again
    /// (with the system's preference) and gives the panes the resolved form.
    /// A field of its own, for [`Self::caret`]'s reason: the key doesn't
    /// enter `TerminalOptions`, and its applier — the resolution the system's
    /// preference notification shares — is no other section's.
    pub scrollbar: bool,
    /// [`Settings::content_edge`] changed: the platform shell gives the mode
    /// to every window — the panes' rows and drawing, the container's line.
    /// A field of its own, for [`Self::caret`]'s reason: the key doesn't
    /// enter `TerminalOptions`, so a change must not resend them.
    pub content_edge: bool,
    /// [`Settings::minimum_contrast`] changed: the platform shell gives the
    /// ratio to every pane's session, which draws its next frame with it. A
    /// field of its own, for [`Self::caret`]'s reason.
    pub contrast: bool,
    /// [`Settings::dim_unfocused_splits`] changed: the platform shell gives
    /// the choice to every tab, which veils or unveils its unfocused panes.
    /// A field of its own, for [`Self::caret`]'s reason.
    pub dim_splits: bool,
    /// [`Settings::focus_frame`] changed: the platform shell gives the choice
    /// to every split tab, which draws or drops the line round its focused
    /// pane. A field of its own, for [`Self::caret`]'s reason.
    pub focus_frame: bool,
    /// [`Settings::split_style`] changed: the platform shell lays every
    /// split tab out again, as cards or divided by a line. A field of its
    /// own, for [`Self::caret`]'s reason.
    pub split_style: bool,
    /// [`Settings::tab_details`] or [`Settings::agents_claude_integration`] changed (an agent's
    /// last reply is one more detail of a row): the platform shell lays every side column out
    /// again. A field of its own, for [`Self::caret`]'s reason.
    pub tab_details: bool,
    /// [`Settings::minimized_panes`] changed: the platform shell lays every tab's container
    /// out again, with the capsules in their new place. A field of its own, for
    /// [`Self::caret`]'s reason.
    pub minimized_panes: bool,
    /// [`Settings::tab_position`] changed: the platform shell moves every
    /// window's tabs between the bar and the column in place. A field of its
    /// own, for [`Self::caret`]'s reason.
    pub tab_position: bool,
    /// [`Settings::resize_in_steps`] changed: turned on, the platform shell
    /// fits every window to its lone pane's cells at once instead of at the
    /// next drag. A field of its own, for [`Self::caret`]'s reason.
    pub resize_in_steps: bool,
    /// [`Settings::tab_icons`], [`Settings::tab_icon_colors`] or [`Settings::tab_running`]
    /// changed: the platform shell draws every tab bar again. One field for them, because the
    /// shell does the same for each; a field of its own, for [`Self::caret`]'s reason.
    pub tab_icons: bool,
    /// [`Settings::shell_ports`] changed: the platform shell starts or stops
    /// every pane's port probe. A field of its own, for [`Self::caret`]'s
    /// reason.
    pub ports: bool,
    /// [`Settings::shell_completion_list`] changed: a list that is open goes,
    /// and the panes answer the shells that still ask. A field of its own, for
    /// [`Self::caret`]'s reason.
    pub completion_list: bool,
    /// [`Settings::shell_python_env`] or [`Settings::shell_node_version`]
    /// changed: every pane shows or hides that part of its context row. One
    /// field for both, because the pane does the same for either.
    pub environment: bool,
    /// [`Settings::keys`] changed: the platform shell writes the shortcuts again — the menu's,
    /// the tab strip's hints. A position in the file is no change ([`KeyEntry`]'s equality).
    pub keys: bool,
    /// [`Settings::feedback_haptics`], [`Settings::feedback_sounds`] or
    /// [`Settings::feedback_apps`] changed: the platform shell gives the three to what plays the
    /// vibration and the sounds, which ends what a switch that closed no longer lets play. One
    /// field for the three, because they go together; a field of its own, for [`Self::caret`]'s
    /// reason.
    pub feedback: bool,
}

/// Parses the text into a TOML document; a one-line diagnostic if it can't be
/// parsed.
///
/// `Document` (the immutable document), not `DocumentMut`: positions live only
/// in the parsed document and the diagnostic's line comes from them.
pub(crate) fn document(text: &str) -> Result<Document<&str>, Diagnostic> {
    Document::parse(text).map_err(|err| Diagnostic {
        key: None,
        line: err.span().and_then(|span| line_of(text, span.start)),
        message: format!("invalid TOML: {}", parser_reason(err.message())),
    })
}

/// Reads a section; if it isn't a section (`terminal = 5`) leaves a diagnostic
/// and `None`.
///
/// `TableLike`: the `[terminal]` header and the `terminal = { scrollback = 1 }`
/// inline table are the same section.
pub(crate) fn section<'a>(
    text: &str,
    root: &'a toml_edit::Table,
    name: &'static str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<&'a dyn TableLike> {
    let item = root.get(name)?;
    let table = item.as_table_like();
    if table.is_none() {
        diagnostics.push(Diagnostic {
            key: Some(name),
            line: item.span().and_then(|span| line_of(text, span.start)),
            message: format!("`{name}` must be a section, found {}", kind(item)),
        });
    }
    table
}

/// `terminal.scrollback`: an integer, non-negative, the ceiling if it exceeds it.
///
/// The two not-accepted states give two separate results and both leave a
/// diagnostic:
///
/// - **Above the ceiling → the ceiling.** The intent of a user who asks for
///   "lots of history" is clear; dropping to `fallback` (ten thousand at
///   startup) would give the opposite of what they want. The diagnostic isn't
///   silent: the number they asked for wasn't applied and they should know.
///   (Point-size clamping is silent — there the limit is the usual end of
///   Cmd +/−, not an error.)
/// - **Negative or not an integer → `fallback`.** The intent can't be read.
fn scrollback(
    text: &str,
    item: &Item,
    fallback: usize,
    diagnostics: &mut Vec<Diagnostic>,
) -> usize {
    const KEY: &str = "terminal.scrollback";
    let line = item.span().and_then(|span| line_of(text, span.start));
    let reject = |message: String| Diagnostic {
        key: Some(KEY),
        line,
        message,
    };
    let Some(value) = item.as_integer() else {
        diagnostics.push(reject(format!(
            "`{KEY}` must be an integer, found {}; using {fallback}",
            kind(item)
        )));
        return fallback;
    };
    let Ok(value) = usize::try_from(value) else {
        diagnostics.push(reject(format!(
            "`{KEY}` cannot be negative; using {fallback}"
        )));
        return fallback;
    };
    if value > SCROLLBACK_MAX {
        diagnostics.push(reject(format!(
            "`{KEY}` is at most {SCROLLBACK_MAX}; using {SCROLLBACK_MAX}"
        )));
        return SCROLLBACK_MAX;
    }
    value
}

/// `appearance.theme`, `.light_theme`, `.dark_theme`: a theme name (for `theme`
/// [`SYSTEM_THEME`] too).
///
/// Only the name's **format** is checked: an empty name and a name containing
/// `/` return to the default. `/` would carry the name outside the `themes/`
/// directory — `"../settings"` would make the settings file itself be read as a
/// theme. NUL can't be a file path either. Whether the name resolves to a theme
/// is `bt-shell`'s job.
fn theme_name(
    text: &str,
    item: &Item,
    path: &'static str,
    default: &str,
    accepts_system: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    let line = item.span().and_then(|span| line_of(text, span.start));
    let reject = |message: String| Diagnostic {
        key: Some(path),
        line,
        message,
    };
    let Some(name) = item.as_str() else {
        diagnostics.push(reject(format!(
            "`{path}` must be a string, found {}; using \"{default}\"",
            kind(item)
        )));
        return None;
    };
    if name.is_empty() || name.contains(['/', '\0']) {
        diagnostics.push(reject(format!(
            "`{path}` must be a theme name without `/`, found {name:?}; using \"{default}\""
        )));
        return None;
    }
    if name == SYSTEM_THEME && !accepts_system {
        diagnostics.push(reject(format!(
            "`{path}` must name a theme, not \"{SYSTEM_THEME}\"; using \"{default}\""
        )));
        return None;
    }
    Some(name.to_owned())
}

/// `font.family`: text; `None` (the chain) if its trimmed form is empty.
///
/// An empty name isn't an error: it is the writable way of saying "you pick the
/// family", without deleting the key. Whether the name exists on the machine
/// isn't asked here — it needs CoreText, not the file system, and `bt-atlas`
/// says it.
fn font_family(
    text: &str,
    item: &Item,
    fallback: &Option<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    const KEY: &str = "font.family";
    let Some(name) = item.as_str() else {
        let using = match fallback {
            Some(name) => format!("\"{name}\""),
            None => "the default font".to_owned(),
        };
        diagnostics.push(Diagnostic {
            key: Some(KEY),
            line: item.span().and_then(|span| line_of(text, span.start)),
            message: format!(
                "`{KEY}` must be a string, found {}; using {using}",
                kind(item)
            ),
        });
        return fallback.clone();
    };
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// `font.size`: an integer or a decimal, finite and greater than zero.
///
/// There is **no** upper bound: clamping depends on `point size × scale` and is
/// silent in `bt-atlas`. Had there been a ceiling
/// here it would have had two owners and the diagnostic would come and go as the
/// window changes screens.
/// `font.line_height`: a multiplier between [`MIN_SPACING`] and
/// [`MAX_LINE_HEIGHT`].
///
/// **Two-ended**, unlike [`font_size`]. The lower end bounds the overlap: below
/// `1.0` glyphs overflow onto the neighbouring row (see
/// [`FontOptions::line_height`]) and under [`MIN_SPACING`] the text stops being
/// readable; the upper end isn't
/// arbitrary but a budget: every slot is `cell_w × cell_h` bytes and the atlas is
/// fixed-size, so as the multiplier grows the number of glyphs fitting the atlas
/// falls. Leaving it unbounded would have meant a terminal that falls to tofu
/// and the symptom would show only after a long session.
fn line_height(text: &str, item: &Item, fallback: f64, diagnostics: &mut Vec<Diagnostic>) -> f64 {
    ranged_float(
        text,
        item,
        "font.line_height",
        LINE_HEIGHT_RANGE,
        fallback,
        diagnostics,
    )
}

/// `font.letter_spacing`: a multiplier between [`MIN_SPACING`] and
/// [`MAX_LETTER_SPACING`] — [`line_height`]'s horizontal twin, with the same
/// two ends for the same kind of reasons: the lower end bounds how far letters
/// overflow onto the neighbouring column ([`FontOptions::letter_spacing`]), the
/// upper end is the atlas budget (a wider slot fits fewer glyphs).
fn letter_spacing(
    text: &str,
    item: &Item,
    fallback: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> f64 {
    ranged_float(
        text,
        item,
        "font.letter_spacing",
        LETTER_SPACING_RANGE,
        fallback,
        diagnostics,
    )
}

/// The **shared body** of a ranged decimal key: if it isn't a number or is out
/// of range the key stays at its own value and a diagnostic is left.
///
/// A separate function, because the same ~35 lines had been written **twice by
/// hand** in the repo (`line_height`, `font_size`) and the cursor settings were
/// bringing three more keys — had the helper not been named, three more copies
/// would have been born.
///
/// **No clamping, rejection:** had an out-of-range value been silently pulled
/// to the end, the user would never see they wrote it wrong. That is the repo's
/// rule ([`Settings::parse_keeping`]).
///
/// `font_size` was **not moved**: it is one-ended (`> 0`) and its diagnostic text
/// doesn't fit this mold; forcing it would have spoiled the message.
fn ranged_float(
    text: &str,
    item: &Item,
    key: &'static str,
    range: std::ops::RangeInclusive<f64>,
    fallback: f64,
    diagnostics: &mut Vec<Diagnostic>,
) -> f64 {
    let line = item.span().and_then(|span| line_of(text, span.start));
    let reject = |message: String| Diagnostic {
        key: Some(key),
        line,
        message,
    };
    let value = match (item.as_float(), item.as_integer()) {
        (Some(value), _) => value,
        (None, Some(value)) => value as f64,
        (None, None) => {
            diagnostics.push(reject(format!(
                "`{key}` must be a number, found {}; using {fallback}",
                kind(item)
            )));
            return fallback;
        }
    };
    if !(value.is_finite() && range.contains(&value)) {
        diagnostics.push(reject(format!(
            "`{key}` must be a number between {} and {}, found {value}; using {fallback}",
            range.start(),
            range.end()
        )));
        return fallback;
    }
    value
}

/// The floor of both spacing multipliers: below `1.0` glyphs overflow
/// onto the neighbouring cell instead of being clipped, and the floor bounds
/// that overlap. A product choice, not a measured number: `0.5` is no longer
/// comfortable to read, but the user picks it knowingly.
pub const MIN_SPACING: f64 = 0.5;

/// The line-height multiplier's ceiling — the atlas budget (see [`line_height`]).
pub const MAX_LINE_HEIGHT: f64 = 2.0;

/// The line-height multiplier's accepted range: [`MIN_SPACING`] to
/// [`MAX_LINE_HEIGHT`] ([`FontOptions::line_height`]).
pub const LINE_HEIGHT_RANGE: std::ops::RangeInclusive<f64> = MIN_SPACING..=MAX_LINE_HEIGHT;

/// The letter-spacing multiplier's ceiling — the atlas budget (see
/// [`letter_spacing`]); the capacity guard in `bt-atlas` covers this corner
/// together with [`MAX_LINE_HEIGHT`].
pub const MAX_LETTER_SPACING: f64 = 2.0;

/// The letter-spacing multiplier's accepted range: [`MIN_SPACING`] to
/// [`MAX_LETTER_SPACING`] ([`FontOptions::letter_spacing`]).
pub const LETTER_SPACING_RANGE: std::ops::RangeInclusive<f64> = MIN_SPACING..=MAX_LETTER_SPACING;

fn font_size(text: &str, item: &Item, fallback: f64, diagnostics: &mut Vec<Diagnostic>) -> f64 {
    const KEY: &str = "font.size";
    let line = item.span().and_then(|span| line_of(text, span.start));
    let reject = |message: String| Diagnostic {
        key: Some(KEY),
        line,
        message,
    };
    // `as f64` isn't lossless for every integer but is lossless at every
    // meaningful point size; the magnitude where loss begins is far beyond
    // clamping anyway.
    let value = match (item.as_float(), item.as_integer()) {
        (Some(value), _) => value,
        (None, Some(value)) => value as f64,
        (None, None) => {
            diagnostics.push(reject(format!(
                "`{KEY}` must be a number, found {}; using {fallback}",
                kind(item)
            )));
            return fallback;
        }
    };
    if !(value.is_finite() && value > 0.0) {
        diagnostics.push(reject(format!(
            "`{KEY}` must be a number greater than 0, found {value}; using {fallback}"
        )));
        return fallback;
    }
    value
}

/// The **single body** of a named-option key: if it isn't one of the names in the
/// list the key stays at `fallback` and a diagnostic is left. Every string enum
/// (`clipboard.osc52` included) is read from here, and the diagnostic's "must be
/// …" list and "using …" value also come from the type's `NAMES` table — the
/// spelling is in one place, so the diagnostic can't suggest a value the parser
/// rejects.
///
/// A value that isn't accepted falling to `fallback`
/// ([`Settings::parse_keeping`]) is right for all of these keys, because the
/// symptom of a wrong guess is visible: the cursor's shape, its glide, the
/// scroll step. The exceptions are `osc52` and `restore_windows` and the caller
/// sets them up by passing `Osc52::Off` / `RestoreWindows::Layout` — there a
/// wrong guess is silent.
///
/// **Case-sensitive**: `"Hollow"` is a typo and silently accepting it would
/// mislead the user.
fn named_enum<T: Copy + PartialEq>(
    text: &str,
    item: &Item,
    key: &'static str,
    names: &'static [(&'static str, T)],
    fallback: T,
    diagnostics: &mut Vec<Diagnostic>,
) -> T {
    let found = match item.as_str() {
        Some(value) => {
            if let Some((_, picked)) = names.iter().find(|(name, _)| *name == value) {
                return *picked;
            }
            format!("{value:?}")
        }
        None => kind(item).to_owned(),
    };
    let expected = match names {
        [] => String::new(),
        [(one, _)] => format!("{one:?}"),
        [rest @ .., (last, _)] => format!(
            "{} or {last:?}",
            rest.iter()
                .map(|(name, _)| format!("{name:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    diagnostics.push(Diagnostic {
        key: Some(key),
        line: item.span().and_then(|span| line_of(text, span.start)),
        message: format!(
            "`{key}` must be {expected}, found {found}; using \"{}\"",
            name_in(names, fallback)
        ),
    });
    fallback
}

/// What the earlier versions' `integration = true | false` reads as now.
///
/// `true` did not mean "never ask" then because nothing asked, so it reads as
/// the question's default and not as `"auto"`: someone who wrote it would
/// otherwise be set up on every server, a production one too, without a word.
fn legacy_integration(on: bool) -> RemoteIntegration {
    if on {
        RemoteIntegration::Ask
    } else {
        RemoteIntegration::Off
    }
}

/// The comment the template had above `integration` before it took three
/// values. A file that still has it, byte for byte, gets the new one with the
/// new value; a comment the user changed stays.
const REMOTE_INTEGRATION_COMMENT_V1: &str = "\
# true | false. Lets a plain ssh set up shell integration on the server, so
# the folder (and later command blocks) follow you there too. bateri writes a
# few small files to ~/.local/share/bateri/shell on the server and never
# touches its rc files. A host is set up only after bateri has seen a shell
# there once. A host marked \"production\" stays plain unless its entry says
# integration = true; integration = false in an entry turns one host off.
";

/// The comment above `integration` in the template; the template holds the same
/// text (a test keeps the two together).
const REMOTE_INTEGRATION_COMMENT: &str = "\
# \"auto\" | \"ask\" | \"off\". Whether a plain ssh sets up shell integration on
# the server, so the folder (and later command blocks) follow you there too, and
# a terminal there keeps running when the connection drops. bateri writes a few
# small files under ~/.local/share/bateri on the server and never touches its
# rc files. \"ask\" asks the first time you reach a server from this Mac, once you
# have signed in: the row under the terminal offers Set Up (Enter) or Plain ssh
# (Esc), and Plain ssh keeps that server off for good; \"auto\" never asks; \"off\"
# never sets anything up. An entry of hosts decides for its own host:
# integration = true or false.
";

/// [`SettingsEdit::RemoteIntegrationUpdated`]'s text: the earlier versions'
/// `true` or `false` becomes `"ask"` or `"off"` and the template's old comment
/// above it the new one; a file with anything else there comes back as it is.
/// Text that can't be parsed is `Err` as for every edit.
fn updated_remote_integration(text: &str) -> Result<String, Diagnostic> {
    let parsed = document(text)?;
    let Some(on) = parsed
        .get("remote")
        .and_then(|remote| remote.get("integration"))
        .and_then(Item::as_bool)
    else {
        return Ok(text.to_owned());
    };
    let written = SettingsEdit::RemoteIntegration(legacy_integration(on));
    let rewritten = Settings::with_edit(text, &written)?;
    // The comment sits directly above the key's own line, in the template's
    // spelling, and nowhere else.
    let key_line = |at: usize| rewritten[at..].starts_with("integration = ");
    let found = rewritten
        .match_indices(REMOTE_INTEGRATION_COMMENT_V1)
        .map(|(at, comment)| at + comment.len())
        .find(|after| key_line(*after));
    Ok(match found {
        Some(after) => {
            let before = after - REMOTE_INTEGRATION_COMMENT_V1.len();
            format!(
                "{}{REMOTE_INTEGRATION_COMMENT}{}",
                &rewritten[..before],
                &rewritten[after..]
            )
        }
        None => rewritten,
    })
}

/// `[remote]`'s remote file keys: every key present is read, a value
/// that isn't accepted takes `fallback`'s and leaves a diagnostic.
fn remote_files(
    text: &str,
    remote: &dyn TableLike,
    fallback: &RemoteFiles,
    diagnostics: &mut Vec<Diagnostic>,
) -> RemoteFiles {
    let mut files = RemoteFiles::default();
    if let Some(item) = remote.get("download_dir") {
        files.download_dir = folder(
            text,
            item,
            "remote.download_dir",
            &fallback.download_dir,
            diagnostics,
        );
    }
    if let Some(item) = remote.get("download_conflict") {
        files.download_conflict = named_enum(
            text,
            item,
            "remote.download_conflict",
            DownloadConflict::NAMES,
            fallback.download_conflict,
            diagnostics,
        );
    }
    if let Some(item) = remote.get("download_notify") {
        files.download_notify = boolean(
            text,
            item,
            "remote.download_notify",
            fallback.download_notify,
            diagnostics,
        );
    }
    files
}

/// `[remote]`'s load indicator keys: every key present is read,
/// a value that isn't accepted takes `fallback`'s and leaves a diagnostic.
fn remote_stats(
    text: &str,
    remote: &dyn TableLike,
    fallback: &RemoteStatsSettings,
    diagnostics: &mut Vec<Diagnostic>,
) -> RemoteStatsSettings {
    let mut stats = RemoteStatsSettings::default();
    if let Some(item) = remote.get("stats") {
        stats.mode = named_enum(
            text,
            item,
            "remote.stats",
            RemoteStatsMode::NAMES,
            fallback.mode,
            diagnostics,
        );
    }
    if let Some(item) = remote.get("stats_interval") {
        stats.interval = ranged_integer(
            text,
            item,
            "remote.stats_interval",
            STATS_INTERVAL_RANGE,
            fallback.interval,
            diagnostics,
        );
    }
    stats
}

/// The integer twin of [`ranged_float`]: not an integer or out of range → the
/// key keeps `fallback` and a diagnostic is left. **No clamping** for the same
/// reason; a decimal (`2.5`) is rejected rather than rounded — the key counts
/// whole seconds and a rounded value would not be the one written.
fn ranged_integer(
    text: &str,
    item: &Item,
    key: &'static str,
    range: std::ops::RangeInclusive<u8>,
    fallback: u8,
    diagnostics: &mut Vec<Diagnostic>,
) -> u8 {
    let line = item.span().and_then(|span| line_of(text, span.start));
    let reject = |message: String| Diagnostic {
        key: Some(key),
        line,
        message,
    };
    let Some(value) = item.as_integer() else {
        diagnostics.push(reject(format!(
            "`{key}` must be an integer, found {}; using {fallback}",
            kind(item)
        )));
        return fallback;
    };
    match u8::try_from(value) {
        Ok(value) if range.contains(&value) => value,
        _ => {
            diagnostics.push(reject(format!(
                "`{key}` must be an integer between {} and {}, found {value}; using {fallback}",
                range.start(),
                range.end()
            )));
            fallback
        }
    }
}

/// A switch key: `true` or `false` — a TOML boolean, not the string `"true"`.
fn boolean(
    text: &str,
    item: &Item,
    key: &'static str,
    fallback: bool,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    if let Some(value) = item.as_bool() {
        return value;
    }
    diagnostics.push(Diagnostic {
        key: Some(key),
        line: item.span().and_then(|span| line_of(text, span.start)),
        message: format!(
            "`{key}` must be true or false, found {}; using {fallback}",
            kind(item)
        ),
    });
    fallback
}

/// A folder key: an absolute path or one under the home directory (`~`,
/// `~/…`), kept as written ([`expand_home`] resolves it where it is used). A
/// relative path would depend on bateri's own directory (`/` from the Dock), and
/// `~user` would need a passwd lookup — both rejected, like NUL.
fn folder(
    text: &str,
    item: &Item,
    key: &'static str,
    fallback: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> String {
    let accepted = item.as_str().filter(|path| {
        !path.contains('\0') && (path.starts_with('/') || *path == "~" || path.starts_with("~/"))
    });
    if let Some(path) = accepted {
        return path.to_owned();
    }
    let found = item
        .as_str()
        .map_or_else(|| kind(item).to_owned(), |value| format!("{value:?}"));
    diagnostics.push(Diagnostic {
        key: Some(key),
        line: item.span().and_then(|span| line_of(text, span.start)),
        message: format!(
            "`{key}` must be a folder starting with / or ~/, found {found}; using \"{fallback}\""
        ),
    });
    fallback.to_owned()
}

/// `[apps] sources` when the file does not write the key.
pub const DEFAULT_APP_SOURCES: &[&str] = &["bateri/textpen"];

/// `[apps] open_with` when the file does not write the key.
pub const DEFAULT_APP_OPEN_WITH: &str = "textpen";

/// `apps.open_with`: the name of a program, or the empty text. Anything else (another kind of
/// value, a name no program can have) is rejected with a diagnostic and `fallback` stays; no
/// other key of the section is touched by it.
fn app_open_with(
    text: &str,
    item: &Item,
    fallback: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> String {
    program_name("apps.open_with", text, item, diagnostics).unwrap_or_else(|| fallback.to_owned())
}

/// `apps.open_links_with`: as [`app_open_with`] reads its key, and what a file that does not write
/// the key leaves is `None` (the person has not decided): a rejected value keeps `fallback`,
/// whatever it is.
fn app_open_links_with(
    text: &str,
    item: &Item,
    fallback: &Option<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    program_name("apps.open_links_with", text, item, diagnostics).or_else(|| fallback.clone())
}

/// The name of a program, or the empty text, as the key `key` says it; `None` and a diagnostic
/// for anything else.
fn program_name(
    key: &'static str,
    text: &str,
    item: &Item,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    let line = item.span().and_then(|span| line_of(text, span.start));
    let Some(name) = item.as_str() else {
        diagnostics.push(Diagnostic {
            key: Some(key),
            line,
            message: format!(
                "`{key}` must be the name of a program or \"\", found {}; keeping the previous value",
                kind(item)
            ),
        });
        return None;
    };
    if !name.is_empty() && !pencere_host::apps::is_name(name) {
        diagnostics.push(Diagnostic {
            key: Some(key),
            line,
            message: format!(
                "`{key}` is the name of a program (lowercase letters, digits and `-`) or \"\", found {name:?}; keeping the previous value"
            ),
        });
        return None;
    }
    Some(name.to_owned())
}

/// The address of the `app.json` an `[apps] sources` entry names, or `None` if it names none.
///
/// Three spellings: `user/repo`, a GitHub project (its **latest release**'s `app.json`), a full
/// `https://` address, and a `file:///` one (a folder on this computer or one it mounts; what the
/// tests and a mirror use). An address is what `pencere_host::apps::is_address` says it is, and
/// the shorthand's parts are what GitHub lets a user and a repository be called. The entry is
/// compared as written otherwise (no trimming): [`app_sources`] trims what the file holds.
pub fn app_source_address(source: &str) -> Option<String> {
    if pencere_host::apps::is_address(source) {
        return Some(source.to_owned());
    }
    let (user, repo) = source.split_once('/')?;
    let user_ok = (1..=39).contains(&user.len())
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !user.starts_with('-')
        && !user.ends_with('-');
    let repo_ok = (1..=100).contains(&repo.len())
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && repo != "."
        && repo != "..";
    (user_ok && repo_ok)
        .then(|| format!("https://github.com/{user}/{repo}/releases/latest/download/app.json"))
}

/// `apps.sources`: an array of strings, each one an entry [`app_source_address`] reads.
///
/// **An entry that names nothing is dropped alone**, with a diagnostic naming it, and the others
/// stay: the list has no order that means something (two entries with the same address are one,
/// the first kept), unlike `remote.hosts`. A value that is not a list of strings is rejected
/// whole and `fallback`'s list stays. The flag is whether the list is all that the file wrote
/// (`false` when an entry was dropped or the value was rejected): [`Settings::apps_sources_whole`].
fn app_sources(
    text: &str,
    item: &Item,
    fallback: &[String],
    diagnostics: &mut Vec<Diagnostic>,
) -> (Vec<String>, bool) {
    const KEY: &str = "apps.sources";
    let Some(array) = item.as_array() else {
        diagnostics.push(Diagnostic {
            key: Some(KEY),
            line: item.span().and_then(|span| line_of(text, span.start)),
            message: format!(
                "`{KEY}` must be a list of strings like \"user/repo\", found {}; keeping the previous list",
                kind(item)
            ),
        });
        return (fallback.to_vec(), false);
    };
    let mut sources: Vec<String> = Vec::with_capacity(array.len());
    let mut addresses: Vec<String> = Vec::with_capacity(array.len());
    let mut whole = true;
    for value in array {
        let line = value.span().and_then(|span| line_of(text, span.start));
        let Some(entry) = value.as_str() else {
            diagnostics.push(Diagnostic {
                key: Some(KEY),
                line,
                message: format!(
                    "`{KEY}` entry is {}, not a string like \"user/repo\"; dropping it",
                    kind(&Item::Value(value.clone()))
                ),
            });
            whole = false;
            continue;
        };
        let entry = entry.trim();
        let Some(address) = app_source_address(entry) else {
            diagnostics.push(Diagnostic {
                key: Some(KEY),
                line,
                message: format!(
                    "`{KEY}` entry {entry:?} is not user/repo, an https:// address or a file:/// one; dropping it"
                ),
            });
            whole = false;
            continue;
        };
        if !addresses.contains(&address) {
            addresses.push(address);
            sources.push(entry.to_owned());
        }
    }
    (sources, whole)
}

/// `remote.hosts`: the array of `{ host, mark }` entries.
///
/// **A single broken entry rejects the whole key** and `fallback`'s list stays —
/// `parse_keeping`'s rule, without exception: dropping only the broken entry from
/// the list would change the order and could silently change a mark by bringing
/// an exact name behind a glob to the front. The diagnostic names the first
/// broken entry's line.
///
/// Both an inline array (`hosts = [{ … }]`) and an array of tables
/// (`[[remote.hosts]]`) are accepted: both write the same list and a user
/// writing TOML by hand can choose the second too.
fn host_rules(
    text: &str,
    item: &Item,
    fallback: &[HostRule],
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<HostRule> {
    const KEY: &str = "remote.hosts";
    let reject = |span: Option<std::ops::Range<usize>>, found: String| Diagnostic {
        key: Some(KEY),
        line: span.and_then(|span| line_of(text, span.start)),
        message: format!(
            "`{KEY}` must be a list of {{ host = \"pattern\", mark = \"production\", \
             \"staging\", \"development\", \"none\" or \"#rrggbb\", integration = true \
             or false, commands = \"off\", \"own\", \"screen\" or \"full\", profiles = true \
             or false }} with a mark, an integration, a commands level, profiles or any of \
             them, found {found}; keeping the previous list"
        ),
    };
    let mut entries: Vec<(&dyn TableLike, Option<std::ops::Range<usize>>)> = Vec::new();
    if let Some(array) = item.as_array() {
        for value in array {
            let Some(table) = value.as_inline_table() else {
                let found = "an entry that is not a { … } table".to_owned();
                diagnostics.push(reject(value.span(), found));
                return fallback.to_vec();
            };
            entries.push((table, value.span()));
        }
    } else if let Some(tables) = item.as_array_of_tables() {
        entries.extend(
            tables
                .iter()
                .map(|table| (table as &dyn TableLike, table.span())),
        );
    } else {
        diagnostics.push(reject(item.span(), kind(item).to_owned()));
        return fallback.to_vec();
    }
    let mut rules = Vec::with_capacity(entries.len());
    for (table, span) in entries {
        let pattern = table
            .get("host")
            .and_then(Item::as_str)
            .filter(|pattern| !pattern.is_empty());
        let mark = table.get("mark").and_then(Item::as_str).and_then(|mark| {
            HostMark::NAMES
                .iter()
                .find(|(name, _)| *name == mark)
                .map(|(_, named)| *named)
                .or_else(|| crate::theme::hex_color(mark).map(HostMark::Rgb))
        });
        // `integration`: a boolean; an entry may carry it alone, and then
        // it has no mark. A value of another type rejects the list like a bad mark.
        let integration = match table.get("integration") {
            None => None,
            Some(item) => match item.as_bool() {
                Some(on) => Some(on),
                None => {
                    let found = format!(
                        "integration {} for {:?}",
                        kind(item),
                        pattern.unwrap_or_default()
                    );
                    diagnostics.push(reject(span, found));
                    return fallback.to_vec();
                }
            },
        };
        // `commands`: one of [`CommandLevel::NAMES`]; like `integration` it may stand alone.
        let commands = match table.get("commands") {
            None => None,
            Some(item) => {
                let level = item.as_str().and_then(|word| {
                    CommandLevel::NAMES
                        .iter()
                        .find(|(name, _)| *name == word)
                        .map(|(_, level)| *level)
                });
                if level.is_none() {
                    let found = format!(
                        "commands {} for {:?}",
                        item.as_str()
                            .map_or_else(|| kind(item).to_owned(), |word| format!("{word:?}")),
                        pattern.unwrap_or_default()
                    );
                    diagnostics.push(reject(span, found));
                    return fallback.to_vec();
                }
                level
            }
        };
        // `profiles`: a boolean, alone or with the rest, as `integration` is.
        let profiles = match table.get("profiles") {
            None => None,
            Some(item) => match item.as_bool() {
                Some(on) => Some(on),
                None => {
                    let found = format!(
                        "profiles {} for {:?}",
                        kind(item),
                        pattern.unwrap_or_default()
                    );
                    diagnostics.push(reject(span, found));
                    return fallback.to_vec();
                }
            },
        };
        // `Some(None)`: an `integration`-, `commands`- or `profiles`-only entry, without a mark.
        let mark = match (
            mark,
            table.get("mark"),
            integration.is_some() || commands.is_some() || profiles.is_some(),
        ) {
            (None, None, true) => Some(None),
            (mark, _, _) => mark.map(Some),
        };
        match (pattern, mark) {
            (Some(pattern), Some(mark)) => rules.push(HostRule {
                pattern: pattern.to_owned(),
                mark,
                integration,
                commands,
                profiles,
            }),
            (None, _) => {
                diagnostics.push(reject(span, "an entry without a host".to_owned()));
                return fallback.to_vec();
            }
            (Some(pattern), None) => {
                let found = match table.get("mark").and_then(Item::as_str) {
                    Some(mark) => format!("mark {mark:?} for {pattern:?}"),
                    None => format!("no mark for {pattern:?}"),
                };
                diagnostics.push(reject(span, found));
                return fallback.to_vec();
            }
        }
    }
    rules
}

/// The value's spelling is in the `names` table. The tables carry every variant
/// (guard `every_name_reads_back_as_its_value`), an empty string would only be
/// the symptom of a missing table.
pub(crate) fn name_in<T: PartialEq>(names: &'static [(&'static str, T)], value: T) -> &'static str {
    names
        .iter()
        .find(|(_, named)| *named == value)
        .map_or("", |(name, _)| *name)
}

/// The 1-based line of a byte position.
///
/// `toml_edit`'s own translation (`translate_position`) is private to the crate;
/// the position the parser gives is always inside the text but `get` still turns
/// out-of-bounds into `None`, so there is no slicing panic.
pub(crate) fn line_of(text: &str, offset: usize) -> Option<usize> {
    let before = text.as_bytes().get(..offset)?;
    Some(before.iter().filter(|&&byte| byte == b'\n').count() + 1)
}

/// The part of the parser's message that fits the subtitle: the reason, without
/// the "expected" list.
///
/// `toml_edit` builds the message as "reason, expected a, b, …" and the list can
/// reach ten items (`a = "\q"`); it would be cut off in a one-line subtitle and
/// showing the user the line is enough anyway.
fn parser_reason(message: &str) -> &str {
    message
        .split_once(", expected")
        .map_or(message, |(reason, _)| reason)
}

/// The type of the value found, for the diagnostic text.
pub(crate) fn kind(item: &Item) -> &'static str {
    match item {
        Item::None => "nothing",
        Item::Table(_) => "a section",
        // `[[terminal]]`: an **array** of sections. Saying "must be a section,
        // found a section" wouldn't tell the user to turn `[[…]]` into `[…]`.
        Item::ArrayOfTables(_) => "an array of sections (`[[…]]`)",
        Item::Value(value) => match value {
            toml_edit::Value::String(_) => "a string",
            toml_edit::Value::Integer(_) => "an integer",
            toml_edit::Value::Float(_) => "a float",
            toml_edit::Value::Boolean(_) => "a boolean",
            toml_edit::Value::Datetime(_) => "a date",
            toml_edit::Value::Array(_) => "an array",
            toml_edit::Value::InlineTable(_) => "a section",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(text: &str) -> Settings {
        let parsed = Settings::parse(text).expect("parseable text");
        assert_eq!(
            parsed.diagnostics,
            Vec::new(),
            "no diagnostic expected: {text}"
        );
        parsed.settings
    }

    fn rejected(text: &str) -> (Settings, Diagnostic) {
        let parsed = Settings::parse(text).expect("parseable text");
        let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
            .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
        (parsed.settings, diagnostic)
    }

    #[test]
    fn empty_file_is_default() {
        assert_eq!(clean(""), Settings::default());
        assert_eq!(clean("# yalnız yorum\n\n"), Settings::default());
    }

    #[test]
    fn template_is_the_defaults() {
        // The file "Settings…" creates mustn't change today's behavior: no
        // diagnostic and the defaults themselves. If a default changes and the
        // template doesn't, this fails here.
        assert_eq!(clean(Settings::TEMPLATE), Settings::default());

        // Every key that has a default is **written**, not in a comment: the user
        // changes the value in place and choosing a theme from the menu writes the
        // line in place. An empty template would pass the equality above too.
        let doc = document(Settings::TEMPLATE).expect("template TOML");
        for (section, key) in [
            ("terminal", "scrollback"),
            ("terminal", "cursor"),
            ("terminal", "cursor_blink"),
            ("terminal", "cursor_radius"),
            ("terminal", "cursor_glow"),
            ("terminal", "cursor_unfocused"),
            ("terminal", "cursor_blink_interval"),
            ("terminal", "confirm_close"),
            ("terminal", "restore_windows"),
            ("terminal", "scrollbar"),
            ("commands", "level"),
            ("agents", "claude_integration"),
            ("agents", "claude_skill"),
            ("feedback", "haptics"),
            ("feedback", "sounds"),
            ("feedback", "apps"),
            ("appearance", "theme"),
            ("appearance", "light_theme"),
            ("appearance", "dark_theme"),
            ("appearance", "content_edge"),
            ("appearance", "minimum_contrast"),
            ("appearance", "dim_unfocused_splits"),
            ("appearance", "focus_frame"),
            ("appearance", "split_style"),
            ("appearance", "tab_details"),
            ("appearance", "minimized_panes"),
            ("appearance", "resize_in_steps"),
            ("appearance", "tab_icons"),
            ("appearance", "tab_icon_colors"),
            ("appearance", "tab_running"),
            ("appearance", "tab_position"),
            ("font", "size"),
            ("font", "line_height"),
            ("font", "letter_spacing"),
            ("font", "smoothing"),
            ("clipboard", "osc52"),
            ("motion", "cursor_motion"),
            ("motion", "reduce_motion"),
            ("motion", "smooth_scroll"),
            ("motion", "scroll_bounce"),
            ("motion", "keypress"),
            ("motion", "erase"),
            ("motion", "dock_arrival"),
            ("shell", "integration"),
            ("shell", "completion_list"),
            ("shell", "ports"),
            ("shell", "python_env"),
            ("shell", "node_version"),
            ("remote", "hosts"),
            ("remote", "download_dir"),
            ("remote", "download_conflict"),
            ("remote", "download_notify"),
            ("remote", "stats"),
            ("remote", "stats_interval"),
            ("remote", "integration"),
            ("apps", "sources"),
            ("apps", "open_with"),
        ] {
            assert!(
                doc.get(section).and_then(|s| s.get(key)).is_some(),
                "{section}.{key} is missing from the template"
            );
        }

        // `family`, which has no default, is an example in a comment; a user who
        // uncomments it must find a valid value.
        let uncommented = Settings::TEMPLATE.replace("# family = ", "family = ");
        assert_ne!(
            uncommented,
            Settings::TEMPLATE,
            "no family example in the template"
        );
        assert!(clean(&uncommented).font.family.is_some());
    }

    #[test]
    fn documented_template_is_the_template() {
        // `docs/SETTINGS.md` shows the template as it is; a copy would drift.
        let doc = include_str!("../../../docs/SETTINGS.md");
        let (_, after) = doc
            .split_once("### Template\n")
            .expect("no template heading in SETTINGS.md");
        let (_, block) = after
            .split_once("```toml\n")
            .expect("no toml block under the heading");
        let (block, _) = block
            .split_once("```")
            .expect("the toml block doesn't close");
        assert_eq!(block, Settings::TEMPLATE);
    }

    #[test]
    fn scrollback_is_read() {
        assert_eq!(clean("[terminal]\nscrollback = 500\n").scrollback, 500);
        // An inline table is the same section.
        assert_eq!(clean("terminal = { scrollback = 0 }").scrollback, 0);
        assert_eq!(
            clean(&format!("[terminal]\nscrollback = {SCROLLBACK_MAX}")).scrollback,
            SCROLLBACK_MAX
        );
    }

    #[test]
    fn wrong_type_falls_back_to_default_with_diagnostic() {
        let (settings, diagnostic) = rejected("[terminal]\n\nscrollback = \"çok\"\n");
        assert_eq!(settings, Settings::default());
        assert_eq!(diagnostic.key, Some("terminal.scrollback"));
        assert_eq!(diagnostic.line, Some(3));
        assert_eq!(
            diagnostic.to_string(),
            "line 3: `terminal.scrollback` must be an integer, found a string; using 10000"
        );

        let (settings, diagnostic) = rejected("[terminal]\nscrollback = 1.5\n");
        assert_eq!(settings, Settings::default());
        assert!(diagnostic.message.contains("a float"), "{diagnostic}");

        let (settings, diagnostic) = rejected("[terminal]\nscrollback = -1\n");
        assert_eq!(settings, Settings::default());
        assert!(diagnostic.message.contains("negative"), "{diagnostic}");
    }

    #[test]
    fn scrollback_over_the_ceiling_is_clamped_with_diagnostic() {
        let (settings, diagnostic) = rejected("[terminal]\nscrollback = 1000000\n");
        assert_eq!(settings.scrollback, SCROLLBACK_MAX);
        assert_eq!(diagnostic.key, Some("terminal.scrollback"));
        assert_eq!(diagnostic.line, Some(2));
    }

    #[test]
    fn theme_name_is_read() {
        assert_eq!(clean("[appearance]\ntheme = \"paper\"\n").theme, "paper");
        // The default is to follow the system, the pair is the embedded themes.
        let defaults = clean("");
        assert_eq!(
            (
                defaults.theme.as_str(),
                defaults.light_theme.as_str(),
                defaults.dark_theme.as_str()
            ),
            ("system", "bateri-light", "bateri")
        );
        // The section can be written inline too; a neighboring section doesn't
        // break reading.
        let settings = clean("appearance = { theme = \"a b.c\" }\n[terminal]\nscrollback = 3\n");
        assert_eq!((settings.theme.as_str(), settings.scrollback), ("a b.c", 3));

        let settings = clean("[appearance]\nlight_theme = \"paper\"\ndark_theme = \"ink\"\n");
        assert_eq!(
            (
                settings.theme.as_str(),
                settings.light_theme.as_str(),
                settings.dark_theme.as_str()
            ),
            ("system", "paper", "ink")
        );
    }

    #[test]
    fn theme_follows_the_appearance_only_when_system() {
        let pair = Settings {
            light_theme: "paper".to_owned(),
            dark_theme: "ink".to_owned(),
            ..Settings::default()
        };
        assert_eq!(pair.theme_for(true), "ink");
        assert_eq!(pair.theme_for(false), "paper");
        assert!(pair.follows_system());
        // A fixed name is independent of the appearance; even if the pair stays in
        // place it isn't read.
        let fixed = Settings {
            theme: "bateri".to_owned(),
            ..pair
        };
        assert_eq!(fixed.theme_for(true), "bateri");
        assert_eq!(fixed.theme_for(false), "bateri");
        assert!(!fixed.follows_system());
    }

    #[test]
    fn unchanged_settings_have_no_changes() {
        // On every save the whole file is re-read; the same text must give an
        // empty difference, otherwise every save would rebuild the history and
        // request a frame.
        let text = "[terminal]\nscrollback = 500\n[appearance]\ntheme = \"paper\"\n";
        assert_eq!(clean(text).changes(&clean(text)), Changes::default());
        assert_eq!(
            Settings::default().changes(&Settings::default()),
            Changes::default()
        );
    }

    #[test]
    fn scrollback_change_is_a_terminal_change() {
        let before = clean("[terminal]\nscrollback = 500\n");
        let after = clean("[terminal]\nscrollback = 20\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                terminal: true,
                font: false,
                motion: false,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        assert_eq!(
            after.terminal(),
            TerminalOptions {
                scrollback: 20,
                osc52: Osc52::Copy,
                cursor: CaretShape::default(),
                blink: CursorBlink::default(),
            }
        );
        // Theme names aren't a terminal option: the theme is re-resolved on every
        // save (`bt-shell`), the difference can't gate it.
        let themed = clean("[terminal]\nscrollback = 500\n[appearance]\ntheme = \"paper\"\n");
        assert_eq!(before.changes(&themed), Changes::default());
    }

    #[test]
    fn rejected_values_keep_the_given_settings() {
        // The save-time rule (a code-review finding): had a wrong-typed save of
        // `scrollback` fallen to the default (ten thousand), a hundred-thousand
        // history would have been irreversibly truncated at that moment. A value
        // that isn't accepted takes the given settings' and the diagnostic says
        // **that**.
        let current = Settings {
            scrollback: 100_000,
            cursor: CaretShape::default(),
            cursor_blink: CursorBlink::default(),
            caret: CaretStyle::default(),
            blink_interval: CURSOR_BLINK_INTERVAL,
            theme: "paper".to_owned(),
            light_theme: "chalk".to_owned(),
            dark_theme: "ink".to_owned(),
            content_edge: ContentEdge::Line,
            minimum_contrast: 4.5,
            dim_unfocused_splits: true,
            focus_frame: true,
            split_style: SplitStyle::Lines,
            tab_details: TabDetails::Always,
            minimized_panes: MinimizedPanes::TopRight,
            resize_in_steps: true,
            tab_icons: false,
            tab_icon_colors: IconColors::Brand,
            tab_running: TabRunning::Breathe,
            tab_position: TabPosition::Side,
            font: FontOptions::default(),
            osc52: Osc52::Copy,
            cursor_motion: CursorMotion::Spring,
            reduce_motion: ReduceMotion::System,
            smooth_scroll: SmoothScroll::On,
            scroll_bounce: ScrollBounce::Off,
            keypress: Keypress::Fade,
            erase: Erase::Recede,
            dock_arrival: DockArrival::Ripple,
            shell_integration: ShellIntegration::Auto,
            shell_completion_list: true,
            shell_ports: true,
            shell_python_env: true,
            shell_node_version: true,
            confirm_close: ConfirmClose::Always,
            restore_windows: RestoreWindows::Off,
            keep_running: KeepRunning::Quit,
            commands_level: CommandLevel::Own,
            agents_claude_integration: true,
            agents_claude_skill: false,
            feedback_haptics: true,
            feedback_sounds: true,
            feedback_apps: true,
            scrollbar: Scrollbar::Always,
            remote_hosts: Vec::new(),
            remote_files: RemoteFiles::default(),
            remote_stats: RemoteStatsSettings::default(),
            hotkey_window: HotkeyWindowSettings::default(),
            remote_integration: RemoteIntegration::default(),
            apps_sources: Settings::default().apps_sources,
            apps_sources_whole: true,
            apps_open_with: Settings::default().apps_open_with,
            apps_open_links_with: None,
            keys: Vec::new(),
        };
        let parsed = Settings::parse_keeping(
            "[terminal]\nscrollback = \"100000\"\n[appearance]\ntheme = 3\n",
            &current,
        )
        .expect("parseable text");
        assert_eq!(parsed.settings.scrollback, 100_000);
        assert_eq!(parsed.settings.theme, "paper");
        assert_eq!(
            parsed
                .diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>(),
            [
                "`terminal.scrollback` must be an integer, found a string; using 100000",
                "`appearance.theme` must be a string, found an integer; using \"paper\"",
            ]
        );
        // A key **not in** the file is still the default: the file says nothing,
        // and there is no value that isn't accepted either.
        assert_eq!(parsed.settings.light_theme, "bateri-light");
        assert_eq!(parsed.settings.dark_theme, "bateri");
        assert_eq!(parsed.settings.content_edge, ContentEdge::Fade);

        // A value above the ceiling is clamped to the ceiling, not to the given
        // one: the intent is clear.
        let parsed = Settings::parse_keeping("[terminal]\nscrollback = 1000000\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.scrollback, SCROLLBACK_MAX);

        // The section has the wrong type: all of the section's keys count as not
        // accepted — `restore_windows` takes its safe side, not the given one.
        let parsed = Settings::parse_keeping("terminal = 5\nappearance = 1\n", &current)
            .expect("parseable text");
        assert_eq!(
            parsed.settings,
            Settings {
                restore_windows: RestoreWindows::Layout,
                ..current.clone()
            }
        );
        assert_eq!(parsed.diagnostics.len(), 2);

        // `parse` is the startup rule: the same text falls to the default.
        assert_eq!(
            Settings::parse("terminal = 5\nappearance = 1\n")
                .expect("parseable text")
                .settings,
            Settings {
                restore_windows: RestoreWindows::Layout,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn font_is_read() {
        // If not in the file, the chain and 13 points.
        assert_eq!(
            clean("").font,
            FontOptions {
                family: None,
                size: 13.0,
                line_height: 1.0,
                letter_spacing: 1.0,
                features: BTreeMap::new(),
                smoothing: false,
            }
        );
        assert_eq!(
            clean("[font]\nfamily = \"Monaco\"\nsize = 14.5\n").font,
            FontOptions {
                family: Some("Monaco".to_owned()),
                size: 14.5,
                line_height: 1.0,
                letter_spacing: 1.0,
                features: BTreeMap::new(),
                smoothing: false,
            }
        );
        // An integer is a point size too: the first thing the user will write is
        // `size = 14`.
        assert_eq!(clean("[font]\nsize = 14\n").font.size, 14.0);
        // An empty family (whitespace alone too) means the chain, not an error;
        // the name is trimmed.
        assert_eq!(clean("[font]\nfamily = \"\"\n").font.family, None);
        assert_eq!(clean("[font]\nfamily = \"  \"\n").font.family, None);
        assert_eq!(
            clean("font = { family = \" Menlo \" }\n").font.family,
            Some("Menlo".to_owned())
        );
    }

    #[test]
    fn broken_font_size_falls_back_with_diagnostic() {
        // TOML accepts `nan` and `inf` as numbers; the type check lets them
        // through, the rule mustn't. Negative and zero point sizes too.
        for (value, found) in [
            ("-1", "-1"),
            ("0", "0"),
            ("0.0", "0"),
            ("-2.5", "-2.5"),
            ("nan", "NaN"),
            ("inf", "inf"),
        ] {
            let (settings, diagnostic) = rejected(&format!("[font]\nsize = {value}\n"));
            assert_eq!(settings, Settings::default(), "{value}");
            assert_eq!(diagnostic.key, Some("font.size"), "{value}");
            assert_eq!(diagnostic.line, Some(2), "{value}");
            assert_eq!(
                diagnostic.message,
                format!("`font.size` must be a number greater than 0, found {found}; using 13")
            );
        }
        let (settings, diagnostic) = rejected("[font]\nsize = \"14\"\n");
        assert_eq!(settings, Settings::default());
        assert_eq!(
            diagnostic.message,
            "`font.size` must be a number, found a string; using 13"
        );

        let (settings, diagnostic) = rejected("[font]\nfamily = 3\n");
        assert_eq!(settings, Settings::default());
        assert_eq!(diagnostic.key, Some("font.family"));
        assert_eq!(
            diagnostic.message,
            "`font.family` must be a string, found an integer; using the default font"
        );
    }

    #[test]
    fn rejected_font_values_keep_the_given_settings() {
        // The save-time rule applies to the font too: a half-saved point size
        // mustn't slam the window to the default and bring it back.
        let current = Settings {
            font: FontOptions {
                family: Some("Monaco".to_owned()),
                size: 18.0,
                line_height: 1.0,
                letter_spacing: 1.0,
                features: BTreeMap::new(),
                smoothing: false,
            },
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[font]\nfamily = false\nsize = 0\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.font, current.font);
        assert_eq!(
            parsed
                .diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>(),
            [
                "`font.family` must be a string, found a boolean; using \"Monaco\"",
                "`font.size` must be a number greater than 0, found 0; using 18",
            ]
        );
        let parsed = Settings::parse_keeping("font = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings, current);
        assert_eq!(parsed.diagnostics.len(), 1);
    }

    #[test]
    fn font_change_is_a_font_change() {
        let before = clean("[font]\nsize = 13\n");
        let font_only = Changes {
            terminal: false,
            font: true,
            motion: false,
            caret: false,
            remote: false,
            stats: false,
            hotkey: false,
            scrollbar: false,
            content_edge: false,
            contrast: false,
            dim_splits: false,
            focus_frame: false,
            split_style: false,
            tab_details: false,
            minimized_panes: false,
            resize_in_steps: false,
            tab_icons: false,
            tab_position: false,
            ports: false,
            completion_list: false,
            environment: false,
            keys: false,
            feedback: false,
        };
        assert_eq!(before.changes(&clean("[font]\nsize = 14\n")), font_only);
        assert_eq!(
            before.changes(&clean("[font]\nfamily = \"Monaco\"\nsize = 13\n")),
            font_only
        );
        // A default written explicitly isn't a difference: saving doesn't make the
        // atlas be rebuilt.
        assert_eq!(Settings::default().changes(&before), Changes::default());
    }

    #[test]
    fn minimum_contrast_is_read() {
        assert_eq!(Settings::default().minimum_contrast, MINIMUM_CONTRAST);
        assert_eq!(
            clean("[appearance]\nminimum_contrast = 4.5\n").minimum_contrast,
            4.5
        );
        // An integer is a number too; 1 turns the rule off.
        assert_eq!(
            clean("[appearance]\nminimum_contrast = 1\n").minimum_contrast,
            1.0
        );
        for value in ["0.5", "22", "\"high\""] {
            let parsed = Settings::parse(&format!("[appearance]\nminimum_contrast = {value}\n"))
                .expect("parseable text");
            assert_eq!(
                parsed.settings.minimum_contrast, MINIMUM_CONTRAST,
                "{value}"
            );
            let keys: Vec<_> = parsed.diagnostics.iter().map(|d| d.key).collect();
            assert_eq!(keys, [Some("appearance.minimum_contrast")], "{value}");
        }
        // A change is its own news: it goes to the sessions, nothing else.
        let after = clean("[appearance]\nminimum_contrast = 7\n");
        assert_eq!(
            Settings::default().changes(&after),
            Changes {
                contrast: true,
                ..Changes::default()
            }
        );
    }

    #[test]
    fn dim_unfocused_splits_is_read() {
        // Off by default: a split tab tells its focused pane by the frame.
        assert!(!Settings::default().dim_unfocused_splits);
        assert!(clean("[appearance]\ndim_unfocused_splits = true\n").dim_unfocused_splits);
        assert!(!clean("[appearance]\ndim_unfocused_splits = false\n").dim_unfocused_splits);
        // A wrong type is rejected with the default and a diagnostic of its own.
        let (settings, diagnostic) = rejected("[appearance]\ndim_unfocused_splits = \"yes\"\n");
        assert!(!settings.dim_unfocused_splits);
        assert_eq!(diagnostic.key, Some("appearance.dim_unfocused_splits"));
        // A change is its own news: it goes to the tabs, nothing else.
        let after = clean("[appearance]\ndim_unfocused_splits = true\n");
        assert_eq!(
            Settings::default().changes(&after),
            Changes {
                dim_splits: true,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                tab_icons: false,
                ..Changes::default()
            }
        );
        // The edit writes the one line and keeps what it doesn't know.
        let written = Settings::with_edit(
            "[appearance]\ntheme = \"system\"\nfuture = 1\n",
            &SettingsEdit::DimUnfocusedSplits(true),
        )
        .expect("writable text");
        assert_eq!(
            written,
            "[appearance]\ntheme = \"system\"\nfuture = 1\ndim_unfocused_splits = true\n"
        );
    }

    #[test]
    fn focus_frame_is_read() {
        // Off by default: a card standing nearer and the cursor tell the
        // focused pane.
        assert!(!Settings::default().focus_frame);
        assert!(clean("[appearance]\nfocus_frame = true\n").focus_frame);
        assert!(!clean("[appearance]\nfocus_frame = false\n").focus_frame);
        // A wrong type is rejected with the default and a diagnostic of its own.
        let (settings, diagnostic) = rejected("[appearance]\nfocus_frame = 1\n");
        assert!(!settings.focus_frame);
        assert_eq!(diagnostic.key, Some("appearance.focus_frame"));
        // A change is its own news: it goes to the tabs, nothing else.
        let after = clean("[appearance]\nfocus_frame = true\n");
        assert_eq!(
            Settings::default().changes(&after),
            Changes {
                focus_frame: true,
                ..Changes::default()
            }
        );
        // The edit writes the one line and keeps what it doesn't know.
        let written = Settings::with_edit(
            "[appearance]\ntheme = \"system\"\nfuture = 1\n",
            &SettingsEdit::FocusFrame(true),
        )
        .expect("writable text");
        assert_eq!(
            written,
            "[appearance]\ntheme = \"system\"\nfuture = 1\nfocus_frame = true\n"
        );
    }

    #[test]
    fn resize_in_steps_is_read() {
        // Off by default: the window follows the pointer, the way most
        // terminals resize.
        assert!(!Settings::default().resize_in_steps);
        assert!(clean("[appearance]\nresize_in_steps = true\n").resize_in_steps);
        assert!(!clean("[appearance]\nresize_in_steps = false\n").resize_in_steps);
        // A wrong type is rejected with the default and a diagnostic of its own.
        let (settings, diagnostic) = rejected("[appearance]\nresize_in_steps = 1\n");
        assert!(!settings.resize_in_steps);
        assert_eq!(diagnostic.key, Some("appearance.resize_in_steps"));
        // A change is its own news: it goes to the windows, nothing else.
        let after = clean("[appearance]\nresize_in_steps = true\n");
        assert_eq!(
            Settings::default().changes(&after),
            Changes {
                resize_in_steps: true,
                ..Changes::default()
            }
        );
        // The edit writes the one line and keeps what it doesn't know.
        let written = Settings::with_edit(
            "[appearance]\ntheme = \"system\"\nfuture = 1\n",
            &SettingsEdit::ResizeInSteps(true),
        )
        .expect("writable text");
        assert_eq!(
            written,
            "[appearance]\ntheme = \"system\"\nfuture = 1\nresize_in_steps = true\n"
        );
    }

    #[test]
    fn osc52_is_read() {
        // On if not in the file: vim over ssh having its copy work out of the box.
        assert_eq!(clean("").osc52, Osc52::Copy);
        assert_eq!(clean("[clipboard]\nosc52 = \"copy\"\n").osc52, Osc52::Copy);
        assert_eq!(clean("[clipboard]\nosc52 = \"off\"\n").osc52, Osc52::Off);
        assert_eq!(clean("clipboard = { osc52 = \"off\" }\n").osc52, Osc52::Off);
    }

    #[test]
    fn unrecognized_osc52_is_off_with_diagnostic() {
        // Falls to off: the read direction's name, an uppercase spelling, `false`,
        // a number and a section — none returns to the default (on).
        for (value, found) in [
            ("\"paste\"", "\"paste\""),
            ("\"Copy\"", "\"Copy\""),
            ("false", "a boolean"),
            ("1", "an integer"),
            ("{ mode = \"copy\" }", "a section"),
        ] {
            let (settings, diagnostic) = rejected(&format!("[clipboard]\nosc52 = {value}\n"));
            assert_eq!(
                settings,
                Settings {
                    osc52: Osc52::Off,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("clipboard.osc52"), "{value}");
            assert_eq!(diagnostic.line, Some(2), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`clipboard.osc52` must be \"copy\" or \"off\", found {found}; using \"off\""
                )
            );
        }
        // The section has the wrong type: its key counts as not accepted, off
        // again.
        let (settings, diagnostic) = rejected("clipboard = \"copy\"\n");
        assert_eq!(settings.osc52, Osc52::Off);
        assert_eq!(diagnostic.key, Some("clipboard"));
    }

    #[test]
    fn rejected_osc52_is_off_even_when_the_given_settings_copy() {
        // The only exception to the save-time "keep the current value" rule: a
        // turn-off mistyped as `"of"` mustn't keep the clipboard on.
        let current = Settings::default();
        assert_eq!(current.osc52, Osc52::Copy);
        for text in ["[clipboard]\nosc52 = \"of\"\n", "clipboard = 5\n"] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.osc52, Osc52::Off, "{text}");
            assert_eq!(parsed.diagnostics.len(), 1, "{text}");
        }
        // A key deleted from the file returns to the default: there is no value
        // that isn't accepted, the user wants the default.
        let off = Settings {
            osc52: Osc52::Off,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("", &off).expect("parseable text");
        assert_eq!(parsed.settings.osc52, Osc52::Copy);
    }

    #[test]
    fn osc52_change_is_a_terminal_change() {
        // A live change goes with **all** of the terminal options: `scrollback`
        // is carried alongside, it doesn't pull it to the default.
        let before = clean("[terminal]\nscrollback = 500\n");
        let after = clean("[terminal]\nscrollback = 500\n[clipboard]\nosc52 = \"off\"\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                terminal: true,
                font: false,
                motion: false,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        assert_eq!(
            after.terminal(),
            TerminalOptions {
                scrollback: 500,
                osc52: Osc52::Off,
                cursor: CaretShape::default(),
                blink: CursorBlink::default(),
            }
        );
    }

    #[test]
    fn cursor_shape_is_read() {
        // If not in the file, `block`: the same as alacritty's default, so the
        // behavior before the setting arrived is preserved exactly.
        assert_eq!(clean("").cursor, CaretShape::Block);
        assert_eq!(
            clean("[terminal]\ncursor = \"underline\"\n").cursor,
            CaretShape::Underline
        );
        // An inline table is the same section.
        assert_eq!(
            clean("terminal = { cursor = \"beam\" }").cursor,
            CaretShape::Beam
        );
        // An unrecognized value **doesn't change** the key and leaves a
        // diagnostic; case-sensitive.
        for text in [
            "[terminal]\ncursor = \"bar\"\n",
            "[terminal]\ncursor = \"Block\"\n",
        ] {
            let (settings, diagnostic) = rejected(text);
            assert_eq!(settings.cursor, CaretShape::Block, "{text}");
            assert_eq!(diagnostic.key, Some("terminal.cursor"), "{text}");
        }
        // If the section **isn't a section** (e.g. `terminal = 1`) the key falls
        // to fallback — the same as `scrollback`'s second arm. The diagnostic
        // belongs to the section itself, not the key.
        let (settings, diagnostic) = rejected("terminal = 1");
        assert_eq!(settings.cursor, CaretShape::Block);
        assert_eq!(diagnostic.key, Some("terminal"));
    }

    #[test]
    fn cursor_blink_is_read() {
        // `off` if not in the file: a blinking cursor keeps the window
        // permanently busy and that must be something the user **chose**.
        assert_eq!(clean("").cursor_blink, CursorBlink::Off);
        assert_eq!(
            clean("[terminal]\ncursor_blink = \"auto\"\n").cursor_blink,
            CursorBlink::Auto
        );
        assert_eq!(
            clean("terminal = { cursor_blink = \"on\" }").cursor_blink,
            CursorBlink::On
        );
        let (settings, diagnostic) = rejected("[terminal]\ncursor_blink = \"yes\"\n");
        assert_eq!(settings.cursor_blink, CursorBlink::Off);
        assert_eq!(diagnostic.key, Some("terminal.cursor_blink"));
    }

    #[test]
    fn the_blink_setting_overrides_what_the_program_asks() {
        // `auto` follows the application; the others **override** and both
        // directions of overriding are a must: vim sending `\e[5 q` mustn't break
        // through `off`, and a program sending `\e[2 q` mustn't silence `on`.
        assert!(CursorBlink::Auto.resolve(true));
        assert!(!CursorBlink::Auto.resolve(false));
        assert!(CursorBlink::On.resolve(false), "on ezmedi");
        assert!(!CursorBlink::Off.resolve(true), "off ezmedi");
    }

    #[test]
    fn cursor_motion_is_read() {
        // `spring` if not in the file: not shipping the feature off is the
        // decision itself.
        assert_eq!(clean("").cursor_motion, CursorMotion::Spring);
        assert_eq!(
            clean("[motion]\ncursor_motion = \"snap\"\n").cursor_motion,
            CursorMotion::Snap
        );
        assert_eq!(
            clean("[motion]\ncursor_motion = \"ease\"\n").cursor_motion,
            CursorMotion::Ease
        );
        assert_eq!(
            clean("motion = { cursor_motion = \"spring\" }\n").cursor_motion,
            CursorMotion::Spring
        );
    }

    #[test]
    fn unrecognized_cursor_motion_keeps_its_own_key() {
        // `osc52`'s "a value that isn't accepted falls to off" exception does
        // **not** pass here: the cost of a wrong guess is a visible animation, not
        // a silent clipboard leak. So the rule is the other keys':
        // the key stays at its own value, with a diagnostic beside it.
        for (value, found) in [
            ("\"sprong\"", "\"sprong\""),
            ("\"Spring\"", "\"Spring\""),
            ("true", "a boolean"),
            ("{ style = \"snap\" }", "a section"),
        ] {
            let (settings, diagnostic) = rejected(&format!("[motion]\ncursor_motion = {value}\n"));
            assert_eq!(settings, Settings::default(), "{value}");
            assert_eq!(diagnostic.key, Some("motion.cursor_motion"), "{value}");
            assert_eq!(diagnostic.line, Some(2), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`motion.cursor_motion` must be \"snap\", \"ease\" or \"spring\", \
found {found}; using \"spring\""
                )
            );
        }
        // The value that stands in at save time is the **current** setting, not
        // the default: the style on screen mustn't change because of a typo.
        let current = Settings {
            cursor_motion: CursorMotion::Ease,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[motion]\ncursor_motion = \"sprong\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.cursor_motion, CursorMotion::Ease);
        assert!(parsed.diagnostics[0].message.ends_with("using \"ease\""));
        // The section has the wrong type: its key counts as not accepted.
        let parsed = Settings::parse_keeping("motion = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.cursor_motion, CursorMotion::Ease);
        assert_eq!(parsed.diagnostics[0].key, Some("motion"));
    }

    #[test]
    fn cursor_motion_change_is_a_motion_change() {
        // Its own difference: the style goes to the renderer's rhythm, not to the
        // session or the font — it mustn't move either.
        let before = clean("");
        let after = clean("[motion]\ncursor_motion = \"snap\"\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                terminal: false,
                font: false,
                motion: true,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        assert_eq!(after.changes(&after), Changes::default());
    }

    #[test]
    fn reduce_motion_is_read() {
        // `system` if not in the file: the most likely choice is "follow the
        // system" and that is the reason the key is three-valued (`ReduceMotion`).
        assert_eq!(clean("").reduce_motion, ReduceMotion::System);
        assert_eq!(
            clean("[motion]\nreduce_motion = \"on\"\n").reduce_motion,
            ReduceMotion::On
        );
        assert_eq!(
            clean("[motion]\nreduce_motion = \"off\"\n").reduce_motion,
            ReduceMotion::Off
        );
        assert_eq!(
            clean("motion = { reduce_motion = \"system\" }\n").reduce_motion,
            ReduceMotion::System
        );
        // The two keys don't override each other: both are read in the same
        // section.
        let both = clean("[motion]\ncursor_motion = \"ease\"\nreduce_motion = \"on\"\n");
        assert_eq!(both.cursor_motion, CursorMotion::Ease);
        assert_eq!(both.reduce_motion, ReduceMotion::On);
    }

    #[test]
    fn unrecognized_reduce_motion_keeps_its_own_key() {
        // The same rule as `cursor_motion`: the key stays at its own value, with a
        // diagnostic beside it — and **only its own** key is affected.
        for (value, found) in [
            ("\"yes\"", "\"yes\""),
            ("\"System\"", "\"System\""),
            ("true", "a boolean"),
        ] {
            let text = format!("[motion]\ncursor_motion = \"snap\"\nreduce_motion = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    cursor_motion: CursorMotion::Snap,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("motion.reduce_motion"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`motion.reduce_motion` must be \"system\", \"on\" or \"off\", \
found {found}; using \"system\""
                )
            );
        }
        // The value that stands in at save time is the **current** setting, not
        // the default.
        let current = Settings {
            reduce_motion: ReduceMotion::Off,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[motion]\nreduce_motion = \"yes\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.reduce_motion, ReduceMotion::Off);
        assert!(parsed.diagnostics[0].message.ends_with("using \"off\""));
        // The section has the wrong type: both keys count as not accepted.
        let parsed = Settings::parse_keeping("motion = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.reduce_motion, ReduceMotion::Off);
    }

    #[test]
    fn reduce_motion_change_is_a_motion_change() {
        // It lands in the **same** difference as `cursor_motion`: both go to the
        // same place, at the same call site (`Changes::motion`).
        let before = clean("");
        let after = clean("[motion]\nreduce_motion = \"on\"\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                terminal: false,
                font: false,
                motion: true,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        assert_eq!(after.changes(&after), Changes::default());
    }

    #[test]
    fn shell_integration_is_read() {
        assert_eq!(clean("").shell_integration, ShellIntegration::Auto);
        assert_eq!(
            clean("[shell]\nintegration = \"auto\"\n").shell_integration,
            ShellIntegration::Auto
        );
        assert_eq!(
            clean("[shell]\nintegration = \"off\"\n").shell_integration,
            ShellIntegration::Off
        );
        assert_eq!(
            clean("shell = { integration = \"off\" }\n").shell_integration,
            ShellIntegration::Off
        );
    }

    #[test]
    fn unrecognized_shell_integration_keeps_its_own_key() {
        // The same rule as `cursor_motion`: the key stays at its own value, with a
        // diagnostic beside it. `osc52`'s "fall to off" exception doesn't pass
        // here.
        for (value, found) in [
            ("\"on\"", "\"on\""),
            ("\"Auto\"", "\"Auto\""),
            ("false", "a boolean"),
        ] {
            let (settings, diagnostic) = rejected(&format!("[shell]\nintegration = {value}\n"));
            assert_eq!(settings, Settings::default(), "{value}");
            assert_eq!(diagnostic.key, Some("shell.integration"), "{value}");
            assert_eq!(diagnostic.line, Some(2), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`shell.integration` must be \"auto\", \"blocks\" or \"off\", \
found {found}; using \"auto\""
                )
            );
        }
        // The value that stands in at save time is the **current** setting, not
        // the default.
        let current = Settings {
            shell_integration: ShellIntegration::Off,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[shell]\nintegration = \"on\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.shell_integration, ShellIntegration::Off);
        assert!(parsed.diagnostics[0].message.ends_with("using \"off\""));
        // The section has the wrong type: the key counts as not accepted too.
        let parsed = Settings::parse_keeping("shell = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.shell_integration, ShellIntegration::Off);
    }

    #[test]
    fn shell_integration_is_not_a_live_change() {
        // The contract's only exception and its test is here: even if the key
        // changes `Changes` stays empty, because the shell is already born and
        // there is nothing to apply. If an arm is ever attached to `Changes` this
        // will go red and `docs/SETTINGS.md`'s "takes effect in the next session"
        // sentence will have to be corrected too.
        let before = clean("");
        let after = clean("[shell]\nintegration = \"off\"\n");
        assert_ne!(before.shell_integration, after.shell_integration);
        assert_eq!(before.changes(&after), Changes::default());
    }

    #[test]
    fn caret_style_is_read_and_bounded() {
        // **The default is today's look:** a user with no file sees the cursor as
        // shipped and `bt-gpu` imports the same constants — had there been
        // two literals the pixel guards would have stayed blind.
        assert_eq!(clean("").caret, CaretStyle::default());
        assert_eq!(
            (
                CaretStyle::default().radius_ratio,
                CaretStyle::default().glow
            ),
            (CURSOR_RADIUS, CURSOR_GLOW)
        );

        let read = clean("[terminal]\ncursor_radius = 0.3\ncursor_glow = 0\n").caret;
        assert_eq!((read.radius_ratio, read.glow), (0.3, 0.0));
        // An integer is valid too: the `cursor_glow = 2` the user will write.
        assert_eq!(clean("[terminal]\ncursor_glow = 2\n").caret.glow, 2.0);
    }

    #[test]
    fn a_rejected_caret_number_keeps_its_own_key() {
        // **No clamping, rejection**: had an out-of-range value been
        // silently pulled to the end, the user would never see they wrote it
        // wrong. The rejected key stays at its own default, **its neighbor is
        // read**.
        for value in ["1.5", "-0.1", "\"big\""] {
            let (settings, diagnostic) = rejected(&format!(
                "[terminal]\ncursor_radius = {value}\ncursor_glow = 2.0\n"
            ));
            assert_eq!(
                settings.caret.radius_ratio, CURSOR_RADIUS,
                "{value} changed its own key"
            );
            assert_eq!(
                settings.caret.glow, 2.0,
                "{value} dropped the neighboring key too"
            );
            assert_eq!(diagnostic.key, Some("terminal.cursor_radius"), "{value}");
        }
    }

    #[test]
    fn the_unfocused_caret_key_is_read_and_diagnosed() {
        assert_eq!(clean("").caret.unfocused, UnfocusedCaret::Hollow);
        assert_eq!(
            clean("[terminal]\ncursor_unfocused = \"solid\"\n")
                .caret
                .unfocused,
            UnfocusedCaret::Solid
        );

        // Case-sensitive, and a value that isn't accepted doesn't change its own
        // key; the expected list must be written **in the diagnostic**, otherwise
        // the user has to look up the right spelling in the file.
        let (settings, diagnostic) = rejected("[terminal]\ncursor_unfocused = \"Solid\"\n");
        assert_eq!(settings.caret.unfocused, UnfocusedCaret::Hollow);
        assert_eq!(diagnostic.key, Some("terminal.cursor_unfocused"));
        assert!(
            diagnostic.message.contains("\"hollow\" or \"solid\""),
            "the diagnostic doesn't list the expected values: {}",
            diagnostic.message
        );
    }

    #[test]
    fn a_rejected_caret_number_names_the_value_the_user_kept() {
        // **The diagnostic text must show the number the user wrote**, not float
        // noise (found in code review): when `CaretStyle` was `f32`, `f64::from(0.10f32)`
        // came to `0.10000000149011612` and the message said
        // "using 0.10000000149011612". The sibling tests (font, theme) check the
        // whole message; this key looked only at `key` and the defect leaked from
        // there.
        let (_, diagnostic) = rejected("[terminal]\ncursor_radius = 1.5\n");
        assert_eq!(
            diagnostic.message,
            "`terminal.cursor_radius` must be a number between 0 and 0.5, \
found 1.5; using 0.1"
        );
        let (_, diagnostic) = rejected("[terminal]\ncursor_glow = 9\n");
        assert_eq!(
            diagnostic.message,
            "`terminal.cursor_glow` must be a number between 0 and 3, found 9; using 1"
        );
    }

    #[test]
    fn a_caret_change_is_its_own_field() {
        // `changes.terminal` today is exactly `terminal() != terminal()` and these
        // two keys **don't enter** `TerminalOptions`; had they shared the field, a
        // radius change would have made the session be rebuilt from scratch.
        let before = clean("");
        let after = clean("[terminal]\ncursor_radius = 0.2\n");
        let changes = before.changes(&after);
        assert!(changes.caret, "the cursor difference wasn't seen");
        assert!(!changes.terminal, "the radius makes the session rebuild");
        assert!(!changes.font && !changes.motion);

        // The reverse direction: when a terminal key changes the cursor field
        // doesn't move.
        let scrolled = clean("[terminal]\nscrollback = 50\n");
        let changes = before.changes(&scrolled);
        assert!(changes.terminal && !changes.caret, "{changes:?}");
    }

    #[test]
    fn line_height_is_read_and_bounded() {
        assert_eq!(
            clean("").font.line_height,
            1.0,
            "the default is the font's own"
        );
        assert_eq!(clean("[font]\nline_height = 1.4\n").font.line_height, 1.4);
        // An integer is a multiplier too: the `line_height = 2` the user will write.
        assert_eq!(clean("[font]\nline_height = 2\n").font.line_height, 2.0);

        // Below 1 the rows tighten and glyphs overflow, down to the floor.
        assert_eq!(clean("[font]\nline_height = 0.5\n").font.line_height, 0.5);
        assert_eq!(clean("[font]\nline_height = 0.75\n").font.line_height, 0.75);

        // **Two-ended, and the two ends have separate reasons.** The lower end
        // bounds the overlap of overflowing glyphs (`MIN_SPACING`). The upper
        // end is a budget: a slot is `cell_w × cell_h` bytes and the atlas is
        // fixed-size, so as the multiplier grows the number of fitting glyphs
        // falls.
        for value in ["0.49", "0", "-1", "2.5", "1e9"] {
            let (settings, diagnostic) = rejected(&format!("[font]\nline_height = {value}\n"));
            assert_eq!(settings, Settings::default(), "{value}");
            assert_eq!(diagnostic.key, Some("font.line_height"), "{value}");
            assert!(
                diagnostic.message.contains("between 0.5 and 2"),
                "{value}: {}",
                diagnostic.message
            );
        }
        // A non-numeric value stays at its own key too.
        let (_, diagnostic) = rejected("[font]\nline_height = \"big\"\n");
        assert!(diagnostic.message.contains("must be a number"));

        // The neighboring key isn't dropped: a rejected multiplier doesn't affect
        // the point size.
        let parsed = Settings::parse("[font]\nline_height = 9\nsize = 18\n").expect("parses");
        assert_eq!(parsed.settings.font.size, 18.0);
        assert_eq!(parsed.settings.font.line_height, 1.0);
    }

    #[test]
    fn letter_spacing_is_read_and_bounded() {
        assert_eq!(
            clean("").font.letter_spacing,
            1.0,
            "the default is the font's own"
        );
        assert_eq!(
            clean("[font]\nletter_spacing = 1.25\n").font.letter_spacing,
            1.25
        );
        // An integer is a multiplier too.
        assert_eq!(
            clean("[font]\nletter_spacing = 2\n").font.letter_spacing,
            2.0
        );
        // Below 1 letters overflow onto the neighbouring column.
        assert_eq!(
            clean("[font]\nletter_spacing = 0.5\n").font.letter_spacing,
            0.5
        );
        assert_eq!(
            clean("[font]\nletter_spacing = 0.75\n").font.letter_spacing,
            0.75
        );
        // Two-ended like the line height: under the floor the overlap is
        // unbounded, above 2 is past the atlas budget.
        for value in ["0.49", "0", "2.1", "nan"] {
            let (settings, diagnostic) = rejected(&format!("[font]\nletter_spacing = {value}\n"));
            assert_eq!(settings, Settings::default(), "{value}");
            assert_eq!(diagnostic.key, Some("font.letter_spacing"), "{value}");
            assert!(
                diagnostic.message.contains("between 0.5 and 2"),
                "{value}: {}",
                diagnostic.message
            );
        }
        let (_, diagnostic) = rejected("[font]\nletter_spacing = \"wide\"\n");
        assert_eq!(diagnostic.key, Some("font.letter_spacing"));
        assert!(diagnostic.message.contains("must be a number"));

        // The neighbouring keys aren't dropped.
        let parsed = Settings::parse("[font]\nletter_spacing = 9\nsize = 18\nline_height = 1.4\n")
            .expect("parses");
        assert_eq!(parsed.settings.font.size, 18.0);
        assert_eq!(parsed.settings.font.line_height, 1.4);
        assert_eq!(parsed.settings.font.letter_spacing, 1.0);

        // The edit writes only its key and keeps the comment and the unknown
        // key around it.
        let text = "[font]\n# mine\nletter_spacing = 1.0\nfuture = 1\n";
        let edited = Settings::with_edit(text, &SettingsEdit::LetterSpacing(1.3)).expect("edits");
        assert!(edited.contains("# mine"), "{edited}");
        assert!(edited.contains("future = 1"), "{edited}");
        assert_eq!(clean(&edited).font.letter_spacing, 1.3);
    }

    #[test]
    fn smoothing_is_off_unless_the_file_turns_it_on() {
        assert!(!clean("").font.smoothing, "off is how text looked before");
        assert!(clean("[font]\nsmoothing = true\n").font.smoothing);
        assert!(!clean("[font]\nsmoothing = false\n").font.smoothing);
        // The neighbouring keys are read as they were.
        let parsed = Settings::parse("[font]\nsmoothing = true\nsize = 18\n").expect("parses");
        assert_eq!(parsed.settings.font.size, 18.0);
        assert!(parsed.settings.font.smoothing);
        // A change of the key is a font change: the shell hands it to the panes.
        let on = clean("[font]\nsmoothing = true\n");
        assert!(clean("").changes(&on).font);
        assert!(!clean("").changes(&clean("")).font);
    }

    #[test]
    fn smoothing_that_is_not_a_boolean_is_named_and_keeps_the_given_value() {
        for text in [
            "[font]\nsmoothing = \"on\"\n",
            "[font]\nsmoothing = 1\n",
            "[font]\nsmoothing = 0.5\n",
        ] {
            let (settings, diagnostic) = rejected(text);
            assert!(!settings.font.smoothing, "{text}");
            assert_eq!(diagnostic.key, Some("font.smoothing"), "{text}");
            assert!(
                diagnostic.message.contains("must be true or false"),
                "{text}: {}",
                diagnostic.message
            );
        }
        // What the user had stays when the file turns bad: the window must not
        // thin its text for a typo.
        let current = Settings {
            font: FontOptions {
                smoothing: true,
                ..FontOptions::default()
            },
            ..Settings::default()
        };
        let parsed =
            Settings::parse_keeping("[font]\nsmoothing = \"x\"\n", &current).expect("parses");
        assert!(parsed.settings.font.smoothing);
        assert_eq!(parsed.diagnostics.len(), 1);
    }

    #[test]
    fn smoothing_is_written_in_place_and_the_rest_of_the_file_stays() {
        let text = "[font]\n# mine\nsmoothing = false\nfuture = 1\n";
        let on = Settings::with_edit(text, &SettingsEdit::FontSmoothing(true)).expect("edits");
        assert!(on.contains("# mine"), "{on}");
        assert!(on.contains("future = 1"), "{on}");
        assert!(clean(&on).font.smoothing);
        let off = Settings::with_edit(&on, &SettingsEdit::FontSmoothing(false)).expect("edits");
        assert!(!clean(&off).font.smoothing);
        assert_eq!(off, text, "the round trip gives the file back");
        // A file that does not name the key gets the line under `[font]`.
        let bare = Settings::with_edit("[font]\nsize = 14\n", &SettingsEdit::FontSmoothing(true))
            .expect("edits");
        assert!(clean(&bare).font.smoothing);
        assert_eq!(clean(&bare).font.size, 14.0);
        // And a file with no `[font]` table at all gets one.
        let none = Settings::with_edit("", &SettingsEdit::FontSmoothing(true)).expect("edits");
        assert!(clean(&none).font.smoothing);
    }

    #[test]
    fn the_retired_prompt_key_is_kept_but_not_read() {
        // **`shell.prompt` is retired.** A separate key produced two
        // prompts on screen (the user's in the grid, the dock's below) and the
        // caret jumped between the two; the choice moved to `integration`'s third
        // value.
        //
        // Retirement is the third state of the rule "an unknown key is preserved,
        // a key is not deleted": the line stays in the file, never interferes with
        // behavior, but **isn't silent either**. Had it been silent the user would
        // think the line they wrote does something.
        for text in [
            "[shell]\nprompt = \"shell\"\n",
            "[shell]\nprompt = \"terminal\"\n",
            // Because its value is never read, an unrecognized value falls the same
            // way: there is no longer such a thing as "not accepted", the key
            // itself doesn't exist.
            "[shell]\nprompt = false\n",
            "shell = { prompt = \"shell\" }\n",
        ] {
            let parsed = Settings::parse(text).expect("parses");
            assert_eq!(parsed.settings, Settings::default(), "{text:?}");
            assert_eq!(parsed.diagnostics.len(), 1, "{text:?}");
            assert_eq!(
                parsed.diagnostics[0].message,
                "`shell.prompt` is no longer read; use `shell.integration = \"blocks\"` \
                 to keep your own prompt",
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_retired_key_leaves_integration_alone() {
        // Two keys in the same section: the retired one's presence mustn't drop the
        // other.
        let parsed = Settings::parse("[shell]\nprompt = \"zsh\"\nintegration = \"blocks\"\n")
            .expect("parses");
        assert_eq!(parsed.settings.shell_integration, ShellIntegration::Blocks);
        assert_eq!(parsed.diagnostics.len(), 1);
    }

    #[test]
    fn integration_has_three_rungs() {
        assert_eq!(clean("").shell_integration, ShellIntegration::Auto);
        for (value, expected) in [
            ("auto", ShellIntegration::Auto),
            ("blocks", ShellIntegration::Blocks),
            ("off", ShellIntegration::Off),
        ] {
            assert_eq!(
                clean(&format!("[shell]\nintegration = \"{value}\"\n")).shell_integration,
                expected,
                "{value}"
            );
        }
        // Two derived questions and **separate** answers: `blocks` installs the
        // wrapper (for blocks and marks) but doesn't want the dock. Deriving one
        // from the other would bring back the two-prompt bug.
        assert!(ShellIntegration::Auto.installs_wrapper());
        assert!(ShellIntegration::Blocks.installs_wrapper());
        assert!(!ShellIntegration::Off.installs_wrapper());
        assert!(ShellIntegration::Auto.wants_dock());
        assert!(!ShellIntegration::Blocks.wants_dock());
        assert!(!ShellIntegration::Off.wants_dock());
    }

    #[test]
    fn unusable_file_closes_osc52_the_remote_integration_and_the_saved_history_only() {
        assert_eq!(
            Settings::for_unusable_file(),
            Settings {
                osc52: Osc52::Off,
                remote_integration: RemoteIntegration::Off,
                restore_windows: RestoreWindows::Layout,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn restore_windows_is_read_and_a_rejected_value_is_layout() {
        assert_eq!(clean("").restore_windows, RestoreWindows::All);
        for (value, expected) in [
            ("all", RestoreWindows::All),
            ("layout", RestoreWindows::Layout),
            ("off", RestoreWindows::Off),
        ] {
            let text = format!("[terminal]\nrestore_windows = \"{value}\"\n");
            assert_eq!(clean(&text).restore_windows, expected, "{value}");
        }
        let (settings, diagnostic) =
            rejected("[terminal]\nscrollback = 42\nrestore_windows = \"none\"\n");
        assert_eq!(
            settings,
            Settings {
                scrollback: 42,
                restore_windows: RestoreWindows::Layout,
                ..Settings::default()
            }
        );
        assert_eq!(diagnostic.key, Some("terminal.restore_windows"));
        assert_eq!(
            diagnostic.message,
            "`terminal.restore_windows` must be \"all\", \"layout\" or \"off\", \
             found \"none\"; using \"layout\""
        );
        // A mistyped value is "layout" whatever the current value, also for a
        // broken section (`osc52`'s precedent): the windows come back, no
        // scrollback is written.
        for restore_windows in [RestoreWindows::All, RestoreWindows::Off] {
            let current = Settings {
                restore_windows,
                ..Settings::default()
            };
            for text in [
                "[terminal]\nrestore_windows = \"Off\"\n",
                "[terminal]\nrestore_windows = 3\n",
                "terminal = 5\n",
            ] {
                let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
                assert_eq!(
                    parsed.settings.restore_windows,
                    RestoreWindows::Layout,
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn restore_windows_write_keeps_comments_and_unknown_keys() {
        let text = "[terminal]\nrestore_windows = \"all\" # keep\nask_twice = true\n";
        let written = Settings::with_edit(text, &SettingsEdit::RestoreWindows(RestoreWindows::Off))
            .expect("editable text");
        assert!(
            written.contains("restore_windows = \"off\" # keep"),
            "{written}"
        );
        assert!(written.contains("ask_twice = true"), "{written}");
        assert_eq!(clean(&written).restore_windows, RestoreWindows::Off);
    }

    #[test]
    fn keep_running_is_read_and_defaults_to_crash() {
        // Not in the file: the programs outlive a crash, not a quit.
        assert_eq!(clean("").keep_running, KeepRunning::Crash);
        for (value, expected) in [
            ("update", KeepRunning::Update),
            ("crash", KeepRunning::Crash),
            ("quit", KeepRunning::Quit),
        ] {
            let text = format!("[terminal]\nkeep_running = \"{value}\"\n");
            assert_eq!(clean(&text).keep_running, expected, "{value}");
        }
        // An unusable file is the default too, never `quit`: its effect is
        // the invisible one.
        assert_eq!(
            Settings::for_unusable_file().keep_running,
            KeepRunning::Crash
        );
    }

    #[test]
    fn unrecognized_keep_running_keeps_its_own_key() {
        for (value, found) in [("\"Quit\"", "\"Quit\""), ("true", "a boolean")] {
            let text = format!("[terminal]\nscrollback = 42\nkeep_running = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    scrollback: 42,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("terminal.keep_running"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`terminal.keep_running` must be \"update\", \"crash\" or \"quit\", \
                     found {found}; using \"crash\""
                )
            );
        }
        // At save time the current value stands in — an ordinary key, not one
        // of the safe-side exceptions; also when the section has the wrong type.
        let current = Settings {
            keep_running: KeepRunning::Quit,
            ..Settings::default()
        };
        for text in ["[terminal]\nkeep_running = \"always\"\n", "terminal = 5\n"] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.keep_running, KeepRunning::Quit, "{text}");
        }
    }

    #[test]
    fn claude_integration_is_on_until_the_file_turns_it_off() {
        assert!(Settings::default().agents_claude_integration);
        assert!(clean("").agents_claude_integration);
        assert!(clean("[agents]\nclaude_integration = true\n").agents_claude_integration);
        assert!(!clean("[agents]\nclaude_integration = false\n").agents_claude_integration);
        // A value that is not a boolean is named and keeps the one given (the default: on).
        for text in [
            "[agents]\nclaude_integration = \"on\"\n",
            "[agents]\nclaude_integration = 1\n",
        ] {
            let (settings, diagnostic) = rejected(text);
            assert!(settings.agents_claude_integration, "{text}");
            assert_eq!(diagnostic.key, Some("agents.claude_integration"), "{text}");
        }
        let current = Settings {
            agents_claude_integration: false,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[agents]\nclaude_integration = \"x\"\n", &current)
            .expect("parses");
        assert!(
            !parsed.settings.agents_claude_integration,
            "the one given is kept"
        );
        // The section is not one: nothing is turned back on.
        let parsed = Settings::parse_keeping("agents = 3\n", &current).expect("parses");
        assert!(!parsed.settings.agents_claude_integration);
        // Unknown keys of the section are ignored like everywhere else.
        assert!(clean("[agents]\nfuture = 1\n").agents_claude_integration);
    }

    #[test]
    fn claude_skill_is_off_until_the_file_turns_it_on_and_is_its_own_key() {
        assert!(!Settings::default().agents_claude_skill);
        assert!(!clean("").agents_claude_skill);
        assert!(clean("[agents]\nclaude_skill = true\n").agents_claude_skill);
        assert!(!clean("[agents]\nclaude_skill = false\n").agents_claude_skill);
        // The two keys do not move each other.
        let both = clean("[agents]\nclaude_integration = false\nclaude_skill = true\n");
        assert!(!both.agents_claude_integration);
        assert!(both.agents_claude_skill);
        let only = clean("[agents]\nclaude_skill = true\n");
        assert!(only.agents_claude_integration, "its default stays");
        // A value that is not a boolean is named and keeps the one given (the default: off).
        for text in [
            "[agents]\nclaude_skill = \"on\"\n",
            "[agents]\nclaude_skill = 1\n",
        ] {
            let (settings, diagnostic) = rejected(text);
            assert!(!settings.agents_claude_skill, "{text}");
            assert_eq!(diagnostic.key, Some("agents.claude_skill"), "{text}");
        }
        let current = Settings {
            agents_claude_skill: true,
            ..Settings::default()
        };
        let parsed =
            Settings::parse_keeping("[agents]\nclaude_skill = \"x\"\n", &current).expect("parses");
        assert!(parsed.settings.agents_claude_skill, "the one given is kept");
        // The section is not one: nothing is turned back off.
        let parsed = Settings::parse_keeping("agents = 3\n", &current).expect("parses");
        assert!(parsed.settings.agents_claude_skill);
        // Written in place, the rest of the file as it was.
        let text = "[agents]\n# mine\nclaude_skill = false\nclaude_integration = false\n";
        let on = Settings::with_edit(text, &SettingsEdit::AgentsClaudeSkill(true)).expect("edits");
        assert_eq!(
            on,
            "[agents]\n# mine\nclaude_skill = true\nclaude_integration = false\n"
        );
        assert!(clean(&on).agents_claude_skill);
        let added = Settings::with_edit(
            "[font]\nsize = 15\n",
            &SettingsEdit::AgentsClaudeSkill(true),
        )
        .expect("edits");
        assert!(added.starts_with("[font]\nsize = 15\n"), "{added}");
        assert!(clean(&added).agents_claude_skill);
    }

    #[test]
    fn feedback_is_on_until_the_file_turns_a_key_off_and_each_key_is_its_own() {
        let all = Settings::default();
        assert!(all.feedback_haptics && all.feedback_sounds && all.feedback_apps);
        let none = clean("");
        assert!(none.feedback_haptics && none.feedback_sounds && none.feedback_apps);
        let haptics = clean("[feedback]\nhaptics = false\n");
        assert!(!haptics.feedback_haptics && haptics.feedback_sounds && haptics.feedback_apps);
        let sounds = clean("[feedback]\nsounds = false\n");
        assert!(sounds.feedback_haptics && !sounds.feedback_sounds && sounds.feedback_apps);
        let apps = clean("[feedback]\napps = false\n");
        assert!(apps.feedback_haptics && apps.feedback_sounds && !apps.feedback_apps);
        // A value that is not a boolean is named and keeps the one given (the default: on).
        for (text, key) in [
            ("[feedback]\nhaptics = \"off\"\n", "feedback.haptics"),
            ("[feedback]\nsounds = 0\n", "feedback.sounds"),
            ("[feedback]\napps = []\n", "feedback.apps"),
        ] {
            let (settings, diagnostic) = rejected(text);
            assert_eq!(settings, Settings::default(), "{text}");
            assert_eq!(diagnostic.key, Some(key), "{text}");
        }
        let current = Settings {
            feedback_haptics: false,
            feedback_sounds: false,
            feedback_apps: false,
            ..Settings::default()
        };
        let parsed =
            Settings::parse_keeping("[feedback]\nsounds = \"x\"\n", &current).expect("parses");
        assert!(!parsed.settings.feedback_sounds, "the one given is kept");
        // The section is not one: what was given is kept, nothing is turned back on.
        let parsed = Settings::parse_keeping("feedback = 3\n", &current).expect("parses");
        assert!(
            !parsed.settings.feedback_haptics
                && !parsed.settings.feedback_sounds
                && !parsed.settings.feedback_apps
        );
        // Written in place, the rest of the file as it was.
        let text = "[feedback]\n# mine\nhaptics = true\nfuture = 1\n";
        let off = Settings::with_edit(text, &SettingsEdit::FeedbackHaptics(false)).expect("edits");
        assert_eq!(off, "[feedback]\n# mine\nhaptics = false\nfuture = 1\n");
        assert!(!clean(&off).feedback_haptics);
        for (edit, key) in [
            (SettingsEdit::FeedbackSounds(false), "sounds"),
            (SettingsEdit::FeedbackApps(false), "apps"),
        ] {
            let added = Settings::with_edit("[font]\nsize = 15\n", &edit).expect("edits");
            assert!(added.starts_with("[font]\nsize = 15\n"), "{added}");
            assert!(added.contains(&format!("{key} = false")), "{added}");
        }
    }

    #[test]
    fn a_change_of_feedback_is_a_change_of_feedback_and_nothing_else() {
        let before = clean("");
        for text in [
            "[feedback]\nhaptics = false\n",
            "[feedback]\nsounds = false\n",
            "[feedback]\napps = false\n",
        ] {
            let changes = before.changes(&clean(text));
            assert_eq!(
                changes,
                Changes {
                    feedback: true,
                    ..Changes::default()
                },
                "{text}"
            );
        }
        assert!(
            !before
                .changes(&clean("[feedback]\nhaptics = true\n"))
                .feedback
        );
    }

    #[test]
    fn claude_integration_is_written_in_place_and_the_rest_of_the_file_stays() {
        let text = "[agents]\n# mine\nclaude_integration = false\nfuture = 1\n";
        let on =
            Settings::with_edit(text, &SettingsEdit::AgentsClaudeIntegration(true)).expect("edits");
        assert_eq!(
            on,
            "[agents]\n# mine\nclaude_integration = true\nfuture = 1\n"
        );
        assert!(clean(&on).agents_claude_integration);
        let off =
            Settings::with_edit(&on, &SettingsEdit::AgentsClaudeIntegration(false)).expect("edits");
        assert!(!clean(&off).agents_claude_integration);
        // From a file that has no such section, one is added and nothing else moves.
        let added = Settings::with_edit(
            "[font]\nsize = 15\n",
            &SettingsEdit::AgentsClaudeIntegration(true),
        )
        .expect("edits");
        assert!(added.starts_with("[font]\nsize = 15\n"), "{added}");
        assert!(clean(&added).agents_claude_integration);
        assert_eq!(clean(&added).font.size, 15.0);
    }

    #[test]
    fn claude_integration_changes_what_a_row_says_and_nothing_else() {
        let off = clean("[agents]\nclaude_integration = false\n");
        let on = clean("");
        assert_eq!(
            off.changes(&on),
            Changes {
                tab_details: true,
                ..Changes::default()
            }
        );
        assert_eq!(off.changes(&off), Changes::default());
    }

    #[test]
    fn commands_level_is_read_defaults_to_own_and_never_widens_on_a_bad_value() {
        assert_eq!(clean("").commands_level, CommandLevel::Own);
        for (value, expected) in [
            ("off", CommandLevel::Off),
            ("own", CommandLevel::Own),
            ("screen", CommandLevel::Screen),
            ("full", CommandLevel::Full),
        ] {
            let text = format!("[commands]\nlevel = \"{value}\"\n");
            assert_eq!(clean(&text).commands_level, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // A value that is not accepted is `own`, whatever the settings it replaces held.
        let current = Settings {
            commands_level: CommandLevel::Full,
            ..Settings::default()
        };
        for text in [
            "[commands]\nlevel = \"all\"\n",
            "[commands]\nlevel = 3\n",
            "commands = 5\n",
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("a file");
            assert_eq!(parsed.settings.commands_level, CommandLevel::Own, "{text}");
        }
        let parsed =
            Settings::parse_keeping("[commands]\nlevel = \"all\"\n", &current).expect("a file");
        assert_eq!(parsed.diagnostics[0].key, Some("commands.level"));
        // And it is written in place like any other key.
        let written = Settings::with_edit(
            "[commands]\nlevel = \"own\" # keep\n",
            &SettingsEdit::CommandLevel(CommandLevel::Off),
        )
        .expect("a write");
        assert!(written.contains("level = \"off\" # keep"), "{written}");
    }

    #[test]
    fn a_server_keeps_profiles_unless_the_first_entry_that_writes_the_key_says_not() {
        let text = r#"
[remote]
hosts = [
  { host = "shared", profiles = false },
  { host = "prod-*", mark = "production" },
  { host = "prod-ok", profiles = true },
  { host = "prod-*", profiles = false },
  { host = "ada@box", profiles = false },
  { host = "*.lan", mark = "staging", profiles = false },
]
"#;
        let settings = clean(text);
        // No entry, no entry that writes the key: kept (the default is on).
        assert!(Settings::default().profiles_for("anything"));
        assert!(settings.profiles_for("elsewhere"));
        // The host as typed: an alias, `user@host`, and the host after any `user@`.
        assert!(!settings.profiles_for("shared"));
        assert!(!settings.profiles_for("ada@shared"));
        // The first entry that writes `profiles` decides, not the first that matches.
        assert!(settings.profiles_for("prod-ok"));
        assert!(!settings.profiles_for("prod-db"));
        // A pattern with `@` matches the whole name, one without it the host after the user.
        assert!(!settings.profiles_for("ada@box"));
        assert!(settings.profiles_for("bob@box"));
        assert!(!settings.profiles_for("nas.lan"));
        assert!(!settings.profiles_for("ada@nas.lan"));
        // The entry that carries only the key has no mark; the others keep theirs.
        assert_eq!(host_mark(&settings.remote_hosts, "shared"), HostMark::None);
        assert_eq!(
            host_mark(&settings.remote_hosts, "prod-web"),
            HostMark::Production
        );
        // The array of tables says the same.
        let tables = clean("[[remote.hosts]]\nhost = \"rasp\"\nprofiles = false\n");
        assert!(!tables.profiles_for("rasp"));
        // A value that is not a boolean rejects the list, as a bad `integration` does.
        for bad in ["\"no\"", "0", "[]"] {
            let text = format!("[remote]\nhosts = [{{ host = \"a\", profiles = {bad} }}]\n");
            let parsed = Settings::parse_keeping(&text, &Settings::default()).expect("a file");
            assert!(parsed.settings.remote_hosts.is_empty(), "{bad}");
            assert!(parsed.diagnostics[0].message.contains("profiles"), "{bad}");
        }
    }

    #[test]
    fn a_server_has_the_level_its_first_entry_that_writes_one_says_and_own_otherwise() {
        let text = r#"
[remote]
hosts = [
  { host = "rasp", commands = "screen" },
  { host = "prod-*", mark = "production" },
  { host = "prod-db", commands = "full" },
  { host = "prod-*", commands = "off" },
  { host = "lab-*", commands = "full" },
  { host = "*.lan", mark = "staging", commands = "screen" },
]
"#;
        let parsed = Settings::parse_keeping(text, &Settings::default()).expect("a file");
        let settings = parsed.settings.clone();
        assert_eq!(settings.commands_for("rasp"), CommandLevel::Screen);
        assert_eq!(settings.commands_for("ada@rasp"), CommandLevel::Screen);
        // The first entry that writes `commands` decides, not the first that matches.
        assert_eq!(settings.commands_for("prod-db"), CommandLevel::Full);
        assert_eq!(settings.commands_for("prod-web"), CommandLevel::Off);
        assert_eq!(settings.commands_for("box.lan"), CommandLevel::Screen);
        assert_eq!(settings.commands_for("elsewhere"), CommandLevel::Own);
        // The entry that carries only a level has no mark; the others keep theirs.
        assert_eq!(host_mark(&settings.remote_hosts, "rasp"), HostMark::None);
        assert_eq!(
            host_mark(&settings.remote_hosts, "prod-web"),
            HostMark::Production
        );
        // `full` is for a name: on a pattern it is `own`, and the file is told.
        assert_eq!(settings.commands_for("lab-1"), CommandLevel::Own);
        assert_eq!(parsed.diagnostics.len(), 1, "{:?}", parsed.diagnostics);
        assert_eq!(parsed.diagnostics[0].key, Some("remote.hosts"));
        assert!(parsed.diagnostics[0].message.contains("lab-*"));
        // A level that is not one rejects the list, as a mark that is not one does.
        let parsed = Settings::parse_keeping(
            "[remote]\nhosts = [{ host = \"a\", commands = \"most\" }]\n",
            &Settings::default(),
        )
        .expect("a file");
        assert!(parsed.settings.remote_hosts.is_empty());
        assert!(parsed.diagnostics[0].message.contains("commands \"most\""));
        // The level of this Mac is not a server's: the server's is `own` until its entry says.
        let mac = clean("[commands]\nlevel = \"full\"\n");
        assert_eq!(mac.commands_for("rasp"), CommandLevel::Own);
    }

    #[test]
    fn keep_running_change_reaches_no_session() {
        // Read when quitting, applied by the platform shell from the old and
        // the new value: nothing goes to the sessions, the font or the cursor.
        let before = clean("");
        let after = clean("[terminal]\nkeep_running = \"quit\"\n");
        assert_eq!(before.terminal(), after.terminal());
        assert_eq!(before.changes(&after), Changes::default());
    }

    #[test]
    fn keep_running_write_keeps_comments_and_unknown_keys() {
        let text = "[terminal]\nkeep_running = \"crash\" # keep\nask_twice = true\n";
        let written = Settings::with_edit(text, &SettingsEdit::KeepRunning(KeepRunning::Quit))
            .expect("editable text");
        assert!(
            written.contains("keep_running = \"quit\" # keep"),
            "{written}"
        );
        assert!(written.contains("ask_twice = true"), "{written}");
        assert_eq!(clean(&written).keep_running, KeepRunning::Quit);
        // A file without the key gets it in its section, the rest untouched.
        let written = Settings::with_edit(
            "[terminal]\nscrollback = 5\n",
            &SettingsEdit::KeepRunning(KeepRunning::Update),
        )
        .expect("editable text");
        assert_eq!(clean(&written).keep_running, KeepRunning::Update);
        assert_eq!(clean(&written).scrollback, 5);
    }

    #[test]
    fn scrollbar_is_read_and_defaults_to_the_system() {
        // Not in the file: the system's preference decides.
        assert_eq!(clean("").scrollbar, Scrollbar::System);
        for (value, expected) in [
            ("system", Scrollbar::System),
            ("auto", Scrollbar::Auto),
            ("always", Scrollbar::Always),
            ("never", Scrollbar::Never),
        ] {
            let text = format!("[terminal]\nscrollbar = \"{value}\"\n");
            assert_eq!(clean(&text).scrollbar, expected, "{value}");
        }
        assert_eq!(Settings::for_unusable_file().scrollbar, Scrollbar::System);
    }

    #[test]
    fn unrecognized_scrollbar_keeps_its_own_key() {
        for (value, found) in [("\"Always\"", "\"Always\""), ("true", "a boolean")] {
            let text = format!("[terminal]\nscrollback = 42\nscrollbar = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    scrollback: 42,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("terminal.scrollbar"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`terminal.scrollbar` must be \"system\", \"auto\", \"always\" or \"never\", \
                     found {found}; using \"system\""
                )
            );
        }
        // At save time the current value stands in; also when the section has
        // the wrong type.
        let current = Settings {
            scrollbar: Scrollbar::Never,
            ..Settings::default()
        };
        for text in ["[terminal]\nscrollbar = \"hidden\"\n", "terminal = 5\n"] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.scrollbar, Scrollbar::Never, "{text}");
        }
    }

    #[test]
    fn scrollbar_change_is_its_own_change() {
        // Resolved and applied by the platform shell: nothing goes to the
        // sessions, the font or the cursor, and the field says so alone.
        let before = clean("");
        let after = clean("[terminal]\nscrollbar = \"always\"\n");
        assert_eq!(before.terminal(), after.terminal());
        assert_eq!(
            before.changes(&after),
            Changes {
                scrollbar: true,
                ..Changes::default()
            }
        );
    }

    #[test]
    fn scrollbar_write_keeps_comments_and_unknown_keys() {
        let text = "[terminal]\nscrollbar = \"system\" # keep\nask_twice = true\n";
        let written = Settings::with_edit(text, &SettingsEdit::Scrollbar(Scrollbar::Always))
            .expect("editable text");
        assert!(
            written.contains("scrollbar = \"always\" # keep"),
            "{written}"
        );
        assert!(written.contains("ask_twice = true"), "{written}");
        assert_eq!(clean(&written).scrollbar, Scrollbar::Always);
        // A file without the key gets it in its section, the rest untouched.
        let written = Settings::with_edit(
            "[terminal]\nscrollback = 5\n",
            &SettingsEdit::Scrollbar(Scrollbar::Never),
        )
        .expect("editable text");
        assert_eq!(clean(&written).scrollbar, Scrollbar::Never);
        assert_eq!(clean(&written).scrollback, 5);
    }

    #[test]
    fn content_edge_is_read_and_defaults_to_the_fade() {
        assert_eq!(clean("").content_edge, ContentEdge::Fade);
        for (value, expected) in [
            ("fade", ContentEdge::Fade),
            ("line", ContentEdge::Line),
            ("cut", ContentEdge::Cut),
        ] {
            let text = format!("[appearance]\ncontent_edge = \"{value}\"\n");
            assert_eq!(clean(&text).content_edge, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // An unusable file guesses visibly, not in the safe direction: the
        // default, like every ordinary key.
        assert_eq!(
            Settings::for_unusable_file().content_edge,
            ContentEdge::Fade
        );
    }

    #[test]
    fn split_style_is_read_and_defaults_to_cards() {
        assert_eq!(clean("").split_style, SplitStyle::Cards);
        for (value, expected) in [("cards", SplitStyle::Cards), ("lines", SplitStyle::Lines)] {
            let text = format!("[appearance]\nsplit_style = \"{value}\"\n");
            assert_eq!(clean(&text).split_style, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // A change is its own: only the split tabs are laid out again.
        let lines = clean("[appearance]\nsplit_style = \"lines\"\n");
        assert!(clean("").changes(&lines).split_style);
        assert!(!clean("").changes(&clean("")).split_style);
    }

    #[test]
    fn tab_details_is_read_and_defaults_to_smart() {
        assert_eq!(clean("").tab_details, TabDetails::Smart);
        for (value, expected) in [
            ("off", TabDetails::Off),
            ("smart", TabDetails::Smart),
            ("always", TabDetails::Always),
        ] {
            let text = format!("[appearance]\ntab_details = \"{value}\"\n");
            assert_eq!(clean(&text).tab_details, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // Smart in Activity only, always everywhere, off nowhere.
        assert!(!TabDetails::Smart.shown(false) && TabDetails::Smart.shown(true));
        assert!(TabDetails::Always.shown(false) && !TabDetails::Off.shown(true));
        // A change is its own; the edit writes the one line.
        let always = clean("[appearance]\ntab_details = \"always\"\n");
        assert!(clean("").changes(&always).tab_details);
        let written = Settings::with_edit("", &SettingsEdit::TabDetails(TabDetails::Off))
            .expect("writable text");
        assert_eq!(written, "[appearance]\ntab_details = \"off\"\n");
    }

    #[test]
    fn minimized_panes_is_read_and_defaults_to_the_strip() {
        assert_eq!(clean("").minimized_panes, MinimizedPanes::Strip);
        for (value, expected) in [
            ("strip", MinimizedPanes::Strip),
            ("top_right", MinimizedPanes::TopRight),
        ] {
            let text = format!("[appearance]\nminimized_panes = \"{value}\"\n");
            assert_eq!(clean(&text).minimized_panes, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // A value nobody knows is the default, with a word about it.
        let (odd, why) = rejected("[appearance]\nminimized_panes = \"bottom\"\n");
        assert_eq!(odd.minimized_panes, MinimizedPanes::Strip);
        assert_eq!(why.key, Some("appearance.minimized_panes"));
        // A change is its own, so every open tab is laid out again; the edit writes the one line.
        let corner = clean("[appearance]\nminimized_panes = \"top_right\"\n");
        assert!(clean("").changes(&corner).minimized_panes);
        assert!(!clean("").changes(&clean("")).minimized_panes);
        let written =
            Settings::with_edit("", &SettingsEdit::MinimizedPanes(MinimizedPanes::TopRight))
                .expect("writable text");
        assert_eq!(written, "[appearance]\nminimized_panes = \"top_right\"\n");
    }

    #[test]
    fn tab_position_is_read_and_defaults_to_top() {
        assert_eq!(clean("").tab_position, TabPosition::Top);
        for (value, expected) in [("top", TabPosition::Top), ("side", TabPosition::Side)] {
            let text = format!("[appearance]\ntab_position = \"{value}\"\n");
            assert_eq!(clean(&text).tab_position, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // A change is its own: only the window's layout moves.
        let side = clean("[appearance]\ntab_position = \"side\"\n");
        let changes = clean("").changes(&side);
        assert!(changes.tab_position);
        assert!(!changes.split_style && !changes.tab_icons);
        assert!(!clean("").changes(&clean("")).tab_position);
        // An ordinary key: at launch a value that isn't accepted is the default
        // and only this key is named; at save time the value in effect stands in.
        let (settings, diagnostic) = rejected("[appearance]\ntab_position = \"left\"\n");
        assert_eq!(settings.tab_position, TabPosition::Top);
        assert_eq!(diagnostic.key, Some("appearance.tab_position"));
        let current = Settings {
            tab_position: TabPosition::Side,
            ..Settings::default()
        };
        for text in [
            "[appearance]\ntab_position = 1\n",
            "[appearance]\ntab_position = \"left\"\n",
            "appearance = 5\n",
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.tab_position, TabPosition::Side, "{text}");
        }
    }

    #[test]
    fn how_a_tab_says_it_runs_is_read() {
        assert_eq!(clean("").tab_running, TabRunning::Tail);
        for (value, expected) in [
            ("tail", TabRunning::Tail),
            ("tail_ring", TabRunning::TailRing),
            ("breathe", TabRunning::Breathe),
        ] {
            let text = format!("[appearance]\ntab_running = \"{value}\"\n");
            assert_eq!(clean(&text).tab_running, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        let new = Settings {
            tab_running: TabRunning::Breathe,
            ..Settings::default()
        };
        assert!(
            Settings::default().changes(&new).tab_icons,
            "the bars draw again"
        );
    }

    #[test]
    fn tab_icons_and_their_colors_are_read() {
        assert!(clean("").tab_icons, "icons are on by default");
        assert_eq!(clean("").tab_icon_colors, IconColors::Theme);
        for value in [true, false] {
            let text = format!("[appearance]\ntab_icons = {value}\n");
            assert_eq!(clean(&text).tab_icons, value, "{value}");
        }
        for (value, expected) in [("theme", IconColors::Theme), ("brand", IconColors::Brand)] {
            let text = format!("[appearance]\ntab_icon_colors = \"{value}\"\n");
            assert_eq!(clean(&text).tab_icon_colors, expected, "{value}");
            assert_eq!(expected.name(), value);
        }
        // A change of either is the one field the shell redraws its bars for.
        let tile = clean("[appearance]\ntab_icons = false\n");
        let brand = clean("[appearance]\ntab_icon_colors = \"brand\"\n");
        assert!(clean("").changes(&tile).tab_icons);
        assert!(clean("").changes(&brand).tab_icons);
        assert!(!clean("").changes(&clean("")).tab_icons);
        assert!(!clean("").changes(&tile).split_style);
    }

    #[test]
    fn unrecognized_tab_icons_keep_their_own_key() {
        // At launch an ordinary key falls to its default, and only that key is named.
        let (settings, diagnostic) = rejected("[appearance]\ntab_icons = \"tile\"\n");
        assert!(settings.tab_icons);
        assert_eq!(diagnostic.key, Some("appearance.tab_icons"));
        let (settings, diagnostic) = rejected("[appearance]\ntab_icon_colors = 1\n");
        assert_eq!(settings.tab_icon_colors, IconColors::Theme);
        assert_eq!(diagnostic.key, Some("appearance.tab_icon_colors"));
        // At save time the value in effect stands in; also when the section has the wrong type.
        let current = Settings {
            tab_icons: false,
            tab_icon_colors: IconColors::Brand,
            ..Settings::default()
        };
        for text in [
            "[appearance]\ntab_icons = \"tile\"\ntab_icon_colors = 1\n",
            "appearance = 5\n",
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert!(!parsed.settings.tab_icons, "{text}");
            assert_eq!(parsed.settings.tab_icon_colors, IconColors::Brand, "{text}");
        }
    }

    #[test]
    fn unrecognized_content_edge_keeps_its_own_key() {
        for (value, found) in [("\"Cut\"", "\"Cut\""), ("1", "an integer")] {
            let text = format!("[appearance]\ntheme = \"ink\"\ncontent_edge = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    theme: "ink".to_owned(),
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("appearance.content_edge"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`appearance.content_edge` must be \"fade\", \"line\" or \"cut\", \
                     found {found}; using \"fade\""
                )
            );
        }
        // At save time the current value stands in; also when the section has
        // the wrong type.
        let current = Settings {
            content_edge: ContentEdge::Cut,
            ..Settings::default()
        };
        for text in [
            "[appearance]\ncontent_edge = \"soft\"\n",
            "appearance = 5\n",
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.content_edge, ContentEdge::Cut, "{text}");
        }
    }

    #[test]
    fn content_edge_change_is_its_own_change() {
        // Applied by the platform shell to the windows: nothing goes to the
        // sessions, the font or the cursor, and the field says so alone.
        let before = clean("");
        let after = clean("[appearance]\ncontent_edge = \"cut\"\n");
        assert_eq!(before.terminal(), after.terminal());
        assert_eq!(
            before.changes(&after),
            Changes {
                content_edge: true,
                ..Changes::default()
            }
        );
    }

    #[test]
    fn content_edge_write_keeps_comments_and_unknown_keys() {
        let text = "[appearance]\ncontent_edge = \"fade\" # keep\nglass = true\n";
        let written = Settings::with_edit(text, &SettingsEdit::ContentEdge(ContentEdge::Line))
            .expect("editable text");
        assert!(
            written.contains("content_edge = \"line\" # keep"),
            "{written}"
        );
        assert!(written.contains("glass = true"), "{written}");
        assert_eq!(clean(&written).content_edge, ContentEdge::Line);
        // A file without the key gets it in its section, the rest untouched.
        let written = Settings::with_edit(
            "[appearance]\ndark_theme = \"ink\"\n",
            &SettingsEdit::ContentEdge(ContentEdge::Cut),
        )
        .expect("editable text");
        assert_eq!(clean(&written).content_edge, ContentEdge::Cut);
        assert_eq!(clean(&written).dark_theme, "ink");
        assert_eq!(
            SettingsEdit::ContentEdge(ContentEdge::Cut).path(),
            "appearance.content_edge"
        );
    }

    #[test]
    fn tab_position_write_keeps_comments_and_unknown_keys() {
        let text = "[appearance]\ntab_position = \"top\" # keep\nglass = true\n";
        let written = Settings::with_edit(text, &SettingsEdit::TabPosition(TabPosition::Side))
            .expect("editable text");
        assert!(
            written.contains("tab_position = \"side\" # keep"),
            "{written}"
        );
        assert!(written.contains("glass = true"), "{written}");
        assert_eq!(clean(&written).tab_position, TabPosition::Side);
        // A file without the key gets it in its section, the rest untouched.
        let written = Settings::with_edit(
            "[appearance]\ndark_theme = \"ink\"\n",
            &SettingsEdit::TabPosition(TabPosition::Side),
        )
        .expect("editable text");
        assert_eq!(clean(&written).tab_position, TabPosition::Side);
        assert_eq!(clean(&written).dark_theme, "ink");
        assert_eq!(
            SettingsEdit::TabPosition(TabPosition::Side).path(),
            "appearance.tab_position"
        );
    }

    #[test]
    fn remote_integration_is_read_and_a_rejected_value_is_off() {
        // The default asks.
        assert_eq!(clean("").remote_integration, RemoteIntegration::Ask);
        assert_eq!(
            clean("[remote]\n").remote_integration,
            RemoteIntegration::Ask
        );
        for (value, expected) in [
            ("auto", RemoteIntegration::Auto),
            ("ask", RemoteIntegration::Ask),
            ("off", RemoteIntegration::Off),
        ] {
            let text = format!("[remote]\nintegration = \"{value}\"\n");
            let parsed = Settings::parse_keeping(&text, &Settings::default()).expect("parseable");
            assert_eq!(parsed.settings.remote_integration, expected, "{value}");
            assert!(!parsed.legacy_remote_integration, "{value}");
            assert!(parsed.diagnostics.is_empty(), "{value}");
        }
        // The osc52 exception: neither the default nor the given value.
        let current = Settings::default();
        for text in [
            "[remote]\nintegration = \"no\"\n",
            "[remote]\nintegration = 3\n",
            "remote = 5\n",
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(
                parsed.settings.remote_integration,
                RemoteIntegration::Off,
                "{text}"
            );
        }
        let (_, diagnostic) = rejected("[remote]\nintegration = \"no\"\n");
        assert_eq!(diagnostic.key, Some("remote.integration"));
        assert!(
            diagnostic.message.contains("\"auto\", \"ask\" or \"off\""),
            "{}",
            diagnostic.message
        );
    }

    #[test]
    fn the_earlier_true_and_false_read_as_ask_and_off_and_say_so() {
        // `true` was the default and meant "set servers up"; nothing asked then.
        // Reading it as "auto" would set every server up, a production one too,
        // without a word.
        for (value, expected) in [
            ("true", RemoteIntegration::Ask),
            ("false", RemoteIntegration::Off),
        ] {
            let text = format!("[remote]\nintegration = {value}\n");
            let parsed = Settings::parse_keeping(&text, &Settings::default()).expect("parseable");
            assert_eq!(parsed.settings.remote_integration, expected, "{value}");
            assert!(parsed.legacy_remote_integration, "{value}");
            assert!(parsed.diagnostics.is_empty(), "{value}");
        }
        // A file with no such value has nothing to say.
        for text in ["", "[remote]\n", "[remote]\nintegration = \"ask\"\n"] {
            let parsed = Settings::parse_keeping(text, &Settings::default()).expect("parseable");
            assert!(!parsed.legacy_remote_integration, "{text:?}");
        }
    }

    #[test]
    fn updating_the_earlier_value_writes_the_new_one_and_stops() {
        let update = |text: &str| {
            Settings::with_edit(text, &SettingsEdit::RemoteIntegrationUpdated).expect("writable")
        };
        // Spelling, order and the rest of the file stay.
        assert_eq!(
            update("[remote]\nintegration = true # mine\nhosts = []\n"),
            "[remote]\nintegration = \"ask\" # mine\nhosts = []\n"
        );
        assert_eq!(
            update("[remote]\nintegration = false\n"),
            "[remote]\nintegration = \"off\"\n"
        );
        assert_eq!(
            update("remote.integration = true\n"),
            "remote.integration = \"ask\"\n"
        );
        assert_eq!(
            update("remote = { integration = true, hosts = [] }\n"),
            "remote = { integration = \"ask\", hosts = [] }\n"
        );
        // Nothing to update: the text comes back as it is, so the write that
        // follows a read ends with the write's own read.
        for text in [
            "",
            "[remote]\nintegration = \"auto\"\n",
            "[remote]\nhosts = []\n",
            "[remote]\nintegration = \"no\"\n",
        ] {
            assert_eq!(update(text), text, "{text:?}");
        }
        let once = update("[remote]\nintegration = true\n");
        assert_eq!(update(&once), once);
        // Text that cannot be parsed is not written.
        assert!(
            Settings::with_edit(
                "[remote\nintegration = true\n",
                &SettingsEdit::RemoteIntegrationUpdated
            )
            .is_err()
        );
    }

    #[test]
    fn updating_replaces_the_templates_old_comment_only_when_it_is_the_templates() {
        let old = format!(
            "[remote]\nhosts = []\n{REMOTE_INTEGRATION_COMMENT_V1}integration = true\n\
             # Folders start with / or ~/.\n"
        );
        let updated =
            Settings::with_edit(&old, &SettingsEdit::RemoteIntegrationUpdated).expect("writable");
        assert_eq!(
            updated,
            format!(
                "[remote]\nhosts = []\n{REMOTE_INTEGRATION_COMMENT}integration = \"ask\"\n\
                 # Folders start with / or ~/.\n"
            )
        );
        // A comment the user changed by one word stays, the value still changes.
        let mine = old.replace("Lets a plain ssh", "Lets my plain ssh");
        let updated =
            Settings::with_edit(&mine, &SettingsEdit::RemoteIntegrationUpdated).expect("writable");
        assert_eq!(
            updated,
            mine.replace("\nintegration = true\n", "\nintegration = \"ask\"\n")
        );
        // The old comment is the template's only above the key's own line.
        let elsewhere = format!(
            "{REMOTE_INTEGRATION_COMMENT_V1}# not the key\n[remote]\nintegration = false\n"
        );
        let updated = Settings::with_edit(&elsewhere, &SettingsEdit::RemoteIntegrationUpdated)
            .expect("writable");
        assert_eq!(
            updated,
            elsewhere.replace("\nintegration = false\n", "\nintegration = \"off\"\n")
        );
    }

    #[test]
    fn the_template_says_ask_and_carries_the_comment_the_update_writes() {
        let template = Settings::TEMPLATE;
        assert!(
            template.contains(&format!(
                "{REMOTE_INTEGRATION_COMMENT}integration = \"ask\"\n"
            )),
            "the template and the comment the update writes are one text"
        );
        assert!(
            !template.contains(REMOTE_INTEGRATION_COMMENT_V1),
            "the old comment is gone from the template"
        );
        let parsed = Settings::parse_keeping(template, &Settings::default()).expect("parseable");
        assert_eq!(parsed.settings.remote_integration, RemoteIntegration::Ask);
        assert!(!parsed.legacy_remote_integration);
    }

    #[test]
    fn host_entries_carry_integration_with_or_without_a_mark() {
        let rules = clean(
            "[remote]\nhosts = [\n  { host = \"router*\", integration = false },\n  \
             { host = \"prod\", mark = \"production\", integration = true },\n  \
             { host = \"db\", mark = \"staging\" },\n]\n",
        )
        .remote_hosts;
        assert_eq!(
            rules,
            vec![
                HostRule {
                    pattern: "router*".to_owned(),
                    mark: None,
                    integration: Some(false),
                    commands: None,
                    profiles: None,
                },
                HostRule {
                    pattern: "prod".to_owned(),
                    mark: Some(HostMark::Production),
                    integration: Some(true),
                    commands: None,
                    profiles: None,
                },
                HostRule {
                    pattern: "db".to_owned(),
                    mark: Some(HostMark::Staging),
                    integration: None,
                    commands: None,
                    profiles: None,
                },
            ]
        );
        // An `integration`-only entry does not shadow a later mark.
        let rules = clean(
            "[remote]\nhosts = [\n  { host = \"db1.staging\", integration = false },\n  \
             { host = \"*.staging\", mark = \"staging\" },\n]\n",
        )
        .remote_hosts;
        assert_eq!(host_mark(&rules, "db1.staging"), HostMark::Staging);
        // A non-boolean integration and an entry with neither key reject the list.
        for entry in [
            "{ host = \"a\", integration = \"no\" }",
            "{ host = \"a\", mark = \"loud\", integration = true }",
            "{ host = \"a\" }",
        ] {
            let (settings, diagnostic) = rejected(&format!("[remote]\nhosts = [{entry}]\n"));
            assert_eq!(settings.remote_hosts, [], "{entry}");
            assert_eq!(diagnostic.key, Some("remote.hosts"), "{entry}");
            // The previous list is gone with it (empty at launch), so the
            // integration turns off rather than falling open on production.
            assert_eq!(
                settings.remote_integration,
                RemoteIntegration::Off,
                "{entry}"
            );
        }
    }

    #[test]
    fn integration_resolves_the_entry_and_then_the_key_and_the_mark_takes_no_part() {
        let rule = |pattern: &str, mark: HostMark, integration: Option<bool>| HostRule {
            pattern: pattern.to_owned(),
            mark: Some(mark),
            integration,
            commands: None,
            profiles: None,
        };
        let settings = Settings {
            remote_hosts: vec![
                rule("prod-web", HostMark::Production, Some(true)),
                rule("prod-*", HostMark::Production, None),
                rule("lab", HostMark::Development, Some(false)),
                rule("*.staging", HostMark::Staging, None),
            ],
            ..Settings::default()
        };
        use RemoteIntegration::{Ask, Auto, Off};
        // The entry's own value: `true` is a yes that asks nothing.
        assert_eq!(settings.integration_for("deploy@prod-web"), Auto);
        assert_eq!(settings.integration_for("lab"), Off);
        // A production host is colored, not treated differently: it asks like the rest.
        assert_eq!(settings.integration_for("prod-db"), Ask);
        // Another mark, or no entry: the key.
        assert_eq!(settings.integration_for("api.staging"), Ask);
        assert_eq!(settings.integration_for("elsewhere"), Ask);
        let off = Settings {
            remote_integration: Off,
            ..settings.clone()
        };
        assert_eq!(off.integration_for("api.staging"), Off);
        assert_eq!(off.integration_for("elsewhere"), Off);
        assert_eq!(
            off.integration_for("prod-web"),
            Auto,
            "the entry beats the key"
        );
        let auto = Settings {
            remote_integration: Auto,
            ..settings
        };
        assert_eq!(auto.integration_for("prod-db"), Auto);
        assert_eq!(auto.integration_for("lab"), Off, "the entry beats the key");
    }

    #[test]
    fn the_menu_mark_never_drops_a_hosts_integration() {
        let integration = |text: &str| {
            Settings {
                remote_integration: RemoteIntegration::Auto,
                ..clean(text)
            }
            .integration_for("router")
        };
        for (text, mark) in [
            // None deletes the exact entry.
            (
                "[remote]\nhosts = [{ host = \"router\", mark = \"staging\", integration = false }]\n",
                HostMark::None,
            ),
            // A glob in front moves the exact entry to the start.
            (
                "[remote]\nhosts = [{ host = \"rout*\", mark = \"staging\" }, \
                 { host = \"router\", mark = \"development\", integration = false }]\n",
                HostMark::Production,
            ),
            (
                "[[remote.hosts]]\nhost = \"rout*\"\nmark = \"staging\"\n\n\
                 [[remote.hosts]]\nhost = \"router\"\nintegration = false\n",
                HostMark::Production,
            ),
        ] {
            assert_eq!(integration(text), RemoteIntegration::Off, "{text}");
            let edited = with_host_mark(text, "router", mark, MarkSubject::Host).expect("edit");
            assert_eq!(
                host_mark(&clean(&edited).remote_hosts, "router"),
                mark,
                "{edited}"
            );
            assert_eq!(
                integration(&edited),
                RemoteIntegration::Off,
                "the integration stays off: {edited}"
            );
        }
    }

    #[test]
    fn the_menu_mark_never_drops_a_hosts_profiles_key() {
        // A server that keeps no profiles must not keep them after its entry is moved or its
        // mark taken away: the copy at the server is the thing the key protects.
        for (text, host, mark) in [
            (
                "[remote]\nhosts = [{ host = \"rasp\", mark = \"production\", profiles = false }]\n",
                "rasp",
                HostMark::None,
            ),
            (
                "[remote]\nhosts = [{ host = \"ra*\", mark = \"staging\" }, \
                 { host = \"rasp\", mark = \"development\", profiles = false }]\n",
                "rasp",
                HostMark::Production,
            ),
            (
                "[[remote.hosts]]\nhost = \"ra*\"\nmark = \"staging\"\n\n\
                 [[remote.hosts]]\nhost = \"rasp\"\nprofiles = false\n",
                "rasp",
                HostMark::Production,
            ),
        ] {
            let before = clean(text);
            assert!(!before.profiles_for(host), "{text}");
            let edited = with_host_mark(text, host, mark, MarkSubject::Host).expect("edit");
            assert!(
                !clean(&edited).profiles_for(host),
                "the key stays: {edited}"
            );
        }
    }

    #[test]
    fn the_menu_mark_never_drops_what_a_host_may_do_with_the_command() {
        // The level of the `bateri` command is a security setting: moving or deleting a host's
        // entry for its mark must not widen it (`off` becoming `own`, a `full` lost).
        for (text, host, mark) in [
            // None deletes the exact entry that also writes `commands`.
            (
                "[remote]\nhosts = [{ host = \"rasp\", mark = \"production\", commands = \"off\" }]\n",
                "rasp",
                HostMark::None,
            ),
            // A glob in front moves the exact entry to the start.
            (
                "[remote]\nhosts = [{ host = \"ra*\", mark = \"staging\" }, \
                 { host = \"rasp\", mark = \"development\", commands = \"off\", integration = false }]\n",
                "rasp",
                HostMark::Production,
            ),
            (
                "[[remote.hosts]]\nhost = \"ra*\"\nmark = \"staging\"\n\n\
                 [[remote.hosts]]\nhost = \"rasp\"\nmark = \"development\"\ncommands = \"full\"\n",
                "rasp",
                HostMark::Production,
            ),
            // An entry with `commands` and `integration` and no mark.
            (
                "[remote]\nhosts = [{ host = \"ra*\", mark = \"staging\" }, \
                 { host = \"rasp\", commands = \"screen\", integration = false }]\n",
                "rasp",
                HostMark::Production,
            ),
        ] {
            let before = clean(text);
            let edited = with_host_mark(text, host, mark, MarkSubject::Host).expect("edit");
            let after = clean(&edited);
            assert_eq!(
                after.commands_for(host),
                before.commands_for(host),
                "the level stays: {edited}"
            );
            if text.contains("integration = false") {
                assert_eq!(
                    after.integration_for(host),
                    RemoteIntegration::Off,
                    "the integration stays: {edited}"
                );
            }
            assert_eq!(host_mark(&after.remote_hosts, host), mark, "{edited}");
            assert!(
                after
                    .remote_hosts
                    .iter()
                    .any(|rule| rule.commands.is_some()),
                "the entry that writes `commands` is still there: {edited}"
            );
        }
        // `rasp`'s `off` is still `off` where a glob in front of the entry writes a mark.
        let text = "[remote]\nhosts = [{ host = \"rasp\", commands = \"off\" }, \
                    { host = \"ra*\", mark = \"staging\" }]\n";
        let edited =
            with_host_mark(text, "rasp", HostMark::Production, MarkSubject::Host).expect("edit");
        assert_eq!(
            clean(&edited).commands_for("rasp"),
            CommandLevel::Off,
            "{edited}"
        );
    }

    #[test]
    fn the_menu_mark_keeps_an_integration_only_entry() {
        // Marking a host whose only entry writes `integration` gives that
        // entry a mark in place; the integration stays.
        for text in [
            "[remote]\nintegration = false\nhosts = [{ host = \"prod\", integration = false }]\n",
            "[remote]\nintegration = false\n\n[[remote.hosts]]\nhost = \"prod\"\nintegration = false\n",
        ] {
            let edited = with_host_mark(text, "prod", HostMark::Production, MarkSubject::Host)
                .expect("edit");
            assert_eq!(
                clean(&edited).remote_integration,
                RemoteIntegration::Off,
                "the section's own key stays: {edited}"
            );
            assert_eq!(
                clean(&edited).remote_hosts,
                vec![HostRule {
                    pattern: "prod".to_owned(),
                    mark: Some(HostMark::Production),
                    integration: Some(false),
                    commands: None,
                    profiles: None,
                }],
                "{edited}"
            );
        }
    }

    #[test]
    fn theme_name_outside_themes_dir_falls_back() {
        let (settings, diagnostic) = rejected("[appearance]\ntheme = \"../settings\"\n");
        assert_eq!(settings.theme, "system");
        assert_eq!(diagnostic.key, Some("appearance.theme"));
        assert_eq!(diagnostic.line, Some(2));
        assert_eq!(
            diagnostic.message,
            "`appearance.theme` must be a theme name without `/`, found \"../settings\"; using \"system\""
        );
        assert_eq!(rejected("[appearance]\ntheme = \"\"\n").0.theme, "system");
        assert_eq!(
            rejected("[appearance]\ntheme = \"a\\u0000\"\n").0.theme,
            "system"
        );

        let (settings, diagnostic) = rejected("[appearance]\ntheme = 3\n");
        assert_eq!(settings.theme, "system");
        assert_eq!(
            diagnostic.message,
            "`appearance.theme` must be a string, found an integer; using \"system\""
        );

        // The pair's keys too by the same rule, to their own defaults.
        let (settings, diagnostic) = rejected("[appearance]\ndark_theme = \"a/b\"\n");
        assert_eq!(settings.dark_theme, "bateri");
        assert_eq!(diagnostic.key, Some("appearance.dark_theme"));
        let (settings, diagnostic) = rejected("[appearance]\nlight_theme = false\n");
        assert_eq!(settings.light_theme, "bateri-light");
        assert_eq!(
            diagnostic.message,
            "`appearance.light_theme` must be a string, found a boolean; using \"bateri-light\""
        );
    }

    #[test]
    fn system_is_not_a_name_for_the_pair() {
        // `light_theme = "system"` would be a choice that loops back on itself.
        let (settings, diagnostic) = rejected("[appearance]\nlight_theme = \"system\"\n");
        assert_eq!(settings, Settings::default());
        assert_eq!(diagnostic.key, Some("appearance.light_theme"));
        assert_eq!(
            diagnostic.message,
            "`appearance.light_theme` must name a theme, not \"system\"; using \"bateri-light\""
        );
        assert_eq!(
            rejected("[appearance]\ndark_theme = \"system\"\n")
                .0
                .dark_theme,
            "bateri"
        );
        // The reserved value is valid for `theme`.
        assert!(clean("[appearance]\ntheme = \"system\"\n").follows_system());
    }

    #[test]
    fn section_of_wrong_type_is_diagnosed() {
        let (settings, diagnostic) = rejected("terminal = 5\n");
        assert_eq!(
            settings,
            Settings {
                restore_windows: RestoreWindows::Layout,
                ..Settings::default()
            }
        );
        assert_eq!(diagnostic.key, Some("terminal"));
        assert_eq!(diagnostic.line, Some(1));

        // An array of sections is called by its own name: "section … found a
        // section" would contradict itself.
        let (_, diagnostic) = rejected("[[terminal]]\nscrollback = 5\n");
        assert_eq!(
            diagnostic.message,
            "`terminal` must be a section, found an array of sections (`[[…]]`)"
        );
    }

    #[test]
    fn smooth_scroll_is_read() {
        // `on` if not in the file: the feature isn't shipped off.
        assert_eq!(clean("").smooth_scroll, SmoothScroll::On);
        assert_eq!(
            clean("[motion]\nsmooth_scroll = \"off\"\n").smooth_scroll,
            SmoothScroll::Off
        );
        assert_eq!(
            clean("motion = { smooth_scroll = \"on\" }\n").smooth_scroll,
            SmoothScroll::On
        );
        // The three keys don't override each other.
        let all = clean(
            "[motion]\ncursor_motion = \"ease\"\nreduce_motion = \"on\"\nsmooth_scroll = \"off\"\n",
        );
        assert_eq!(all.cursor_motion, CursorMotion::Ease);
        assert_eq!(all.reduce_motion, ReduceMotion::On);
        assert_eq!(all.smooth_scroll, SmoothScroll::Off);
    }

    #[test]
    fn scroll_bounce_is_read_and_is_off_unless_asked_for() {
        // `off` if not in the file: a program's view stops at its ends as the history does.
        assert_eq!(clean("").scroll_bounce, ScrollBounce::Off);
        assert_eq!(
            Settings::for_unusable_file().scroll_bounce,
            ScrollBounce::Off
        );
        for &(name, bounce) in ScrollBounce::NAMES {
            let settings = clean(&format!("[motion]\nscroll_bounce = \"{name}\"\n"));
            assert_eq!(settings.scroll_bounce, bounce, "{name}");
            assert_eq!(bounce.name(), name);
        }
        // A value that isn't accepted keeps the key's value, as any ordinary key.
        let current = clean("[motion]\nscroll_bounce = \"on\"\n");
        let parsed = Settings::parse_keeping("[motion]\nscroll_bounce = true\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.scroll_bounce, ScrollBounce::On);
        assert_eq!(parsed.diagnostics.len(), 1);
        // It is a motion change, and its neighbor is not overridden.
        let all = clean("[motion]\nsmooth_scroll = \"off\"\nscroll_bounce = \"on\"\n");
        assert_eq!(all.smooth_scroll, SmoothScroll::Off);
        assert!(Settings::default().changes(&all).motion);
        // Written in place, beside what the file already says.
        let edited = Settings::with_edit(
            "[motion]\nsmooth_scroll = \"off\"\n",
            &SettingsEdit::ScrollBounce(ScrollBounce::On),
        )
        .expect("writable text");
        assert_eq!(
            edited,
            "[motion]\nsmooth_scroll = \"off\"\nscroll_bounce = \"on\"\n"
        );
    }

    #[test]
    fn keypress_and_erase_are_read() {
        // `fade` / `recede` if not in the file: the animation must be visible out
        // of the box.
        let empty = clean("");
        assert_eq!(
            (empty.keypress, empty.erase),
            (Keypress::Fade, Erase::Recede)
        );
        for &(name, keypress) in Keypress::NAMES {
            let settings = clean(&format!("[motion]\nkeypress = \"{name}\"\n"));
            assert_eq!(settings.keypress, keypress, "{name}");
            assert_eq!(keypress.name(), name);
        }
        for &(name, erase) in Erase::NAMES {
            let settings = clean(&format!("motion = {{ erase = \"{name}\" }}\n"));
            assert_eq!(settings.erase, erase, "{name}");
            assert_eq!(erase.name(), name);
        }
        // Neighbors don't override each other.
        let all = clean(
            "[motion]\ncursor_motion = \"ease\"\nkeypress = \"off\"\nerase = \"off\"\n\
             smooth_scroll = \"off\"\n",
        );
        assert_eq!(all.cursor_motion, CursorMotion::Ease);
        assert_eq!(all.smooth_scroll, SmoothScroll::Off);
        assert_eq!((all.keypress, all.erase), (Keypress::Off, Erase::Off));
    }

    #[test]
    fn unrecognized_keypress_and_erase_keep_their_own_keys() {
        // `bounce` is in no list: it is unrecognized, i.e. a name that does nothing
        // when selected isn't accepted.
        for (value, found) in [
            ("\"bounce\"", "\"bounce\""),
            ("\"Fade\"", "\"Fade\""),
            ("1", "an integer"),
        ] {
            let text = format!("[motion]\ncursor_motion = \"snap\"\nkeypress = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    cursor_motion: CursorMotion::Snap,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("motion.keypress"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`motion.keypress` must be \"off\", \"fade\", \"rise\", \"pop\", \
                     \"extrude\", \"heat\", \"echo\", \"drop\", \"ink\" or \"squeeze\", \
                     found {found}; using \"fade\""
                )
            );
        }
        let (settings, diagnostic) =
            rejected("[motion]\nkeypress = \"off\"\nerase = \"dissolve\"\n");
        assert_eq!(settings.keypress, Keypress::Off);
        assert_eq!(settings.erase, Erase::Recede);
        assert_eq!(diagnostic.key, Some("motion.erase"));
        assert_eq!(
            diagnostic.message,
            "`motion.erase` must be \"off\", \"iris\", \"undertow\", \"echo\", \"bleed\", \
             \"unravel\", \"recede\", \"sublime\" or \"shatter\", found \"dissolve\"; \
             using \"recede\""
        );
        // The value that stands in at save time is the **current** setting, not
        // the default.
        let current = Settings {
            keypress: Keypress::Off,
            erase: Erase::Off,
            ..Settings::default()
        };
        let parsed =
            Settings::parse_keeping("[motion]\nkeypress = \"x\"\nerase = \"y\"\n", &current)
                .expect("parseable text");
        assert_eq!(
            (parsed.settings.keypress, parsed.settings.erase),
            (Keypress::Off, Erase::Off)
        );
        assert_eq!(parsed.diagnostics.len(), 2);
        let parsed = Settings::parse_keeping("motion = 5\n", &current).expect("parseable text");
        assert_eq!(
            (parsed.settings.keypress, parsed.settings.erase),
            (Keypress::Off, Erase::Off)
        );
    }

    #[test]
    fn keypress_and_erase_changes_are_motion_changes() {
        // Both go to the link (`bt_gpu::DisplayLink::set_glyph_fx`), so in the
        // `motion` arm; they mustn't move the session or the font.
        let before = clean("");
        for text in [
            "[motion]\nkeypress = \"off\"\n",
            "[motion]\nerase = \"off\"\n",
        ] {
            assert_eq!(
                before.changes(&clean(text)),
                Changes {
                    terminal: false,
                    font: false,
                    motion: true,
                    caret: false,
                    remote: false,
                    stats: false,
                    hotkey: false,
                    scrollbar: false,
                    content_edge: false,
                    contrast: false,
                    dim_splits: false,
                    focus_frame: false,
                    split_style: false,
                    tab_details: false,
                    minimized_panes: false,
                    resize_in_steps: false,
                    tab_icons: false,
                    tab_position: false,
                    ports: false,
                    completion_list: false,
                    environment: false,
                    keys: false,
                    feedback: false,
                },
                "{text}"
            );
        }
    }

    #[test]
    fn dock_arrival_is_read() {
        // `ripple` if not in the file: the arrival must be visible out of the box.
        assert_eq!(clean("").dock_arrival, DockArrival::Ripple);
        assert_eq!(DockArrival::default(), DockArrival::Ripple);
        for &(name, arrival) in DockArrival::NAMES {
            let table = clean(&format!("[motion]\ndock_arrival = \"{name}\"\n"));
            assert_eq!(table.dock_arrival, arrival, "{name}");
            let inline = clean(&format!("motion = {{ dock_arrival = \"{name}\" }}\n"));
            assert_eq!(inline.dock_arrival, arrival, "{name}");
            assert_eq!(arrival.name(), name);
        }
        // The four spellings, in the order the settings window lists them.
        assert_eq!(
            DockArrival::NAMES
                .iter()
                .map(|&(name, _)| name)
                .collect::<Vec<_>>(),
            ["off", "type", "dust", "ripple"]
        );
        // Neighbors don't override each other.
        let all = clean("[motion]\nkeypress = \"off\"\ndock_arrival = \"dust\"\nerase = \"off\"\n");
        assert_eq!(
            (all.keypress, all.dock_arrival, all.erase),
            (Keypress::Off, DockArrival::Dust, Erase::Off)
        );
    }

    #[test]
    fn unrecognized_dock_arrival_keeps_its_own_key() {
        // `Ripple` and `fizz` are in no list: a name that does nothing when
        // selected isn't accepted.
        for (value, found) in [
            ("\"fizz\"", "\"fizz\""),
            ("\"Ripple\"", "\"Ripple\""),
            ("1", "an integer"),
            ("true", "a boolean"),
        ] {
            let text = format!("[motion]\ncursor_motion = \"snap\"\ndock_arrival = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    cursor_motion: CursorMotion::Snap,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("motion.dock_arrival"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`motion.dock_arrival` must be \"off\", \"type\", \"dust\" or \
                     \"ripple\", found {found}; using \"ripple\""
                )
            );
        }
        // The value that stands in at save time is the **current** setting, not
        // the default — in the key's own arm and in the not-a-table arm.
        let current = Settings {
            dock_arrival: DockArrival::Type,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[motion]\ndock_arrival = \"x\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.dock_arrival, DockArrival::Type);
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(
            parsed.diagnostics[0].message,
            "`motion.dock_arrival` must be \"off\", \"type\", \"dust\" or \"ripple\", \
             found \"x\"; using \"type\""
        );
        let parsed = Settings::parse_keeping("motion = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.dock_arrival, DockArrival::Type);
    }

    #[test]
    fn dock_arrival_changes_are_motion_changes() {
        // It goes to the link with the rest of `[motion]`, so in the `motion`
        // arm; it mustn't move the session or the font. Alone, the key is enough.
        let before = clean("");
        assert_eq!(
            before.changes(&clean("[motion]\ndock_arrival = \"off\"\n")),
            Changes {
                terminal: false,
                font: false,
                motion: true,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        // The same value again is no change.
        assert_eq!(
            before.changes(&clean("[motion]\ndock_arrival = \"ripple\"\n")),
            Changes::default()
        );
    }

    #[test]
    fn a_dock_arrival_edit_writes_only_its_line() {
        // A key we don't recognize and a comment beside the neighbor stay where
        // they are; the new key lands inside the section it belongs to.
        let text = "[motion]\nkeypress = \"pop\"  # my pick\nfuture = true\n\n[notes]\nx = 1\n";
        let written = Settings::with_edit(text, &SettingsEdit::DockArrival(DockArrival::Dust))
            .expect("writable text");
        assert_eq!(
            written,
            "[motion]\nkeypress = \"pop\"  # my pick\nfuture = true\ndock_arrival = \"dust\"\n\n\
             [notes]\nx = 1\n"
        );
        // An existing line is rewritten in place, its comment kept.
        let written = Settings::with_edit(
            "[motion]\ndock_arrival = \"type\" # slow shell\nerase = \"off\"\n",
            &SettingsEdit::DockArrival(DockArrival::Off),
        )
        .expect("writable text");
        assert_eq!(
            written,
            "[motion]\ndock_arrival = \"off\" # slow shell\nerase = \"off\"\n"
        );
        // The inline-table spelling survives.
        let written = Settings::with_edit(
            "motion = { erase = \"off\", dock_arrival = \"type\" }\n",
            &SettingsEdit::DockArrival(DockArrival::Ripple),
        )
        .expect("writable text");
        assert_eq!(
            written,
            "motion = { erase = \"off\", dock_arrival = \"ripple\" }\n"
        );
    }

    #[test]
    fn unrecognized_smooth_scroll_keeps_its_own_key() {
        // The same rule as `cursor_motion`: only its own key is affected, with a
        // diagnostic beside it.
        for (value, found) in [
            ("\"yes\"", "\"yes\""),
            ("\"On\"", "\"On\""),
            ("true", "a boolean"),
        ] {
            let text = format!("[motion]\ncursor_motion = \"snap\"\nsmooth_scroll = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    cursor_motion: CursorMotion::Snap,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("motion.smooth_scroll"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`motion.smooth_scroll` must be \"on\" or \"off\", found {found}; using \"on\""
                )
            );
        }
        // The value that stands in at save time is the **current** setting, not
        // the default.
        let current = Settings {
            smooth_scroll: SmoothScroll::Off,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[motion]\nsmooth_scroll = \"yes\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.smooth_scroll, SmoothScroll::Off);
        assert!(parsed.diagnostics[0].message.ends_with("using \"off\""));
        // The section has the wrong type: the key counts as not accepted.
        let parsed = Settings::parse_keeping("motion = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.smooth_scroll, SmoothScroll::Off);
    }

    #[test]
    fn smooth_scroll_change_is_a_motion_change() {
        // `bt-shell` resolves it on Reduce Motion's path, so the difference is in
        // `motion`; it mustn't move the session or the font.
        let before = clean("");
        let after = clean("[motion]\nsmooth_scroll = \"off\"\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                terminal: false,
                font: false,
                motion: true,
                caret: false,
                remote: false,
                stats: false,
                hotkey: false,
                scrollbar: false,
                content_edge: false,
                contrast: false,
                dim_splits: false,
                focus_frame: false,
                split_style: false,
                tab_details: false,
                minimized_panes: false,
                resize_in_steps: false,
                tab_icons: false,
                tab_position: false,
                ports: false,
                completion_list: false,
                environment: false,
                keys: false,
                feedback: false,
            }
        );
        assert_eq!(after.changes(&after), Changes::default());
    }

    #[test]
    fn theme_write_keeps_smooth_scroll_and_unknown_keys() {
        // The menu's write path leaves the new key and its unrecognized neighbor
        // in place; the written text reads back the same value.
        let text = "[motion]\nsmooth_scroll = \"off\" # satır satır\nglide = 3\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert!(written.starts_with(text), "{written}");
        let settings = clean(&written);
        assert_eq!(settings.smooth_scroll, SmoothScroll::Off);
        assert_eq!(settings.theme, "paper");
    }

    #[test]
    fn confirm_close_is_read() {
        // `running` if not in the file: the question only when a job is running.
        assert_eq!(clean("").confirm_close, ConfirmClose::Running);
        for (value, expected) in [
            ("never", ConfirmClose::Never),
            ("running", ConfirmClose::Running),
            ("always", ConfirmClose::Always),
        ] {
            let text = format!("[terminal]\nconfirm_close = \"{value}\"\n");
            assert_eq!(clean(&text).confirm_close, expected, "{value}");
        }
        // Neighboring keys don't override each other.
        let both = clean("[terminal]\nscrollback = 42\nconfirm_close = \"never\"\n");
        assert_eq!(both.scrollback, 42);
        assert_eq!(both.confirm_close, ConfirmClose::Never);
    }

    #[test]
    fn unrecognized_confirm_close_keeps_its_own_key() {
        for (value, found) in [
            ("\"Always\"", "\"Always\""),
            ("\"ask\"", "\"ask\""),
            ("true", "a boolean"),
        ] {
            let text = format!("[terminal]\nscrollback = 42\nconfirm_close = {value}\n");
            let (settings, diagnostic) = rejected(&text);
            assert_eq!(
                settings,
                Settings {
                    scrollback: 42,
                    ..Settings::default()
                },
                "{value}"
            );
            assert_eq!(diagnostic.key, Some("terminal.confirm_close"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
            assert_eq!(
                diagnostic.message,
                format!(
                    "`terminal.confirm_close` must be \"never\", \"running\" or \"always\", \
                     found {found}; using \"running\""
                )
            );
        }
        // The value that stands in at save time is the current setting; also when
        // the section has the wrong type.
        let current = Settings {
            confirm_close: ConfirmClose::Always,
            ..Settings::default()
        };
        let parsed = Settings::parse_keeping("[terminal]\nconfirm_close = \"no\"\n", &current)
            .expect("parseable text");
        assert_eq!(parsed.settings.confirm_close, ConfirmClose::Always);
        assert!(parsed.diagnostics[0].message.ends_with("using \"always\""));
        let parsed = Settings::parse_keeping("terminal = 5\n", &current).expect("parseable text");
        assert_eq!(parsed.settings.confirm_close, ConfirmClose::Always);
    }

    #[test]
    fn confirm_close_change_reaches_no_session() {
        // Read from the current settings at close time: the difference mustn't send
        // anything to the sessions, the font or the cursor (precedent `caret`).
        let before = clean("");
        let after = clean("[terminal]\nconfirm_close = \"always\"\n");
        assert_eq!(before.terminal(), after.terminal());
        assert_eq!(before.changes(&after), Changes::default());
    }

    #[test]
    fn theme_write_keeps_confirm_close_and_unknown_keys() {
        let text = "[terminal]\nconfirm_close = \"never\" # sormadan\nask_twice = true\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert!(written.starts_with(text), "{written}");
        let settings = clean(&written);
        assert_eq!(settings.confirm_close, ConfirmClose::Never);
        assert_eq!(settings.theme, "paper");
    }

    fn host_rule(pattern: &str, mark: HostMark) -> HostRule {
        HostRule {
            pattern: pattern.to_owned(),
            mark: Some(mark),
            integration: None,
            commands: None,
            profiles: None,
        }
    }

    #[test]
    fn a_host_pattern_matches_with_star_and_question_ignoring_case() {
        // `*` is any string, empty included, `?` a single character.
        let prod = [host_rule("prod-*", HostMark::Production)];
        assert_eq!(host_mark(&prod, "prod-web-1"), HostMark::Production);
        assert_eq!(host_mark(&prod, "PROD-WEB-1"), HostMark::Production);
        assert_eq!(host_mark(&prod, "prod-"), HostMark::Production);
        assert_eq!(host_mark(&prod, "preprod-web"), HostMark::None);
        let one = [host_rule("prod-?", HostMark::Staging)];
        assert_eq!(host_mark(&one, "prod-1"), HostMark::Staging);
        assert_eq!(host_mark(&one, "prod-10"), HostMark::None);
        assert_eq!(host_mark(&one, "prod-"), HostMark::None);
        // The dot is an ordinary character; `*` swallows it too.
        let domain = [host_rule("*.staging.example.com", HostMark::Staging)];
        assert_eq!(
            host_mark(&domain, "a.b.staging.example.com"),
            HostMark::Staging
        );
        assert_eq!(host_mark(&domain, "staging.example.com"), HostMark::None);
        // Backtracking: `*`'s first attempt ends in the wrong place.
        let tricky = [host_rule("*a*b?", HostMark::Development)];
        assert_eq!(host_mark(&tricky, "xaxbxbz"), HostMark::Development);
        assert_eq!(host_mark(&tricky, "xaxb"), HostMark::None);
    }

    #[test]
    fn a_pattern_without_at_matches_the_host_after_the_user() {
        // `deploy@prod` and `prod` are the same machine; a pattern with `@` asks
        // about the user too.
        let bare = [host_rule("prod", HostMark::Production)];
        assert_eq!(host_mark(&bare, "deploy@prod"), HostMark::Production);
        assert_eq!(host_mark(&bare, "prod"), HostMark::Production);
        let root = [host_rule("root@*", HostMark::Staging)];
        assert_eq!(host_mark(&root, "root@db"), HostMark::Staging);
        assert_eq!(host_mark(&root, "deploy@db"), HostMark::None);
        assert_eq!(host_mark(&root, "db"), HostMark::None);
    }

    #[test]
    fn a_whole_name_is_matched_whole() {
        // kubeadm's context: its `@` is no user's, so the ssh entry for the
        // host `kubernetes` does not color it.
        let context = "kubernetes-admin@kubernetes";
        let whole = |rules: &[HostRule]| subject_mark(rules, context, MarkSubject::Whole);
        let bare = [host_rule("kubernetes", HostMark::Production)];
        assert_eq!(host_mark(&bare, context), HostMark::Production, "as a host");
        assert_eq!(whole(&bare), HostMark::None);
        // Its own entry, a glob over the whole name, and `*` match.
        let own = [host_rule(context, HostMark::Staging)];
        assert_eq!(whole(&own), HostMark::Staging);
        let glob = [host_rule("kubernetes-admin@*", HostMark::Development)];
        assert_eq!(whole(&glob), HostMark::Development);
        let wide = [host_rule("*", HostMark::Development)];
        assert_eq!(whole(&wide), HostMark::Development);
        let tail = [host_rule("*@kubernetes", HostMark::Production)];
        assert_eq!(whole(&tail), HostMark::Production);
        // Without an `@` the two subjects are one.
        let prod = [host_rule("prod-*", HostMark::Production)];
        assert_eq!(
            subject_mark(&prod, "prod-eu", MarkSubject::Whole),
            host_mark(&prod, "prod-eu")
        );
        assert_eq!(MarkSubject::Whole.name(context), context);
        assert_eq!(MarkSubject::Host.name(context), "kubernetes");
    }

    #[test]
    fn the_first_matching_host_rule_wins_and_none_stops_the_search() {
        let rules = [
            host_rule("prod-canary", HostMark::None),
            host_rule("prod-db", HostMark::Rgb(0xc678dd)),
            host_rule("prod-*", HostMark::Production),
            host_rule("*", HostMark::Development),
        ];
        assert_eq!(host_mark(&rules, "prod-canary"), HostMark::None);
        assert_eq!(host_mark(&rules, "prod-db"), HostMark::Rgb(0xc678dd));
        assert_eq!(host_mark(&rules, "prod-web"), HostMark::Production);
        assert_eq!(host_mark(&rules, "vm"), HostMark::Development);
        assert_eq!(host_mark(&[], "vm"), HostMark::None);
    }

    #[test]
    fn remote_hosts_are_read_in_order() {
        let settings = clean(
            "[remote]\nhosts = [\n  { host = \"prod-*\", mark = \"production\" },\n  \
             { host = \"stage\", mark = \"staging\" },\n  { host = \"dev\", mark = \"development\" },\n  \
             { host = \"vm\", mark = \"#C678dd\" },\n  { host = \"x\", mark = \"none\" },\n]\n",
        );
        assert_eq!(
            settings.remote_hosts,
            [
                host_rule("prod-*", HostMark::Production),
                host_rule("stage", HostMark::Staging),
                host_rule("dev", HostMark::Development),
                host_rule("vm", HostMark::Rgb(0xc678dd)),
                host_rule("x", HostMark::None),
            ]
        );
        // An array of sections writes the same list.
        let tables = clean(
            "[[remote.hosts]]\nhost = \"prod-*\"\nmark = \"production\"\n\
             [[remote.hosts]]\nhost = \"vm\"\nmark = \"#c678dd\"\n",
        );
        assert_eq!(
            tables.remote_hosts,
            [
                host_rule("prod-*", HostMark::Production),
                host_rule("vm", HostMark::Rgb(0xc678dd)),
            ]
        );
        assert_eq!(clean("[remote]\nhosts = []\n").remote_hosts, []);
    }

    #[test]
    fn a_broken_host_entry_rejects_the_whole_list() {
        // The save-time rule: a single broken entry rejects the whole key and the
        // given list stays; the diagnostic names the first broken entry's line.
        let current = Settings {
            remote_hosts: vec![host_rule("old", HostMark::Staging)],
            ..Settings::default()
        };
        for (text, found) in [
            (
                "[remote]\nhosts = [\n  { host = \"a\", mark = \"production\" },\n  \
                 { host = \"b\", mark = \"prod\" },\n]\n",
                "found mark \"prod\" for \"b\"",
            ),
            (
                "[remote]\nhosts = [\n  { host = \"a\", mark = \"production\" },\n  \
                 { mark = \"staging\" },\n]\n",
                "found an entry without a host",
            ),
            (
                "[remote]\nhosts = [\n  { host = \"a\", mark = \"production\" },\n  \
                 { host = \"b\" },\n]\n",
                "found no mark for \"b\"",
            ),
            (
                "[remote]\nhosts = [\n  { host = \"a\", mark = \"production\" },\n  \
                 { host = \"b\", mark = \"#12345\" },\n]\n",
                "found mark \"#12345\" for \"b\"",
            ),
            (
                "[remote]\nhosts = [\n  { host = \"a\", mark = \"production\" },\n  \
                 \"b\",\n]\n",
                "found an entry that is not a { … } table",
            ),
            ("[remote]\n\nhosts = \"prod\"\n", "found a string"),
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.remote_hosts, current.remote_hosts, "{text}");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some("remote.hosts"));
            assert!(diagnostic.message.contains(found), "{diagnostic}");
            assert!(diagnostic.message.ends_with("keeping the previous list"));
            // The broken entry is on the fourth line; `hosts` itself on the third.
            let line = if found == "found a string" { 3 } else { 4 };
            assert_eq!(diagnostic.line, Some(line), "{text}");
        }
        // At startup the same text falls to the empty list; a section of the wrong
        // type keeps the given list too.
        let (settings, _) = rejected("[remote]\nhosts = [{ host = \"b\", mark = \"x\" }]\n");
        assert_eq!(settings.remote_hosts, []);
        let parsed = Settings::parse_keeping("remote = 1\n", &current).expect("parseable");
        assert_eq!(parsed.settings.remote_hosts, current.remote_hosts);
    }

    #[test]
    fn app_sources_are_the_default_until_the_file_writes_them() {
        assert_eq!(Settings::default().apps_sources, ["bateri/textpen"]);
        assert_eq!(clean("").apps_sources, ["bateri/textpen"]);
        // The section alone says nothing about the list.
        assert_eq!(clean("[apps]\n").apps_sources, ["bateri/textpen"]);
        // Written, even empty, the file's list is the list.
        assert_eq!(
            clean("[apps]\nsources = []\n").apps_sources,
            Vec::<String>::new()
        );
        let settings = clean(
            "[apps]\nsources = [\n  \"acme/tool\",\n  \" https://example.com/tool/app.json \",\n  \
             \"file:///tmp/tool/app.json\",\n]\n",
        );
        assert_eq!(
            settings.apps_sources,
            [
                "acme/tool",
                "https://example.com/tool/app.json",
                "file:///tmp/tool/app.json",
            ]
        );
    }

    #[test]
    fn app_source_address_reads_the_three_spellings() {
        assert_eq!(
            app_source_address("bateri/textpen").as_deref(),
            Some("https://github.com/bateri/textpen/releases/latest/download/app.json")
        );
        assert_eq!(
            app_source_address("a-b/c.d_e").as_deref(),
            Some("https://github.com/a-b/c.d_e/releases/latest/download/app.json")
        );
        for address in [
            "https://example.com/tool/app.json",
            "file:///tmp/tool/app.json",
        ] {
            assert_eq!(app_source_address(address).as_deref(), Some(address));
        }
        for none in [
            "",
            "textpen",
            "/textpen",
            "bateri/",
            "bateri/textpen/extra",
            "-bateri/textpen",
            "bateri-/textpen",
            "bate ri/textpen",
            "bateri/text pen",
            "bateri/..",
            "http://example.com/app.json",
            "https://",
            "file:/tmp/app.json",
            "ftp://example.com/app.json",
            "https://example.com/a b",
            " bateri/textpen",
        ] {
            assert_eq!(app_source_address(none), None, "{none:?}");
        }
        assert_eq!(
            app_source_address(&format!("{}/repo", "u".repeat(40))),
            None
        );
    }

    #[test]
    fn an_app_source_that_names_nothing_is_dropped_alone() {
        let (settings, diagnostic) = rejected(
            "[apps]\nsources = [\n  \"acme/tool\",\n  \"not a source\",\n  \"acme/tool\",\n  \
             \"https://github.com/acme/tool/releases/latest/download/app.json\",\n  \"other/tool\",\n]\n",
        );
        // The second spelling of an address already listed is the same entry.
        assert_eq!(settings.apps_sources, ["acme/tool", "other/tool"]);
        // A list with an entry gone is not the person's whole one: nothing is deleted for it.
        assert!(!settings.apps_sources_whole);
        assert!(clean("[apps]\nsources = [\"acme/tool\", \"acme/tool\"]\n").apps_sources_whole);
        assert_eq!(diagnostic.key, Some("apps.sources"));
        assert_eq!(diagnostic.line, Some(4));
        assert!(
            diagnostic.message.contains("\"not a source\""),
            "{diagnostic}"
        );
        assert!(diagnostic.message.ends_with("dropping it"), "{diagnostic}");
        // An entry that is not a string goes the same way.
        let (settings, diagnostic) = rejected("[apps]\nsources = [\"acme/tool\", 5]\n");
        assert_eq!(settings.apps_sources, ["acme/tool"]);
        assert!(!settings.apps_sources_whole);
        assert!(diagnostic.message.contains("is an integer"), "{diagnostic}");
    }

    #[test]
    fn a_wrong_kind_of_app_sources_keeps_the_given_list() {
        let current = Settings {
            apps_sources: vec!["acme/tool".to_owned()],
            ..Settings::default()
        };
        for (text, line) in [
            ("[apps]\nsources = \"acme/tool\"\n", Some(2)),
            ("[apps]\nsources = { a = 1 }\n", Some(2)),
        ] {
            let parsed = Settings::parse_keeping(text, &current).expect("parseable text");
            assert_eq!(parsed.settings.apps_sources, current.apps_sources, "{text}");
            assert!(!parsed.settings.apps_sources_whole, "{text}");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some("apps.sources"));
            assert_eq!(diagnostic.line, line);
            assert!(diagnostic.message.ends_with("keeping the previous list"));
        }
        // A section of the wrong type keeps it too; at startup the same text is the default.
        let parsed = Settings::parse_keeping("apps = 1\n", &current).expect("parseable");
        assert_eq!(parsed.settings.apps_sources, current.apps_sources);
        assert!(!parsed.settings.apps_sources_whole);
        let (settings, _) = rejected("[apps]\nsources = \"acme/tool\"\n");
        assert_eq!(settings.apps_sources, ["bateri/textpen"]);
    }

    #[test]
    fn the_program_that_opens_a_path_is_textpen_until_the_file_says_another() {
        assert_eq!(Settings::default().apps_open_with, "textpen");
        assert_eq!(clean("").apps_open_with, "textpen");
        // The section alone, and the other key of it, say nothing of it.
        assert_eq!(clean("[apps]\n").apps_open_with, "textpen");
        assert_eq!(clean("[apps]\nsources = []\n").apps_open_with, "textpen");
        assert_eq!(
            clean("[apps]\nopen_with = \"notes\"\n").apps_open_with,
            "notes"
        );
        // Written empty it is Nothing, which is not the default.
        assert_eq!(clean("[apps]\nopen_with = \"\"\n").apps_open_with, "");
        // Neither key changes the other.
        let both = clean("[apps]\nsources = [\"acme/tool\"]\nopen_with = \"tool\"\n");
        assert_eq!(both.apps_sources, ["acme/tool"]);
        assert_eq!(both.apps_open_with, "tool");
    }

    #[test]
    fn a_name_no_program_has_keeps_the_given_one_and_changes_nothing_else() {
        let current = Settings {
            apps_open_with: "notes".to_owned(),
            apps_sources: vec!["acme/tool".to_owned()],
            ..Settings::default()
        };
        for (value, line) in [
            ("\"Not A Name\"", Some(3)),
            ("\"-tool\"", Some(3)),
            ("\"a/b\"", Some(3)),
            ("\" \"", Some(3)),
            ("3", Some(3)),
            ("[\"textpen\"]", Some(3)),
        ] {
            let text = format!("[apps]\nsources = [\"other/tool\"]\nopen_with = {value}\n");
            let parsed = Settings::parse_keeping(&text, &current).expect("parseable text");
            assert_eq!(parsed.settings.apps_open_with, "notes", "{value}");
            // The key beside it is read as ever.
            assert_eq!(parsed.settings.apps_sources, ["other/tool"], "{value}");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some("apps.open_with"), "{value}");
            assert_eq!(diagnostic.line, line, "{value}");
            assert!(
                diagnostic.message.ends_with("keeping the previous value"),
                "{value}: {}",
                diagnostic.message
            );
        }
        // At startup the same text is the default.
        let (settings, _) = rejected("[apps]\nopen_with = \"Not A Name\"\n");
        assert_eq!(settings.apps_open_with, "textpen");
        // A section of the wrong type keeps it too.
        let parsed = Settings::parse_keeping("apps = 1\n", &current).expect("parseable");
        assert_eq!(parsed.settings.apps_open_with, "notes");
    }

    #[test]
    fn the_writer_of_open_with_writes_that_key_and_leaves_the_rest_of_the_file() {
        let text = "[apps]\n# mine\nsources = [\"acme/tool\"]\nfuture = 1\n";
        let edited = Settings::with_edit(text, &SettingsEdit::AppsOpenWith("tool".to_owned()))
            .expect("edits");
        assert!(edited.contains("# mine"), "{edited}");
        assert!(edited.contains("future = 1"), "{edited}");
        assert!(edited.contains("sources = [\"acme/tool\"]"), "{edited}");
        assert!(edited.contains("open_with = \"tool\""), "{edited}");
        let read = clean(&edited);
        assert_eq!(read.apps_open_with, "tool");
        assert_eq!(read.apps_sources, ["acme/tool"]);
        // Nothing is written as the empty text, not as a missing key.
        let nothing = Settings::with_edit(&edited, &SettingsEdit::AppsOpenWith(String::new()))
            .expect("edits");
        assert!(nothing.contains("open_with = \"\""), "{nothing}");
        assert_eq!(clean(&nothing).apps_open_with, "");
        // A file with no [apps] gets the section with the one key.
        let fresh = Settings::with_edit(
            "[font]\nsize = 14\n",
            &SettingsEdit::AppsOpenWith("x".to_owned()),
        )
        .expect("edits");
        assert_eq!(clean(&fresh).apps_open_with, "x");
    }

    #[test]
    fn the_program_that_opens_a_web_address_is_not_decided_until_the_file_says() {
        // No key, no section, an empty file: the person has not decided, which is not the system
        // browser (`""`) and not browserpen.
        assert_eq!(Settings::default().apps_open_links_with, None);
        assert_eq!(clean("").apps_open_links_with, None);
        assert_eq!(clean("[apps]\n").apps_open_links_with, None);
        assert_eq!(
            clean("[apps]\nopen_with = \"notes\"\n").apps_open_links_with,
            None
        );
        assert_eq!(
            clean("[apps]\nopen_links_with = \"browserpen\"\n")
                .apps_open_links_with
                .as_deref(),
            Some("browserpen")
        );
        // Written empty it is the system browser: decided.
        assert_eq!(
            clean("[apps]\nopen_links_with = \"\"\n")
                .apps_open_links_with
                .as_deref(),
            Some("")
        );
        // The two program keys do not change each other.
        let both = clean("[apps]\nopen_with = \"tool\"\nopen_links_with = \"web\"\n");
        assert_eq!(both.apps_open_with, "tool");
        assert_eq!(both.apps_open_links_with.as_deref(), Some("web"));
    }

    #[test]
    fn a_name_no_program_has_keeps_the_given_one_for_links_and_changes_nothing_else() {
        let current = Settings {
            apps_open_links_with: Some("browserpen".to_owned()),
            apps_open_with: "notes".to_owned(),
            ..Settings::default()
        };
        for value in [
            "\"Not A Name\"",
            "\"-tool\"",
            "\"a/b\"",
            "3",
            "[\"browserpen\"]",
        ] {
            let text = format!("[apps]\nopen_with = \"x\"\nopen_links_with = {value}\n");
            let parsed = Settings::parse_keeping(&text, &current).expect("parseable text");
            assert_eq!(
                parsed.settings.apps_open_links_with.as_deref(),
                Some("browserpen"),
                "{value}"
            );
            // The key beside it is read as ever.
            assert_eq!(parsed.settings.apps_open_with, "x", "{value}");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some("apps.open_links_with"), "{value}");
            assert_eq!(diagnostic.line, Some(3), "{value}");
        }
        // Nothing decided before stays undecided.
        let parsed = Settings::parse_keeping(
            "[apps]\nopen_links_with = \"Not A Name\"\n",
            &Settings::default(),
        )
        .expect("parseable");
        assert_eq!(parsed.settings.apps_open_links_with, None);
        // A section of the wrong type keeps what was.
        let parsed = Settings::parse_keeping("apps = 1\n", &current).expect("parseable");
        assert_eq!(
            parsed.settings.apps_open_links_with.as_deref(),
            Some("browserpen")
        );
    }

    #[test]
    fn the_writer_of_open_links_with_writes_that_key_and_leaves_the_rest_of_the_file() {
        let text = "[apps]\n# mine\nsources = [\"acme/tool\"]\nopen_with = \"tool\"\nfuture = 1\n";
        let edited = Settings::with_edit(
            text,
            &SettingsEdit::AppsOpenLinksWith("browserpen".to_owned()),
        )
        .expect("edits");
        assert!(edited.contains("# mine"), "{edited}");
        assert!(edited.contains("future = 1"), "{edited}");
        assert!(edited.contains("open_with = \"tool\""), "{edited}");
        assert!(
            edited.contains("open_links_with = \"browserpen\""),
            "{edited}"
        );
        let read = clean(&edited);
        assert_eq!(read.apps_open_links_with.as_deref(), Some("browserpen"));
        assert_eq!(read.apps_open_with, "tool");
        assert_eq!(read.apps_sources, ["acme/tool"]);
        // The system browser is written as the empty text, which is a decision; not as a missing key.
        let own = Settings::with_edit(&edited, &SettingsEdit::AppsOpenLinksWith(String::new()))
            .expect("edits");
        assert!(own.contains("open_links_with = \"\""), "{own}");
        assert_eq!(clean(&own).apps_open_links_with.as_deref(), Some(""));
        // A file with no [apps] gets the section with the one key.
        let fresh = Settings::with_edit(
            "[font]\nsize = 14\n",
            &SettingsEdit::AppsOpenLinksWith("x".to_owned()),
        )
        .expect("edits");
        assert_eq!(clean(&fresh).apps_open_links_with.as_deref(), Some("x"));
    }

    #[test]
    fn a_remote_hosts_change_is_its_own_field() {
        let before = clean("");
        let after = clean("[remote]\nhosts = [{ host = \"prod\", mark = \"production\" }]\n");
        assert_eq!(
            before.changes(&after),
            Changes {
                remote: true,
                ..Changes::default()
            }
        );
        assert_eq!(after.changes(&after), Changes::default());
    }

    #[test]
    fn theme_write_keeps_remote_hosts_comments_and_unknown_keys() {
        // Every path that writes to the file leaves `[remote]`, its comment
        // and a key we don't recognize in place.
        let text = "[remote]\n# prod kırmızı\nhosts = [\n  { host = \"prod\", mark = \"production\" }, # canlı\n]\nfuture = 1\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert!(written.starts_with(text), "{written}");
        let settings = clean(&written);
        assert_eq!(
            settings.remote_hosts,
            [host_rule("prod", HostMark::Production)]
        );
        assert_eq!(settings.theme, "paper");
    }

    #[test]
    fn unknown_keys_and_sections_are_silent() {
        // A later set's keys mustn't produce a diagnostic today: `intensity` and
        // `speed` are in the reference's `[motion]` section, not ours (out of
        // scope; `keypress` was later recognized and served as the witness).
        let text = "\
future = true
[terminal]
scrollback = 42
shape = \"block\"
[motion]
speed = \"brisk\"
intensity = 0.5
[font]
line_height = 1.2
";
        let settings = clean(text);
        assert_eq!(settings.scrollback, 42);
        assert_eq!(settings.cursor_motion, CursorMotion::Spring);
    }

    #[test]
    fn unparseable_text_is_a_separate_result() {
        let err = Settings::parse("[terminal]\nscrollback = \n").expect_err("invalid TOML");
        assert_eq!(err.key, None);
        assert_eq!(err.line, Some(2));
        assert!(err.message.starts_with("invalid TOML: "), "{err}");
        // The diagnostic is a single line with no "expected" list: the subtitle is
        // drawn on the same line as the title.
        assert!(!err.to_string().contains('\n'), "{err}");
        assert!(!err.message.contains("expected"), "{err}");

        assert!(Settings::parse("[terminal").is_err());
        // A number exceeding TOML's integer limit can't be clamped to the ceiling:
        // the value can't be read at all and the document drops
        // (`docs/SETTINGS.md`).
        assert!(Settings::parse("[terminal]\nscrollback = 99999999999999999999\n").is_err());
    }

    #[test]
    fn theme_write_keeps_every_other_byte() {
        // The user's file: comments, blank lines, key order, a key and section we
        // don't recognize, the comment next to a value. Choosing a theme from the
        // menu changes only the value.
        let text = "\
# my settings

[terminal]
scrollback = 500  # plenty
shape = \"block\"

[appearance]
# picked by hand
theme = \"system\"   # follows macOS
light_theme = \"paper\"
dark_theme = \"ink\"
future = true

[motion]
cursor = \"spring\"
";
        let written = Settings::with_theme(text, "bateri").expect("writable text");
        assert_eq!(
            written,
            text.replace("theme = \"system\"", "theme = \"bateri\"")
        );
        // The pair is in place: returning to `"system"` brings it back.
        let settings = clean(&written);
        assert_eq!(
            (
                settings.theme.as_str(),
                settings.light_theme.as_str(),
                settings.dark_theme.as_str(),
                settings.scrollback
            ),
            ("bateri", "paper", "ink", 500)
        );
        assert_eq!(
            Settings::with_theme(&written, SYSTEM_THEME).expect("writable text"),
            text
        );
    }

    #[test]
    fn theme_write_adds_what_is_missing() {
        // No section: appended at the end, what comes before stays the same.
        let text = "[terminal]\nscrollback = 5\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert_eq!(
            written,
            format!("{text}\n[appearance]\ntheme = \"paper\"\n")
        );
        assert_eq!(clean(&written).theme, "paper");

        // Empty text.
        assert_eq!(
            Settings::with_theme("", "paper").expect("writable text"),
            "[appearance]\ntheme = \"paper\"\n"
        );

        // Section present, key missing: inside the section, before the next section.
        let text = "[appearance]\ndark_theme = \"ink\"\n\n[font]\nsize = 14\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert_eq!(
            written,
            "[appearance]\ndark_theme = \"ink\"\ntheme = \"paper\"\n\n[font]\nsize = 14\n"
        );
    }

    #[test]
    fn theme_write_leaves_trailing_comments_where_they_were() {
        // A code-review finding: a comment at the end of the document is the
        // document's tail in `toml_edit`, the new section was being added **in
        // front of** it. The line of a user who uncommented it would become
        // `appearance.family` and be silently ignored.
        let text = "[font]\nsize = 14\n# family = \"Menlo\"\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert_eq!(
            written,
            format!("{text}\n[appearance]\ntheme = \"paper\"\n")
        );
        let uncommented = written.replace("# family", "family");
        assert_eq!(clean(&uncommented).font.family.as_deref(), Some("Menlo"));
    }

    #[test]
    fn theme_write_keeps_crlf_line_endings() {
        // A code-review finding: `toml_edit` writes line endings as LF; a single
        // theme selection would show the whole file as changed in a dotfile
        // repository.
        let text = "[appearance]\r\ntheme = \"a\"  # c\r\n\r\n[font]\r\nsize = 14\r\n";
        assert_eq!(
            Settings::with_theme(text, "paper").expect("writable text"),
            text.replace("\"a\"", "\"paper\"")
        );
        // The added section too with the file's line ending.
        assert_eq!(
            Settings::with_theme("[font]\r\nsize = 14\r\n", "paper").expect("writable text"),
            "[font]\r\nsize = 14\r\n\r\n[appearance]\r\ntheme = \"paper\"\r\n"
        );
        // A code-review finding: `toml_edit` leaves the `\r\n` inside a
        // multi-line string raw; the conversion turned it into `\r\r\n` and left the
        // file invalid. The result is parseable and the text is the same.
        let text = "[appearance]\r\ntheme = \"a\"\r\n[notes]\r\nnote = \"\"\"x\r\ny\"\"\"\r\n";
        let written = Settings::with_theme(text, "paper").expect("writable text");
        assert_eq!(written, text.replace("\"a\"", "\"paper\""));
        assert_eq!(clean(&written).theme, "paper");
    }

    #[test]
    fn theme_write_keeps_the_way_the_section_is_written() {
        for (text, expected) in [
            // An inline table stays inline.
            (
                "appearance = { theme = \"a\", dark_theme = \"ink\" }\n",
                "appearance = { theme = \"paper\", dark_theme = \"ink\" }\n",
            ),
            // A dotted key stays dotted.
            (
                "appearance.theme = \"a\"\n",
                "appearance.theme = \"paper\"\n",
            ),
            // In place of a value of a type that isn't accepted: the user chose a
            // theme.
            (
                "[appearance]\ntheme = 3 # oops\n",
                "[appearance]\ntheme = \"paper\" # oops\n",
            ),
        ] {
            let written = Settings::with_theme(text, "paper").expect("writable text");
            assert_eq!(written, expected);
            assert_eq!(clean(&written).theme, "paper", "{text}");
        }
        // An `[appearance]` with only a subsection written: the result is still
        // read.
        let written =
            Settings::with_theme("[appearance.extra]\nx = 1\n", "paper").expect("writable text");
        assert_eq!(clean(&written).theme, "paper", "{written}");
    }

    #[test]
    fn theme_write_refuses_what_it_would_destroy() {
        // Text that can't be parsed: no text is **produced**, the user's
        // half-finished work isn't overwritten.
        let err =
            Settings::with_theme("[appearance]\ntheme = \"a\n", "paper").expect_err("invalid");
        assert_eq!((err.key, err.line), (None, Some(2)));
        assert!(err.message.starts_with("invalid TOML: "), "{err}");

        // An `appearance` that isn't a section: writing a table in its place would
        // delete the value.
        for text in ["appearance = 1\n", "[[appearance]]\ntheme = \"a\"\n"] {
            let err = Settings::with_theme(text, "paper").expect_err("not a section");
            assert_eq!(err.key, Some("appearance"), "{text}");
            assert!(err.message.contains("must be a section"), "{err}");
        }
        // A `theme` that is a table: writing a value in its place would delete the
        // subtable — both spellings (a code-review finding: the inline form was
        // getting through).
        for text in [
            "[appearance.theme]\nx = 1\n",
            "[appearance]\ntheme = { light = \"paper\" }\n",
        ] {
            let err = Settings::with_theme(text, "paper").expect_err("theme is a section");
            assert_eq!(err.key, Some("appearance.theme"), "{text}");
            assert!(err.message.contains("found a section"), "{err}");
        }
    }

    /// The test's oracle: applies the edit to `Settings` **by hand**, independent
    /// of the write path. Decimals at two digits (the write path's promise).
    fn applied(mut settings: Settings, edit: &SettingsEdit) -> Settings {
        let two = |value: f64| (value * 100.0).round() / 100.0;
        match edit.clone() {
            SettingsEdit::Scrollback(lines) => settings.scrollback = lines,
            SettingsEdit::Cursor(shape) => settings.cursor = shape,
            SettingsEdit::CursorBlink(blink) => settings.cursor_blink = blink,
            SettingsEdit::CursorRadius(ratio) => settings.caret.radius_ratio = two(ratio),
            SettingsEdit::CursorGlow(glow) => settings.caret.glow = two(glow),
            SettingsEdit::CursorUnfocused(unfocused) => settings.caret.unfocused = unfocused,
            SettingsEdit::BlinkInterval(seconds) => settings.blink_interval = two(seconds),
            SettingsEdit::ConfirmClose(confirm) => settings.confirm_close = confirm,
            SettingsEdit::RestoreWindows(restore) => settings.restore_windows = restore,
            SettingsEdit::KeepRunning(keep) => settings.keep_running = keep,
            SettingsEdit::CommandLevel(level) => settings.commands_level = level,
            SettingsEdit::AgentsClaudeIntegration(on) => settings.agents_claude_integration = on,
            SettingsEdit::AgentsClaudeSkill(on) => settings.agents_claude_skill = on,
            SettingsEdit::FeedbackHaptics(on) => settings.feedback_haptics = on,
            SettingsEdit::FeedbackSounds(on) => settings.feedback_sounds = on,
            SettingsEdit::FeedbackApps(on) => settings.feedback_apps = on,
            SettingsEdit::Scrollbar(scrollbar) => settings.scrollbar = scrollbar,
            SettingsEdit::Theme(name) => settings.theme = name,
            SettingsEdit::LightTheme(name) => settings.light_theme = name,
            SettingsEdit::DarkTheme(name) => settings.dark_theme = name,
            SettingsEdit::ContentEdge(edge) => settings.content_edge = edge,
            SettingsEdit::MinimumContrast(ratio) => settings.minimum_contrast = two(ratio),
            SettingsEdit::DimUnfocusedSplits(on) => settings.dim_unfocused_splits = on,
            SettingsEdit::FocusFrame(on) => settings.focus_frame = on,
            SettingsEdit::SplitStyle(style) => settings.split_style = style,
            SettingsEdit::TabDetails(details) => settings.tab_details = details,
            SettingsEdit::MinimizedPanes(place) => settings.minimized_panes = place,
            SettingsEdit::ResizeInSteps(on) => settings.resize_in_steps = on,
            SettingsEdit::TabIcons(on) => settings.tab_icons = on,
            SettingsEdit::IconColors(colors) => settings.tab_icon_colors = colors,
            SettingsEdit::TabRunning(running) => settings.tab_running = running,
            SettingsEdit::TabPosition(position) => settings.tab_position = position,
            SettingsEdit::FontFamily(name) => {
                settings.font.family = (!name.is_empty()).then_some(name);
            }
            SettingsEdit::FontSize(size) => settings.font.size = two(size),
            SettingsEdit::LineHeight(height) => settings.font.line_height = two(height),
            SettingsEdit::LetterSpacing(spacing) => settings.font.letter_spacing = two(spacing),
            SettingsEdit::FontSmoothing(on) => settings.font.smoothing = on,
            SettingsEdit::Osc52(mode) => settings.osc52 = mode,
            SettingsEdit::CursorMotion(motion) => settings.cursor_motion = motion,
            SettingsEdit::ReduceMotion(reduce) => settings.reduce_motion = reduce,
            SettingsEdit::SmoothScroll(smooth) => settings.smooth_scroll = smooth,
            SettingsEdit::ScrollBounce(bounce) => settings.scroll_bounce = bounce,
            SettingsEdit::Keypress(keypress) => settings.keypress = keypress,
            SettingsEdit::Erase(erase) => settings.erase = erase,
            SettingsEdit::DockArrival(arrival) => settings.dock_arrival = arrival,
            SettingsEdit::ShellIntegration(integration) => {
                settings.shell_integration = integration;
            }
            SettingsEdit::ShellCompletionList(on) => settings.shell_completion_list = on,
            SettingsEdit::ShellPorts(on) => settings.shell_ports = on,
            SettingsEdit::ShellPythonEnv(on) => settings.shell_python_env = on,
            SettingsEdit::ShellNodeVersion(on) => settings.shell_node_version = on,
            // The oracle is right only from an empty list: both of `every_edit`'s
            // texts carry `hosts = []`. The filled list's rule is in its own test.
            SettingsEdit::RemoteHostMark {
                host,
                mark,
                subject,
            } => settings.remote_hosts.insert(
                0,
                HostRule {
                    pattern: subject.name(&host).to_owned(),
                    mark: Some(mark),
                    integration: None,
                    commands: None,
                    profiles: None,
                },
            ),
            SettingsEdit::RemoteHostIntegration { host, on } => settings.remote_hosts.insert(
                0,
                HostRule {
                    pattern: bare_host(&host).to_owned(),
                    mark: None,
                    integration: Some(on),
                    commands: None,
                    profiles: None,
                },
            ),
            SettingsEdit::RemoteIntegration(mode) => settings.remote_integration = mode,
            SettingsEdit::RemoteIntegrationUpdated => {}
            SettingsEdit::AppsSources(sources) => settings.apps_sources = sources,
            SettingsEdit::AppsOpenWith(name) => settings.apps_open_with = name,
            SettingsEdit::AppsOpenLinksWith(name) => settings.apps_open_links_with = Some(name),
            SettingsEdit::DownloadDir(path) => settings.remote_files.download_dir = path,
            SettingsEdit::DownloadConflict(conflict) => {
                settings.remote_files.download_conflict = conflict;
            }
            SettingsEdit::DownloadNotify(on) => settings.remote_files.download_notify = on,
            SettingsEdit::RemoteStats(mode) => settings.remote_stats.mode = mode,
            SettingsEdit::StatsInterval(seconds) => settings.remote_stats.interval = seconds,
            SettingsEdit::HotkeyDepth(percent) => settings.hotkey_window.depth = percent,
            SettingsEdit::HotkeySpan(percent) => settings.hotkey_window.span = percent,
            SettingsEdit::HotkeyShortcut(shortcut) => settings.hotkey_window.shortcut = shortcut,
            SettingsEdit::HotkeyPosition(position) => settings.hotkey_window.position = position,
            SettingsEdit::HotkeyScreen(screen) => settings.hotkey_window.screen = screen,
            SettingsEdit::HotkeySpaces(spaces) => settings.hotkey_window.spaces = spaces,
            SettingsEdit::HotkeyHideOnClickAway(on) => {
                settings.hotkey_window.hide_on_click_away = on;
            }
            SettingsEdit::HotkeyAnimate(on) => settings.hotkey_window.animate = on,
            SettingsEdit::Shortcut { name, shortcuts } => {
                settings.keys.retain(|entry| entry.name != name);
                if let Some(shortcuts) = shortcuts {
                    settings.keys.push(KeyEntry {
                        name,
                        shortcuts,
                        line: None,
                    });
                }
            }
            SettingsEdit::DefaultShortcuts { names } => {
                settings.keys.retain(|entry| !names.contains(&entry.name));
            }
            SettingsEdit::FontFeature { family, tag, on } => {
                let family = family.trim().to_lowercase();
                match on {
                    Some(on) => {
                        settings
                            .font
                            .features
                            .entry(family)
                            .or_default()
                            .insert(tag, on);
                    }
                    None => {
                        if let Some(tags) = settings.font.features.get_mut(&family) {
                            tags.remove(&tag);
                            if tags.is_empty() {
                                settings.font.features.remove(&family);
                            }
                        }
                    }
                }
            }
        }
        settings
    }

    /// A non-default value from every key — every variant at least once;
    /// `FontFamily` twice, because an empty string means "the default family".
    fn every_edit() -> Vec<SettingsEdit> {
        vec![
            SettingsEdit::Scrollback(2500),
            SettingsEdit::Cursor(CaretShape::Beam),
            SettingsEdit::CursorBlink(CursorBlink::Auto),
            // Rounded to two digits: 0.123 → 0.12.
            SettingsEdit::CursorRadius(0.123),
            SettingsEdit::CursorGlow(2.5),
            SettingsEdit::CursorUnfocused(UnfocusedCaret::Solid),
            SettingsEdit::BlinkInterval(0.75),
            SettingsEdit::ConfirmClose(ConfirmClose::Always),
            SettingsEdit::RestoreWindows(RestoreWindows::Layout),
            SettingsEdit::KeepRunning(KeepRunning::Quit),
            SettingsEdit::AgentsClaudeIntegration(false),
            SettingsEdit::AgentsClaudeSkill(true),
            SettingsEdit::Scrollbar(Scrollbar::Always),
            SettingsEdit::Theme("paper".to_owned()),
            SettingsEdit::LightTheme("paper".to_owned()),
            SettingsEdit::DarkTheme("ink".to_owned()),
            SettingsEdit::ContentEdge(ContentEdge::Cut),
            SettingsEdit::MinimumContrast(4.5),
            SettingsEdit::DimUnfocusedSplits(true),
            SettingsEdit::FocusFrame(true),
            SettingsEdit::SplitStyle(SplitStyle::Lines),
            SettingsEdit::TabDetails(TabDetails::Always),
            SettingsEdit::MinimizedPanes(MinimizedPanes::TopRight),
            SettingsEdit::ResizeInSteps(true),
            SettingsEdit::TabIcons(false),
            SettingsEdit::IconColors(IconColors::Brand),
            SettingsEdit::TabRunning(TabRunning::Breathe),
            SettingsEdit::TabPosition(TabPosition::Side),
            SettingsEdit::FontFamily("Menlo".to_owned()),
            SettingsEdit::FontFamily(String::new()),
            SettingsEdit::FontSize(14.5),
            SettingsEdit::LineHeight(1.25),
            SettingsEdit::LetterSpacing(1.3),
            SettingsEdit::FontSmoothing(true),
            SettingsEdit::Osc52(Osc52::Off),
            SettingsEdit::CursorMotion(CursorMotion::Ease),
            SettingsEdit::ReduceMotion(ReduceMotion::On),
            SettingsEdit::SmoothScroll(SmoothScroll::Off),
            SettingsEdit::ScrollBounce(ScrollBounce::On),
            SettingsEdit::Keypress(Keypress::Off),
            SettingsEdit::Erase(Erase::Off),
            SettingsEdit::DockArrival(DockArrival::Dust),
            SettingsEdit::ShellIntegration(ShellIntegration::Blocks),
            SettingsEdit::RemoteHostMark {
                host: "deploy@prod".to_owned(),
                mark: HostMark::Production,
                subject: MarkSubject::Host,
            },
            SettingsEdit::RemoteHostMark {
                host: "kubernetes-admin@kubernetes".to_owned(),
                mark: HostMark::Staging,
                subject: MarkSubject::Whole,
            },
            SettingsEdit::RemoteHostIntegration {
                host: "deploy@vm".to_owned(),
                on: false,
            },
            SettingsEdit::RemoteIntegration(RemoteIntegration::Off),
            SettingsEdit::AppsSources(vec![
                "acme/tool".to_owned(),
                "https://example.com/tool/app.json".to_owned(),
            ]),
            SettingsEdit::AppsOpenWith("notes".to_owned()),
            SettingsEdit::AppsOpenWith(String::new()),
            SettingsEdit::AppsOpenLinksWith("browserpen".to_owned()),
            SettingsEdit::AppsOpenLinksWith(String::new()),
            SettingsEdit::ShellCompletionList(false),
            SettingsEdit::ShellPorts(false),
            SettingsEdit::ShellPythonEnv(false),
            SettingsEdit::ShellNodeVersion(false),
            SettingsEdit::DownloadDir("~/Desktop".to_owned()),
            SettingsEdit::DownloadConflict(DownloadConflict::KeepBoth),
            SettingsEdit::DownloadNotify(false),
            SettingsEdit::RemoteStats(RemoteStatsMode::Numbers),
            SettingsEdit::StatsInterval(10),
            // The removing edits are not here: they delete a line, and this list's
            // consumers ask for one line changed or added.
            SettingsEdit::Shortcut {
                name: "copy_last_output".to_owned(),
                shortcuts: Some(vec![Shortcut::parse("shift+cmd+o").expect("a shortcut")]),
            },
            SettingsEdit::Shortcut {
                name: "show_next_tab".to_owned(),
                shortcuts: Some(vec![
                    Shortcut::parse("shift+cmd+]").expect("a shortcut"),
                    Shortcut::parse("ctrl+tab").expect("a shortcut"),
                ]),
            },
            SettingsEdit::Shortcut {
                name: "show_all_tabs".to_owned(),
                shortcuts: Some(Vec::new()),
            },
        ]
    }

    fn marked(text: &str, host: &str, mark: HostMark) -> String {
        marked_as(text, host, mark, MarkSubject::Host)
    }

    fn marked_as(text: &str, host: &str, mark: HostMark, subject: MarkSubject) -> String {
        let edit = SettingsEdit::RemoteHostMark {
            host: host.to_owned(),
            mark,
            subject,
        };
        Settings::with_edit(text, &edit).expect("writable text")
    }

    #[test]
    fn marking_a_host_creates_the_list() {
        // Empty file: the section and key are born; the pattern is without `user@`.
        assert_eq!(
            marked("", "deploy@prod", HostMark::Production),
            "[remote]\nhosts = [{ host = \"prod\", mark = \"production\" }]\n"
        );
        // Section present, key missing.
        assert_eq!(
            marked("[remote]\nfuture = 1\n", "vm", HostMark::Staging),
            "[remote]\nfuture = 1\nhosts = [{ host = \"vm\", mark = \"staging\" }]\n"
        );
        // At the start of a single-line array, with a space after the comma.
        assert_eq!(
            marked(
                "[remote]\nhosts = [{ host = \"a\", mark = \"staging\" }]\n",
                "b",
                HostMark::Development
            ),
            "[remote]\nhosts = [{ host = \"b\", mark = \"development\" }, \
             { host = \"a\", mark = \"staging\" }]\n"
        );
    }

    fn sourced(text: &str, sources: &[&str]) -> String {
        let edit = SettingsEdit::AppsSources(sources.iter().map(|s| (*s).to_owned()).collect());
        Settings::with_edit(text, &edit).expect("writable text")
    }

    #[test]
    fn the_apps_list_is_written_whole_and_reads_back() {
        // The key is born with its section; a short list is one line.
        assert_eq!(
            sourced("", &["acme/tool"]),
            "[apps]\nsources = [\"acme/tool\"]\n"
        );
        // An emptied list is written, not removed: the file's list is the list.
        assert_eq!(
            sourced("[apps]\nsources = [\"acme/tool\"] # mine\n", &[]),
            "[apps]\nsources = [] # mine\n"
        );
        // A longer one is a line each, the way the template's own lists are.
        let long = sourced(
            "[apps]\nfuture = 1\n",
            &[
                "bateri/textpen",
                "acme/tool",
                "https://example.com/tool/app.json",
            ],
        );
        assert_eq!(
            long,
            "[apps]\nfuture = 1\nsources = [\n  \"bateri/textpen\",\n  \"acme/tool\",\n  \
             \"https://example.com/tool/app.json\",\n]\n"
        );
        assert_eq!(
            clean(&long).apps_sources,
            [
                "bateri/textpen",
                "acme/tool",
                "https://example.com/tool/app.json"
            ]
        );
        // A list of the wrong kind is replaced; the rest of the file is kept.
        assert_eq!(
            sourced("[apps]\nsources = \"acme/tool\"\n", &["acme/tool"]),
            "[apps]\nsources = [\"acme/tool\"]\n"
        );
    }

    fn integrated(text: &str, host: &str, on: bool) -> String {
        let edit = SettingsEdit::RemoteHostIntegration {
            host: host.to_owned(),
            on,
        };
        Settings::with_edit(text, &edit).expect("writable text")
    }

    #[test]
    fn host_integration_creates_the_list() {
        // Empty file: an `integration`-only entry, the pattern without `user@`.
        assert_eq!(
            integrated("", "deploy@prod", false),
            "[remote]\nhosts = [{ host = \"prod\", integration = false }]\n"
        );
        // Section present, key missing; the general key stays as written.
        assert_eq!(
            integrated("[remote]\nintegration = true\n", "vm", false),
            "[remote]\nintegration = true\nhosts = [{ host = \"vm\", integration = false }]\n"
        );
    }

    #[test]
    fn host_integration_changes_the_own_entry_in_place() {
        // A mark-only entry gets `integration` beside its mark; comments, the
        // unknown key and the order stay; the mark is not touched.
        let text = "# top\n[remote]\n# prod is red\nhosts = [\n  \
                    { host = \"db\", mark = \"staging\" }, # data\n  \
                    { host = \"prod\", mark = \"production\" }, # prod\n]\nfuture = 1\n";
        let written = integrated(text, "deploy@PROD", true);
        assert_eq!(
            written,
            text.replace(
                "{ host = \"prod\", mark = \"production\" }",
                "{ host = \"prod\", mark = \"production\", integration = true }"
            )
        );
        let settings = clean(&written);
        assert_eq!(
            settings.integration_for("deploy@prod"),
            RemoteIntegration::Auto
        );
        assert_eq!(
            host_mark(&settings.remote_hosts, "prod"),
            HostMark::Production
        );
        // A written value flips in place, its comment kept.
        let flipped = integrated(&written, "prod", false);
        assert_eq!(
            flipped,
            text.replace(
                "{ host = \"prod\", mark = \"production\" }",
                "{ host = \"prod\", mark = \"production\", integration = false }"
            )
        );
        // The same choice again is a no-op: the text is returned as it is.
        assert_eq!(integrated(&flipped, "prod", false), flipped);
    }

    #[test]
    fn host_integration_goes_first_past_a_glob_and_never_breaks_the_list() {
        // A glob in front decides the host's integration: the in-place edit
        // wouldn't take, so an `integration`-only entry goes to the start. The
        // shadowed exact entries lose `integration`: the one with a mark keeps
        // it, the one with nothing else is deleted (an empty entry would reject
        // the whole list).
        let text = "[remote]\nhosts = [{ host = \"*\", integration = false }, \
                    { host = \"vm\", mark = \"staging\", integration = false }, \
                    { host = \"vm\", integration = false }]\n";
        let written = integrated(text, "vm", true);
        assert_eq!(
            written,
            "[remote]\nhosts = [{ host = \"vm\", integration = true }, \
             { host = \"*\", integration = false }, \
             { host = \"vm\", mark = \"staging\" }]\n"
        );
        let settings = clean(&written);
        assert_eq!(settings.integration_for("vm"), RemoteIntegration::Auto);
        assert_eq!(settings.integration_for("other"), RemoteIntegration::Off);
        assert_eq!(host_mark(&settings.remote_hosts, "vm"), HostMark::Staging);
    }

    #[test]
    fn host_integration_keeps_the_array_of_tables() {
        let text = "[remote]\n# first\n[[remote.hosts]]\nhost = \"prod\"\nmark = \"production\"\n";
        // In place: the entry gets the line.
        assert_eq!(
            integrated(text, "prod", true),
            "[remote]\n# first\n[[remote.hosts]]\nhost = \"prod\"\nmark = \"production\"\n\
             integration = true\n"
        );
        // Behind a glob: a new first section takes the comment above the old one.
        let text = "[remote]\n# first\n[[remote.hosts]]\nhost = \"*\"\nintegration = false\n\n\
                    [[remote.hosts]]\nhost = \"vm\"\nintegration = false\n";
        let written = integrated(text, "vm", true);
        assert_eq!(
            written,
            "[remote]\n# first\n[[remote.hosts]]\nhost = \"vm\"\nintegration = true\n\n\
             [[remote.hosts]]\nhost = \"*\"\nintegration = false\n"
        );
        assert_eq!(
            clean(&written).integration_for("vm"),
            RemoteIntegration::Auto
        );
    }

    #[test]
    fn host_integration_keeps_an_entry_with_unknown_keys() {
        // An `integration`-only entry with a key we don't know stays untouched
        // (a code-review finding): deleting it would drop the key, stripping
        // it would leave an entry the parser rejects with the whole list.
        let text = "[remote]\nhosts = [{ host = \"*\", integration = false }, \
                    { host = \"vm\", integration = false, note = \"lab box\" }]\n";
        let written = integrated(text, "vm", true);
        assert_eq!(
            written,
            "[remote]\nhosts = [{ host = \"vm\", integration = true }, \
             { host = \"*\", integration = false }, \
             { host = \"vm\", integration = false, note = \"lab box\" }]\n"
        );
        assert_eq!(
            clean(&written).integration_for("vm"),
            RemoteIntegration::Auto
        );
    }

    #[test]
    fn host_integration_and_mark_leave_each_other_alone() {
        // Toggle then mark: the mark goes in place, the integration stays.
        let text = integrated("", "prod", true);
        let both = marked(&text, "prod", HostMark::Production);
        assert_eq!(
            both,
            "[remote]\nhosts = [{ host = \"prod\", integration = true, mark = \"production\" }]\n"
        );
        let settings = clean(&both);
        assert_eq!(
            settings.integration_for("prod"),
            RemoteIntegration::Auto,
            "the entry decides"
        );
        assert_eq!(
            host_mark(&settings.remote_hosts, "prod"),
            HostMark::Production
        );
        // Mark then toggle: the integration goes in place, the mark stays.
        let text = marked("", "prod", HostMark::Production);
        let settings = clean(&integrated(&text, "prod", true));
        assert_eq!(settings.integration_for("prod"), RemoteIntegration::Auto);
        assert_eq!(
            host_mark(&settings.remote_hosts, "prod"),
            HostMark::Production
        );
    }

    #[test]
    fn host_integration_refuses_what_it_cannot_read() {
        for text in [
            "[remote\n",
            "[remote]\nhosts = [{ host = \"a\" }]\n",
            "remote = 1\n",
        ] {
            let edit = SettingsEdit::RemoteHostIntegration {
                host: "a".to_owned(),
                on: false,
            };
            assert!(Settings::with_edit(text, &edit).is_err(), "{text}");
        }
    }

    #[test]
    fn marking_a_host_keeps_the_list_as_written() {
        // Comments, the unknown key and the user's order are in place.
        let text = "# üst\n[remote]\n# prod kırmızı\nhosts = [\n  \
                    { host = \"db\", mark = \"staging\" }, # veri\n  \
                    { host = \"prod-*\", mark = \"production\" },\n]\nfuture = 1\n";
        // An equal pattern (case insensitive) changes in place, the order is kept.
        assert_eq!(
            marked(text, "root@DB", HostMark::Development),
            text.replace("mark = \"staging\"", "mark = \"development\"")
        );
        // The new host at the start, with the array's indentation.
        assert_eq!(
            marked(text, "cache", HostMark::Production),
            text.replace(
                "hosts = [\n",
                "hosts = [\n  { host = \"cache\", mark = \"production\" },\n"
            )
        );
        // None deletes the exact entry; if no glob matches nothing else is written.
        let removed = marked(text, "db", HostMark::None);
        assert_eq!(clean(&removed).remote_hosts.len(), 1, "{removed}");
        assert!(removed.contains("# prod kırmızı") && removed.contains("future = 1"));
        assert!(!removed.contains("\"db\""), "{removed}");
        // The chosen one is already the current resolution (even if it comes from a
        // glob): the text is unchanged.
        assert_eq!(marked(text, "db", HostMark::Staging), text);
        assert_eq!(marked(text, "prod-web", HostMark::Production), text);
        assert_eq!(marked(text, "vm", HostMark::None), text);
    }

    #[test]
    fn marking_a_host_beats_the_globs_in_front() {
        let resolved = |text: &str, host: &str| host_mark(&clean(text).remote_hosts, host);
        let globs = "[remote]\nhosts = [\n  { host = \"prod-*\", mark = \"production\" },\n]\n";
        // None leaves a host caught by a glob unmarked: `none` at the start.
        let none = marked(globs, "prod-canary", HostMark::None);
        assert_eq!(
            none,
            "[remote]\nhosts = [\n  { host = \"prod-canary\", mark = \"none\" },\n  \
             { host = \"prod-*\", mark = \"production\" },\n]\n"
        );
        assert_eq!(resolved(&none, "prod-canary"), HostMark::None);
        assert_eq!(resolved(&none, "prod-web"), HostMark::Production);
        // An exact entry with a glob in front of it would be ineffective if changed
        // in place: it is moved to the start.
        let behind = "[remote]\nhosts = [\n  { host = \"*\", mark = \"development\" },\n  \
                      { host = \"db\", mark = \"production\" },\n]\n";
        let moved = marked(behind, "db", HostMark::Staging);
        assert_eq!(
            moved,
            "[remote]\nhosts = [\n  { host = \"db\", mark = \"staging\" },\n  \
             { host = \"*\", mark = \"development\" },\n]\n"
        );
        // A glob with `user@`: the pattern without `user@` that None writes gets
        // past it.
        let user = "[remote]\nhosts = [{ host = \"root@*\", mark = \"staging\" }]\n";
        let none = marked(user, "root@db", HostMark::None);
        assert_eq!(resolved(&none, "root@db"), HostMark::None);
        assert_eq!(resolved(&none, "root@web"), HostMark::Staging);
    }

    #[test]
    fn marking_a_whole_name_writes_all_of_it() {
        let context = "kubernetes-admin@kubernetes";
        let whole = |text: &str, mark| marked_as(text, context, mark, MarkSubject::Whole);
        let resolved =
            |text: &str| subject_mark(&clean(text).remote_hosts, context, MarkSubject::Whole);
        assert_eq!(
            whole("", HostMark::Production),
            "[remote]\nhosts = [{ host = \"kubernetes-admin@kubernetes\", mark = \"production\" }]\n"
        );
        // The ssh host `kubernetes`'s entry is another name's: it is not
        // rewritten, the context's own goes before it.
        let ssh = "[remote]\nhosts = [{ host = \"kubernetes\", mark = \"development\" }]\n";
        let written = whole(ssh, HostMark::Staging);
        assert_eq!(
            written,
            "[remote]\nhosts = [{ host = \"kubernetes-admin@kubernetes\", mark = \"staging\" }, \
             { host = \"kubernetes\", mark = \"development\" }]\n"
        );
        assert_eq!(resolved(&written), HostMark::Staging);
        assert_eq!(
            host_mark(&clean(&written).remote_hosts, "deploy@kubernetes"),
            HostMark::Development,
            "the ssh host keeps its mark"
        );
        // Its own entry changes in place; None deletes it.
        assert_eq!(
            whole(&written, HostMark::Production),
            written.replace("\"staging\"", "\"production\"")
        );
        assert_eq!(
            clean(&whole(&written, HostMark::None)).remote_hosts,
            clean(ssh).remote_hosts
        );
        // A glob over every context: None writes the whole name's `none`.
        let glob = "[remote]\nhosts = [{ host = \"*@kubernetes\", mark = \"production\" }]\n";
        let none = whole(glob, HostMark::None);
        assert_eq!(resolved(&none), HostMark::None);
        assert!(none.contains("{ host = \"kubernetes-admin@kubernetes\", mark = \"none\" }"));
    }

    #[test]
    fn marking_a_host_in_an_array_of_sections() {
        let text = "[[remote.hosts]]\nhost = \"db\"\nmark = \"staging\" # veri\n\n\
                    [[remote.hosts]]\nhost = \"prod-*\"\nmark = \"production\"\n";
        let in_place = marked(text, "db", HostMark::Development);
        assert_eq!(
            in_place,
            text.replace("mark = \"staging\"", "mark = \"development\"")
        );
        let prepended = marked(text, "cache", HostMark::Production);
        assert_eq!(
            clean(&prepended).remote_hosts,
            [
                HostRule {
                    pattern: "cache".to_owned(),
                    mark: Some(HostMark::Production),
                    integration: None,
                    commands: None,
                    profiles: None,
                },
                HostRule {
                    pattern: "db".to_owned(),
                    mark: Some(HostMark::Staging),
                    integration: None,
                    commands: None,
                    profiles: None,
                },
                HostRule {
                    pattern: "prod-*".to_owned(),
                    mark: Some(HostMark::Production),
                    integration: None,
                    commands: None,
                    profiles: None,
                },
            ],
            "{prepended}"
        );
        assert!(prepended.contains("# veri"), "{prepended}");
        // Other sections before and after: the new entry is born in the array's
        // place.
        let around = format!("[font]\nsize = 13\n\n# liste\n{text}\n[notes]\nx = 1\n");
        assert_eq!(
            marked(&around, "cache", HostMark::Production),
            around.replace(
                "# liste\n",
                "# liste\n[[remote.hosts]]\nhost = \"cache\"\nmark = \"production\"\n\n"
            )
        );
        let removed = marked(text, "db", HostMark::None);
        assert_eq!(clean(&removed).remote_hosts.len(), 1, "{removed}");
    }

    #[test]
    fn marking_a_host_refuses_a_broken_list() {
        // Text that can't be parsed and a broken array aren't written: the user's
        // half-finished work.
        for text in [
            "[remote\n",
            "[remote]\nhosts = [{ host = \"a\", mark = \"prod\" }]\n",
            "[remote]\nhosts = \"a\"\n",
            "remote = 1\n",
        ] {
            let edit = SettingsEdit::RemoteHostMark {
                host: "b".to_owned(),
                mark: HostMark::Production,
                subject: MarkSubject::Host,
            };
            assert!(Settings::with_edit(text, &edit).is_err(), "{text}");
        }
    }

    #[test]
    fn a_mark_is_written_the_way_it_is_read() {
        for (_, mark) in HostMark::NAMES {
            let text = marked("", "a", HostMark::Production);
            let text = marked(&text, "a", *mark);
            assert_eq!(host_mark(&clean(&text).remote_hosts, "a"), *mark, "{text}");
        }
        assert_eq!(HostMark::Rgb(0x0a0b0c).written(), "#0a0b0c");
    }

    /// Whether `written` was born from `text` by a single line changing or a
    /// single line being added — the line ending is `eol`.
    fn one_line_apart(text: &str, written: &str, eol: &str) -> bool {
        let before: Vec<&str> = text.split(eol).collect();
        let after: Vec<&str> = written.split(eol).collect();
        if before.len() == after.len() {
            return before.iter().zip(&after).filter(|(a, b)| a != b).count() == 1;
        }
        after.len() == before.len() + 1
            && (0..after.len()).any(|skip| {
                let mut rest = after.clone();
                rest.remove(skip);
                rest == before
            })
    }

    #[test]
    fn every_edit_reads_back_and_touches_one_line() {
        // The user's file: the template's comments and order, plus a key and
        // section we don't recognize, a comment next to a value.
        let rich = format!(
            "{}\n[notes]\nx = 1\n",
            Settings::TEMPLATE
                .replace("scrollback = 10000", "scrollback = 10000  # plenty")
                // A key we don't recognize inside a section we do.
                .replace(
                    "stats_interval = 3\n",
                    "stats_interval = 3\nfuture = true\n"
                )
        );
        let crlf = rich.replace('\n', "\r\n");
        for edit in every_edit() {
            for (text, eol) in [(rich.as_str(), "\n"), (crlf.as_str(), "\r\n")] {
                let written = Settings::with_edit(text, &edit).expect("writable text");
                assert!(one_line_apart(text, &written, eol), "{edit:?}\n{written}");
                assert_eq!(
                    clean(&written),
                    applied(clean(text), &edit),
                    "{edit:?}\n{written}"
                );
            }
            // Empty text: the section and key are added.
            let written = Settings::with_edit("", &edit).expect("writable text");
            assert_eq!(
                clean(&written),
                applied(Settings::default(), &edit),
                "{edit:?}"
            );
        }
    }

    #[test]
    fn edits_keep_the_way_the_section_is_written() {
        // `with_theme`'s test for a key of every type: preserves the inline table
        // and dotted key spellings, writes in place of a value that isn't accepted
        // (the user chose a value in the window).
        for (text, edit, expected) in [
            (
                "font = { size = 13, family = \"Menlo\" }\n",
                SettingsEdit::FontSize(14.5),
                "font = { size = 14.5, family = \"Menlo\" }\n",
            ),
            (
                "terminal.scrollback = 5\n",
                SettingsEdit::Scrollback(2500),
                "terminal.scrollback = 2500\n",
            ),
            (
                "[motion]\ncursor_motion = 3 # oops\n",
                SettingsEdit::CursorMotion(CursorMotion::Snap),
                "[motion]\ncursor_motion = \"snap\" # oops\n",
            ),
        ] {
            assert_eq!(
                Settings::with_edit(text, &edit).expect("writable text"),
                expected
            );
        }
        // A key that is a section: writing a value in its place would delete the
        // subtable.
        for text in ["[font.size]\nx = 1\n", "[font]\nsize = { x = 1 }\n"] {
            let err =
                Settings::with_edit(text, &SettingsEdit::FontSize(14.0)).expect_err("section");
            assert_eq!(err.key, Some("font.size"), "{text}");
            assert_eq!(err.message, "`font.size` must be a number, found a section");
        }
        let err = Settings::with_edit(
            "motion = 1\n",
            &SettingsEdit::SmoothScroll(SmoothScroll::Off),
        )
        .expect_err("not a section");
        assert_eq!(err.key, Some("motion"));
    }

    #[test]
    fn every_name_reads_back_as_its_value() {
        // Table ↔ parser guard: every spelling gives its own variant from the
        // parser and `name()` writes it back.
        fn check<T: Copy + PartialEq + std::fmt::Debug>(
            names: &[(&str, T)],
            name: fn(T) -> &'static str,
            section: &str,
            key: &str,
            read: fn(&Settings) -> T,
        ) {
            for &(written, value) in names {
                assert_eq!(name(value), written);
                let text = format!("[{section}]\n{key} = {written:?}\n");
                assert_eq!(read(&clean(&text)), value, "{text}");
            }
        }
        check(
            CaretShape::NAMES,
            CaretShape::name,
            "terminal",
            "cursor",
            |s| s.cursor,
        );
        check(
            CursorBlink::NAMES,
            CursorBlink::name,
            "terminal",
            "cursor_blink",
            |s| s.cursor_blink,
        );
        check(
            UnfocusedCaret::NAMES,
            UnfocusedCaret::name,
            "terminal",
            "cursor_unfocused",
            |s| s.caret.unfocused,
        );
        check(
            ConfirmClose::NAMES,
            ConfirmClose::name,
            "terminal",
            "confirm_close",
            |s| s.confirm_close,
        );
        check(
            RestoreWindows::NAMES,
            RestoreWindows::name,
            "terminal",
            "restore_windows",
            |s| s.restore_windows,
        );
        check(Osc52::NAMES, Osc52::name, "clipboard", "osc52", |s| s.osc52);
        check(
            CursorMotion::NAMES,
            CursorMotion::name,
            "motion",
            "cursor_motion",
            |s| s.cursor_motion,
        );
        check(
            ReduceMotion::NAMES,
            ReduceMotion::name,
            "motion",
            "reduce_motion",
            |s| s.reduce_motion,
        );
        check(
            SmoothScroll::NAMES,
            SmoothScroll::name,
            "motion",
            "smooth_scroll",
            |s| s.smooth_scroll,
        );
        check(
            ScrollBounce::NAMES,
            ScrollBounce::name,
            "motion",
            "scroll_bounce",
            |s| s.scroll_bounce,
        );
        check(
            DockArrival::NAMES,
            DockArrival::name,
            "motion",
            "dock_arrival",
            |s| s.dock_arrival,
        );
        check(
            ShellIntegration::NAMES,
            ShellIntegration::name,
            "shell",
            "integration",
            |s| s.shell_integration,
        );
        check(
            DownloadConflict::NAMES,
            DownloadConflict::name,
            "remote",
            "download_conflict",
            |s| s.remote_files.download_conflict,
        );
        check(
            RemoteStatsMode::NAMES,
            RemoteStatsMode::name,
            "remote",
            "stats",
            |s| s.remote_stats.mode,
        );
    }

    #[test]
    fn the_remote_file_keys_are_read() {
        let settings = clean(
            "[remote]\ndownload_dir = \"~\"\ndownload_conflict = \"replace\"\ndownload_notify = false\n",
        );
        assert_eq!(
            settings.remote_files,
            RemoteFiles {
                download_dir: "~".to_owned(),
                download_conflict: DownloadConflict::Replace,
                download_notify: false,
            }
        );
        // A key left out keeps its default; the hosts array is untouched.
        let one = clean("[remote]\ndownload_notify = false\n");
        assert!(!one.remote_files.download_notify);
        assert_eq!(one.remote_files.download_dir, "~/Downloads");
    }

    /// The keys of the preview a ⌘-click used to make are not read any more. A file that still
    /// has them says nothing about them, and writing another key leaves the lines where they
    /// are: they are the person's, and a later release may be run with the old one.
    #[test]
    fn the_old_preview_keys_are_silent_and_stay_in_the_file() {
        let text = "[remote]\n\
            # Where previews are kept.\n\
            preview_dir = \"/tmp/p\"\n\
            preview_max_size = \"5MB\"\n\
            preview_read_only = false\n\
            preview_keep = \"30d\"\n\
            preview_limit = \"10 GB\"\n\
            download_notify = false\n";
        let settings = clean(text);
        assert_eq!(
            settings.remote_files,
            RemoteFiles {
                download_notify: false,
                ..RemoteFiles::default()
            }
        );
        // Even a value the old release would have refused is not looked at.
        let odd = "[remote]\npreview_keep = \"2d\"\npreview_max_size = 100\n";
        assert_eq!(clean(odd).remote_files, RemoteFiles::default());
        let written = Settings::with_edit(text, &SettingsEdit::DownloadDir("~/Desktop".to_owned()))
            .expect("writable text");
        for line in [
            "# Where previews are kept.",
            "preview_dir = \"/tmp/p\"",
            "preview_max_size = \"5MB\"",
            "preview_read_only = false",
            "preview_keep = \"30d\"",
            "preview_limit = \"10 GB\"",
            "download_dir = \"~/Desktop\"",
        ] {
            assert!(
                written.lines().any(|written| written == line),
                "{line}\n{written}"
            );
        }
    }

    /// The folder the preview of a ⌘-click used to be kept in was the person's to choose, and
    /// what is in it is theirs: bateri does not sweep it, measure it or write to it any more. No
    /// code of any crate names the key or the default folder; only this test and the docs do.
    #[test]
    fn nothing_in_bateri_touches_the_old_preview_folder() {
        fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("a source folder").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    found.push(path);
                }
            }
        }
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for member in std::fs::read_dir(&crates).expect("the crates").flatten() {
            let src = member.path().join("src");
            if src.is_dir() {
                walk(&src, &mut files);
            }
        }
        assert!(
            files.len() > 100,
            "the walk found the sources: {}",
            files.len()
        );
        for file in files {
            let text = std::fs::read_to_string(&file).expect("a source file");
            let code = text.split("#[cfg(test)]").next().unwrap_or(&text);
            for line in code
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
            {
                for word in [
                    "preview_dir",
                    "bateri/Previews",
                    "preview_keep",
                    "preview_limit",
                ] {
                    assert!(
                        !line.contains(word),
                        "{} reads the old preview folder: {line}",
                        file.display()
                    );
                }
            }
        }
    }

    #[test]
    fn a_rejected_remote_file_value_keeps_the_previous_one() {
        let previous = Settings {
            remote_files: RemoteFiles {
                download_dir: "/old".to_owned(),
                download_notify: false,
                ..RemoteFiles::default()
            },
            ..Settings::default()
        };
        // The rejected key takes the previous value; every other key, absent from
        // the text, its default.
        let field = |files: &RemoteFiles, key: &str| match key {
            "remote.download_dir" => files.download_dir.clone(),
            "remote.download_notify" => files.download_notify.to_string(),
            "remote.download_conflict" => files.download_conflict.name().to_owned(),
            _ => String::new(),
        };
        for (text, key, message) in [
            (
                "[remote]\ndownload_notify = \"true\"\n",
                "remote.download_notify",
                "`remote.download_notify` must be true or false, found a string; using false",
            ),
            (
                "[remote]\ndownload_dir = \"Downloads\"\n",
                "remote.download_dir",
                "`remote.download_dir` must be a folder starting with / or ~/, \
                 found \"Downloads\"; using \"/old\"",
            ),
            (
                "[remote]\ndownload_dir = \"~other/x\"\n",
                "remote.download_dir",
                "`remote.download_dir` must be a folder starting with / or ~/, \
                 found \"~other/x\"; using \"/old\"",
            ),
            (
                "[remote]\ndownload_conflict = \"Ask\"\n",
                "remote.download_conflict",
                "`remote.download_conflict` must be \"ask\", \"keep_both\" or \"replace\", \
                 found \"Ask\"; using \"ask\"",
            ),
        ] {
            let parsed = Settings::parse_keeping(text, &previous).expect("parseable");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some(key), "{text}");
            assert_eq!(diagnostic.line, Some(2), "{text}");
            assert_eq!(diagnostic.message, message, "{text}");
            assert_eq!(
                field(&parsed.settings.remote_files, key),
                field(&previous.remote_files, key),
                "{text}"
            );
        }
        // A `[remote]` of the wrong type keeps every remote key.
        let parsed = Settings::parse_keeping("remote = 5\n", &previous).expect("parseable");
        assert_eq!(parsed.settings.remote_files, previous.remote_files);
    }

    #[test]
    fn a_remote_file_key_change_is_a_remote_change() {
        let old = Settings::default();
        let mut new = old.clone();
        new.remote_files.download_notify = false;
        assert!(old.changes(&new).remote);
        assert!(!old.changes(&old).remote);
    }

    #[test]
    fn the_remote_stats_keys_are_read() {
        let settings = clean("[remote]\nstats = \"numbers\"\nstats_interval = 60\n");
        assert_eq!(
            settings.remote_stats,
            RemoteStatsSettings {
                mode: RemoteStatsMode::Numbers,
                interval: 60,
            }
        );
        assert_eq!(
            clean("[remote]\nstats_interval = 2\n")
                .remote_stats
                .interval,
            2
        );
        // Left out: the defaults.
        assert_eq!(
            clean("[remote]\n").remote_stats,
            RemoteStatsSettings {
                mode: RemoteStatsMode::Alerts,
                interval: 3,
            }
        );
    }

    #[test]
    fn a_rejected_remote_stats_value_keeps_the_previous_one() {
        let previous = Settings {
            remote_stats: RemoteStatsSettings {
                mode: RemoteStatsMode::Off,
                interval: 7,
            },
            ..Settings::default()
        };
        for (text, key, message) in [
            (
                "[remote]\nstats = \"graph\"\n",
                "remote.stats",
                "`remote.stats` must be \"sparkline\", \"numbers\", \"alerts\" or \"off\", \
                 found \"graph\"; using \"off\"",
            ),
            (
                "[remote]\nstats_interval = 1\n",
                "remote.stats_interval",
                "`remote.stats_interval` must be an integer between 2 and 60, found 1; using 7",
            ),
            (
                "[remote]\nstats_interval = 61\n",
                "remote.stats_interval",
                "`remote.stats_interval` must be an integer between 2 and 60, found 61; using 7",
            ),
            (
                "[remote]\nstats_interval = 300\n",
                "remote.stats_interval",
                "`remote.stats_interval` must be an integer between 2 and 60, found 300; using 7",
            ),
            (
                "[remote]\nstats_interval = 2.5\n",
                "remote.stats_interval",
                "`remote.stats_interval` must be an integer, found a float; using 7",
            ),
        ] {
            let parsed = Settings::parse_keeping(text, &previous).expect("parseable");
            let [diagnostic] = <[Diagnostic; 1]>::try_from(parsed.diagnostics)
                .unwrap_or_else(|got| panic!("a single diagnostic expected: {got:?}"));
            assert_eq!(diagnostic.key, Some(key), "{text}");
            assert_eq!(diagnostic.line, Some(2), "{text}");
            assert_eq!(diagnostic.message, message, "{text}");
            // The rejected key keeps the previous value, the other its default.
            let stats = parsed.settings.remote_stats;
            if key == "remote.stats" {
                assert_eq!(stats.mode, RemoteStatsMode::Off, "{text}");
                assert_eq!(stats.interval, 3, "{text}");
            } else {
                assert_eq!(stats.interval, 7, "{text}");
                assert_eq!(stats.mode, RemoteStatsMode::Alerts, "{text}");
            }
        }
        // A `[remote]` of the wrong type keeps both.
        let parsed = Settings::parse_keeping("remote = 5\n", &previous).expect("parseable");
        assert_eq!(parsed.settings.remote_stats, previous.remote_stats);
    }

    #[test]
    fn a_remote_stats_change_is_its_own_change() {
        // Not `remote`: that field re-sends the host marks to every session.
        let old = Settings::default();
        let mut new = old.clone();
        new.remote_stats.interval = 10;
        let changes = old.changes(&new);
        assert!(changes.stats);
        assert!(!changes.remote);
        new.remote_stats = RemoteStatsSettings::default();
        new.remote_stats.mode = RemoteStatsMode::Off;
        assert!(old.changes(&new).stats);
        assert!(!old.changes(&old).stats);
    }

    #[test]
    fn folders_expand_under_the_home_directory() {
        let home = std::path::Path::new("/Users/u");
        assert_eq!(
            expand_home("~/Downloads", Some(home)),
            Some(home.join("Downloads"))
        );
        assert_eq!(expand_home("~", Some(home)), Some(home.to_path_buf()));
        assert_eq!(
            expand_home("/Volumes/x", None),
            Some(std::path::PathBuf::from("/Volumes/x"))
        );
        assert_eq!(expand_home("~/Downloads", None), None);
        assert_eq!(expand_home("Downloads", Some(home)), None);
    }

    #[test]
    fn parser_reason_drops_the_expected_list() {
        assert_eq!(
            parser_reason("invalid escape, expected `b`, `e`"),
            "invalid escape"
        );
        assert_eq!(parser_reason("duplicate key"), "duplicate key");
    }

    #[test]
    fn line_of_counts_from_one_and_rejects_out_of_range() {
        assert_eq!(line_of("a\nb\nc", 0), Some(1));
        assert_eq!(line_of("a\nb\nc", 2), Some(2));
        assert_eq!(line_of("a\nb\nc", 4), Some(3));
        assert_eq!(line_of("a", 99), None);
    }

    #[test]
    fn keys_are_read_by_name_and_a_file_without_them_changes_nothing() {
        assert!(clean("[terminal]\nscrollback = 5\n").keys.is_empty());
        assert!(clean("[keys]\n").keys.is_empty());
        let settings = clean("[keys]\nsplit_right = \"cmd+d\"\nshow_all_tabs = \"\"\n");
        let names: Vec<&str> = settings
            .keys
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["split_right", "show_all_tabs"]);
        assert!(settings.keys[1].shortcuts.is_empty());
        // The inline spelling is the same table.
        assert_eq!(clean("keys = { split_right = \"cmd+d\" }\n").keys.len(), 1);
    }

    #[test]
    fn an_unreadable_shortcut_is_a_diagnostic_with_its_line_and_spoils_nothing_else() {
        let (settings, diagnostic) = rejected(
            "[terminal]\nscrollback = 500\n\n[keys]\ncopy_last_output = \"shift+cmd+\"\nsplit_right = \"cmd+d\"\n",
        );
        assert_eq!(settings.scrollback, 500);
        assert_eq!(settings.keys.len(), 1);
        assert_eq!(settings.keys[0].name, "split_right");
        assert_eq!(diagnostic.key, Some("keys"));
        assert_eq!(diagnostic.line, Some(5));
        assert!(
            diagnostic
                .to_string()
                .starts_with("line 5: `keys.copy_last_output`:"),
            "{diagnostic}"
        );
        // The first read has nothing the command was running with, so it stays as it is by
        // default (the `rejected` above). A re-read keeps the shortcut the command had: the
        // line is dropped alone, the diagnostic still names it.
        let current = Settings {
            keys: clean("[keys]\ncopy_last_output = \"shift+cmd+o\"\n").keys,
            ..Settings::default()
        };
        let kept = Settings::parse_keeping("[keys]\ncopy_last_output = \"shift+cmd+\"\n", &current)
            .expect("parseable text");
        assert_eq!(kept.settings.keys, current.keys);
        assert_eq!(kept.settings.keys[0].line, Some(2));
        assert_eq!(kept.diagnostics.len(), 1);
        assert_eq!(kept.diagnostics[0].line, Some(2));
        // A command that had none goes on without, and the other lines are read as usual.
        let kept = Settings::parse_keeping(
            "[keys]\nsplit_right = \"cmd+d\"\ncopy_last_output = \"shift+cmd+\"\nshow_all_tabs = \"cmd+\"\n",
            &current,
        )
        .expect("parseable text");
        let names: Vec<&str> = kept
            .settings
            .keys
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["split_right", "copy_last_output"]);
        assert_eq!(kept.settings.keys[1].shortcuts, current.keys[0].shortcuts);
        // `keys` that is not a section is reported like every other section, and leaves the
        // shortcuts in use as they are (a line that cannot be read does not).
        let (settings, diagnostic) = rejected("keys = 5\n");
        assert!(settings.keys.is_empty());
        let kept = Settings::parse_keeping("keys = 5\n", &current).expect("parseable text");
        assert_eq!(kept.settings.keys, current.keys);
        assert_eq!(diagnostic.key, Some("keys"));
        assert!(
            diagnostic.message.contains("must be a section"),
            "{diagnostic}"
        );
    }

    #[test]
    fn keys_change_with_a_shortcut_and_not_with_a_line_number() {
        let before = clean("[keys]\nsplit_right = \"cmd+d\"\n");
        let moved = clean("[terminal]\nscrollback = 500\n\n\n[keys]\n\nsplit_right = \"cmd+d\"\n");
        let edited = clean("[keys]\nsplit_right = \"cmd+e\"\n");
        let removed = clean("");
        assert!(!before.changes(&before).keys);
        assert!(before.changes(&edited).keys);
        assert!(before.changes(&removed).keys);
        assert!(removed.changes(&before).keys);
        // The only thing that moved is a position; the scrollback moved the section down.
        let moved_changes = before.changes(&moved);
        assert!(!moved_changes.keys);
        assert!(moved_changes.terminal);
        assert_eq!(
            clean("[keys]\nsplit_right = \"cmd+d\"\n")
                .changes(&clean("\n\n[keys]\nsplit_right = \"cmd+d\"\n")),
            Changes::default()
        );
    }

    fn shortcut(text: &str) -> Shortcut {
        Shortcut::parse(text).expect("a shortcut")
    }

    fn set_shortcut(text: &str, name: &str, shortcuts: &[&str]) -> String {
        let edit = SettingsEdit::Shortcut {
            name: name.to_owned(),
            shortcuts: Some(shortcuts.iter().map(|text| shortcut(text)).collect()),
        };
        Settings::with_edit(text, &edit).expect("writable text")
    }

    fn reset_shortcut(text: &str, name: &str) -> String {
        let edit = SettingsEdit::Shortcut {
            name: name.to_owned(),
            shortcuts: None,
        };
        Settings::with_edit(text, &edit).expect("writable text")
    }

    #[test]
    fn shortcut_write_keeps_comments_and_unknown_keys() {
        let text = format!(
            "{}\n[future]\ny = true\n",
            Settings::TEMPLATE.replace("scrollback = 10000", "scrollback = 10000  # plenty")
        );
        let written = set_shortcut(&text, "copy_last_output", &["shift+cmd+o"]);
        assert!(one_line_apart(&text, &written, "\n"), "{written}");
        assert!(written.contains("scrollback = 10000  # plenty"));
        assert!(written.contains("[future]\ny = true"));
        assert!(written.contains("# A command's shortcut"));
        assert_eq!(
            clean(&written).keys,
            clean("[keys]\ncopy_last_output = \"shift+cmd+o\"\n").keys
        );
        // A second command goes beside the first; the first line is not touched.
        let two = set_shortcut(&written, "show_all_tabs", &[]);
        assert!(two.contains("copy_last_output = \"shift+cmd+o\"\nshow_all_tabs = \"\"\n"));
        assert_eq!(clean(&two).keys.len(), 2);
    }

    #[test]
    fn a_reset_is_the_write_taken_back_byte_for_byte() {
        for text in [
            Settings::TEMPLATE.to_owned(),
            Settings::TEMPLATE.replace('\n', "\r\n"),
            "[terminal]\nscrollback = 5\n".to_owned(),
            String::new(),
        ] {
            let written = set_shortcut(&text, "copy_last_output", &["shift+cmd+o"]);
            assert_ne!(written, text);
            let back = reset_shortcut(&written, "copy_last_output");
            // A text that had no `[keys]` is left with the empty section the write added.
            if text.contains("[keys]") {
                assert_eq!(back, text);
            } else {
                assert!(clean(&back).keys.is_empty(), "{back}");
                assert!(back.starts_with(&text), "{back}");
            }
        }
    }

    #[test]
    fn a_reset_keeps_comments_and_unknown_keys() {
        let text = "# mine\n[terminal]\nscrollback = 500 # lots\n\n[keys]\n\
                    # the table's comment\nsplit_right = \"cmd+d\" # why\n\
                    copy_last_output = [\n  \"shift+cmd+o\",\n  \"ctrl+o\",\n] # two\n\
                    future_command = \"cmd+9\"\n\n[notes]\nx = 1\n";
        let written = reset_shortcut(text, "split_right");
        assert_eq!(written, text.replace("split_right = \"cmd+d\" # why\n", ""));
        // The list that takes several lines goes whole, with the comment on its last one.
        let written = reset_shortcut(text, "copy_last_output");
        assert_eq!(
            written,
            text.replace(
                "copy_last_output = [\n  \"shift+cmd+o\",\n  \"ctrl+o\",\n] # two\n",
                ""
            )
        );
        assert_eq!(clean(&written).keys.len(), 2);
    }

    #[test]
    fn restore_defaults_keeps_comments_and_unknown_keys() {
        let text = "[terminal]\r\nscrollback = 500 # lots\r\n[keys]\r\n# note\r\n\
                    split_right = \"cmd+d\"\r\ncopy_last_output = \"shift+cmd+o\"\r\n\
                    mystery = \"cmd+9\"\r\n";
        let edit = SettingsEdit::DefaultShortcuts {
            names: vec!["split_right".to_owned(), "copy_last_output".to_owned()],
        };
        let written = Settings::with_edit(text, &edit).expect("writable text");
        assert_eq!(
            written,
            "[terminal]\r\nscrollback = 500 # lots\r\n[keys]\r\n# note\r\nmystery = \"cmd+9\"\r\n"
        );
        // The same edit on an inline table.
        let inline = "keys = { split_right = \"cmd+d\", mystery = \"cmd+9\" }\n";
        assert_eq!(
            Settings::with_edit(inline, &edit).expect("writable text"),
            "keys = { mystery = \"cmd+9\" }\n"
        );
    }

    #[test]
    fn a_shortcut_is_not_written_where_it_would_erase_something() {
        let edit = SettingsEdit::Shortcut {
            name: "split_right".to_owned(),
            shortcuts: Some(vec![shortcut("cmd+d")]),
        };
        let err = Settings::with_edit("keys = 5\n", &edit).expect_err("not a section");
        assert_eq!(err.key, Some("keys"));
        let reset = SettingsEdit::Shortcut {
            name: "split_right".to_owned(),
            shortcuts: None,
        };
        // The reset refuses it too: the text is not changed.
        assert!(Settings::with_edit("[[keys]]\nx = 1\n", &reset).is_err());
        assert_eq!(edit.path(), "keys");
    }
}
