//! The window's content: the view that carries the `CAMetalLayer` and streams the keyboard to the PTY.
//!
//! There is **no drawing** here - `bt-gpu` fills the layer's content. This
//! class's job is to be first responder, hand a keystroke to the right arm,
//! turn the mouse (press, drag, release and wheel) into a cell and pass it to
//! the session, drop the path of a file dropped from Finder onto the input
//! line, and answer the Edit menu's Copy/Paste actions. The terminal
//! decisions (the selection range, the page length, the wheel's path by
//! mode, the arrow's bytes) are in `bt-core`; what lives here is the side
//! facing AppKit - the pixel → cell arithmetic, the wheel's line remainder,
//! whether a drag is in progress.
//!
//! **The keyboard's text path now goes through AppKit's stack** and
//! `keyDown:` is not a single gate but an **arbitration**: a Cmd event is
//! swallowed except for the three keys of a closed allow list (⌘⌫, ⌘←, ⌘→),
//! Shift+PgUp/PgDn is the terminal's scrolling, the dock selection's keys
//! are offered to the session first, a Control event goes straight to
//! [`crate::keys::encode_key`] and **the rest** is handed to the text stack
//! with `interpretKeyEvents:`. The stack keeps the dead-key state itself and
//! when the composition completes it hands the text back with `insertText:` -
//! we do not read the layout data. If the stack did not take the event
//! ([`ViewIvars::consumed`]) the event falls to `encode_key` anyway:
//! function keys, Enter/Tab/Esc/Backspace and everything unrecognised go
//! through it - and so does a key whose composition the stack committed
//! **and** named a command for ([`ViewIvars::commanded`]), after its text.
//!
//! **The view is also a drag destination** (`NSDraggingDestination`): the
//! path of a file dropped from Finder is escaped
//! ([`crate::quote::shell_quote`]) and lands on the input line through
//! `Session::paste`. Registration is with `NSPasteboardTypeFileURL` and
//! **bateri's own carry** ([`crate::carry::carry_type`]: what a view of the kit hands over, a
//! file of a page beside the terminal or an issue) - and no plain-text type: a plain-text drop
//! would make the escape rule conditional on the type, and since Finder puts two types in a
//! single drop the order of the arms would become a decision too. **The arms are ordered by one
//! rule: bateri's own carry first, then files.** A carry is taken only where its source is this
//! process's ([`crate::carry::taken`]; the type's name is anyone's to write), its words from the
//! source and not from the pasteboard. **A pane whose page takes files takes the carry of another
//! pane's page as files** ([`crate::pane_carry`]): a move where the two programs proved they run
//! on one machine and ⌥ is not held, a copy otherwise, never in the pane it began in, and the
//! page is given the files as it is given what Finder lets go (a handle each, and the path
//! where the source's program lent it); a pane with a web view over it takes none. **A terminal
//! pane** takes the words as they are, and a path escaped as a dropped file's is with one space
//! after it; both go through the pane's `hold_input` gate and `Session::paste`, so a line that is
//! one cannot be a second command. Where the carry says files of another pane's view the path is
//! typed only if the file is on this pane's machine (the source's program proved it sees the
//! folder bateri keeps there), and any other is copied into the shell's folder and nothing is
//! typed. Text from anywhere else is refused as it was.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use bt_core::{
    BlockHandle, CellHalf, Click, KeyEvent, KeyPhase, Mods, MouseButton, MouseModifiers, Pointer,
    PointerShape, ScrollIntent, SearchCover, SelectionPoint, Session, Wheel,
};
use bt_gpu::{CellMetrics, ContextStrip, ContextTrailing, Origin, ScrollbarLayout};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject, Sel};
use objc2::{
    AllocAnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class,
    msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSCursor, NSDragOperation, NSDraggingContext, NSDraggingDestination,
    NSDraggingInfo, NSDraggingSession, NSDraggingSource, NSEvent, NSEventModifierFlags,
    NSEventPhase, NSEventType, NSMenuItem, NSPasteboard, NSPasteboardTypeFileURL,
    NSPasteboardTypeURL, NSResponder, NSRunningApplication, NSTextInputClient, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow, NSWindowNumberListOptions, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSInteger, NSNotFound, NSObjectProtocol,
    NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString, NSUInteger, NSURL,
};

use bt_shell_common::native_view::pane_carry::TerminalWay;
use bt_shell_common::native_view::{
    Button as PageButton, Carry, DropWay, GesturePhase, Input, Menu as PageMenu,
    MenuEntry as PageMenuEntry, MenuUp, Phase, Point as PagePoint, ShownMenu, carried_to, drop_way,
};
use objc2_app_kit::NSMenu;

use crate::clipboard;
use crate::gesture::{Drag, Gesture, Press, Release};
use crate::hyperlink::LinkState;
use crate::keys::{
    ARROW_LEFT, ARROW_RIGHT, BACKSPACE, KeyInput, KeyPress, Stroke, dock_key, encode_key,
    image_paste_key, is_text, key_event, modifier_event, only_char, page_scroll,
};
use crate::pane::TerminalPane;
use crate::pointer;
use crate::quote::{paste_quote, shell_quote};
use crate::setup_row::SetupKey;

/// What happens to a point that falls outside the grid - [`point_to_pointer`]'s
/// single decision axis.
///
/// The rule is one sentence: **an event that starts a gesture is rejected,
/// the continuation of a running gesture is clamped.** A press and a
/// buttonless motion *state* a place, so a coordinate coming from the
/// window's title bar, left padding or the dock band would report a **wrong**
/// cell to the application; the coordinate of a drag and of a release is the
/// continuation of an already started gesture and there sticking to the edge
/// is both xterm's behaviour and a requirement (a dropped release leaves a
/// button stuck in the application).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OutOfGrid {
    /// Snap to the nearest cell. `fill_rows` is the fill band's length: above
    /// the origin, if it is **full**, still `None`, because there is drawn text
    /// there — **except in the fade**: `edge_px` is the content's top fade,
    /// physical pixels from the window's top, and a point in it (or above the
    /// window) is the window's edge and snaps to row 0. Zero → no fade, the
    /// rule as it was. Both from the drawn frame ([`bt_gpu::Origin`]).
    Clamp { fill_rows: u16, edge_px: f64 },
    /// `None` if the point is outside `[0, cols) × [0, rows)`.
    Reject,
}

impl OutOfGrid {
    /// Snap to the nearest cell with no fill band and no fade: every point
    /// outside the grid sticks to its edge — the continuation of a gesture,
    /// and the gestures that never aim at the band.
    pub(crate) const CLAMP: Self = Self::Clamp {
        fill_rows: 0,
        edge_px: 0.0,
    };
}

/// Mouse point → selection end. **Pure and AppKit-free**, so testable.
///
/// `view_px` is in view coordinates (points), `metrics` and `origin_px` are
/// physical pixels, `scale` is the backing scale: since the measure came
/// from `bt-gpu` in physical terms the mouse first goes up to physical
/// pixels, **subtracts the left padding and the vertical origin**, and then
/// divides. The padding comes from the same `CellMetrics` as the `cols`
/// computation (`split_into_grid`) and the drawing origin
/// (`Frame::pos_at`); had the three diverged the symptom would be "the mouse
/// is a column off".
///
/// `origin_px` is the vertical half of the same sentence and its source is
/// also single ([`bt_gpu::Origin`]): the **drawn** frame's origin, the value
/// the frame path wrote. Were there a second computation the symptom would
/// be "the mouse is a row off" and during the slide animation it
/// would be off by a different row every frame. A parameter, not a field: the
/// function stays pure and tests that do not care about the origin pass `0.0`.
///
/// `fill_rows` comes from the same body ([`bt_gpu::Origin`]) and for the same
/// reason: the two halves of the question "what is above the origin" - how
/// many pixels and is it blank - are the same frame's geometry. No second
/// synchronisation was built; the frame path writes, the mouse path reads,
/// both on the main thread.
///
/// A click that falls **inside** the padding is clamped to the first column,
/// so a selection does not start in the padding: after the subtraction x stays
/// negative and the two language rules below stick it to the left half of
/// cell 0 - the same path as a point left of the grid, there is no separate clamping arm.
///
/// **The name stayed "cell", what comes back is cell + half**: the half is
/// the second half of the place inside the cell, not a separate question - it
/// comes out of the same division as `col`. Its caller (`window_point_cell`:
/// mouse events and the mouse position during scroll) already says "the cell
/// under the mouse"; a second name (`point_to_selection_point`) would only be churn.
///
/// Every point outside the edge **sticks to the nearest cell**: whichever
/// side of the grid a drag leaves, it holds on to that edge. A point
/// overflowing to the right is the **right** half of the last column: when
/// the mouse dragged to the end of the line passes onto the unused strip at
/// the grid's right (`split_into_grid` rounds the column count down), the
/// last letter must stay in the selection.
///
/// There are **two** reasons for `None`: a grid with zero columns/rows (a
/// minimised window - there is no cell to stick to) and a point falling
/// **above** the origin while `fill_rows > 0`. The second is this function's
/// only **rejection**: when the fill band is drawn that area is not
/// blank, the scrollback's rows stand there and those rows cannot be
/// represented by the boundary's row numbers. The rejection does not replace
/// the clamping, it goes **beside** it - with `fill_rows == 0` a point
/// overflowing upward sticks to row 0 as today and must: that area really is
/// blank, and besides the real protection against `u16` overflow is in that
/// clamping (`the_origin_shifts_the_grid_down_and_the_blank_area_clamps`).
///
/// **The fade at the top is the edge, not the band** (`Clamp`'s `edge_px`):
/// a point in it, or above the window, sticks to row 0 even while the band
/// stands behind it. The fade is where a row thins away, not text to aim at,
/// and with it a window that has history has a band there for good — refused,
/// a drag running past the top of a full window would freeze where it left,
/// at whatever row the pointer last crossed, where it sticks to the top row
/// today. The rejection stays on the band rows **below** the fade, where the
/// text stands clear (a scrolled window's, a lowered grid's, the fraction's
/// top row). A real grid row lifted into the fade by a tall dock band is not
/// above the origin and keeps its own row. With no fade the rule is exactly
/// the one above.
///
/// Floor rounding (the `as u16` truncation): the question is **which** cell
/// the mouse is in and the arithmetic is the same as `split_into_grid`. The
/// left/top sticking is not a separate clamp, it is two rules of the
/// language: `f64 as u16` **saturates** a negative to 0 (does not wrap), and
/// `f64`'s `%` keeps the dividend's sign - the remainder of a negative x is
/// negative, so always less than half a cell and in the **left** half. A drag
/// starting at the grid's left thus includes cell 0 in the selection; a
/// "fix" moving to `rem_euclid` would turn the remainder positive and leave
/// it out (the `dragging_left_of_the_grid_clamps_to_the_left_half` guard).
///
/// The grid's columns start on the grid's frame ([`CellMetrics::grid_inset`]);
/// the dock's input block asks the same arithmetic from the ruler
/// ([`dock_point_to_cell`]).
///
/// **The pixel**: besides the cell, the pointer's physical pixel in the grid comes out of
/// the same body (0-based from the grid's top-left, sticking to the grid's edge where the
/// cell does), for the reports that go to the application - so a report's two units cannot
/// disagree about where the pointer is.
pub(crate) fn point_to_pointer(
    view_px: (f64, f64),
    metrics: CellMetrics,
    origin_px: f64,
    outside: OutOfGrid,
    scale: f64,
    cols: u16,
    rows: u16,
) -> Option<Pointer> {
    let left = metrics.grid_inset().left;
    cell_at(
        view_px, metrics, left, origin_px, outside, scale, cols, rows,
    )
}

/// [`point_to_pointer`] for the dock's input block: its columns start on the
/// dock's left margin ([`CellMetrics::side_left_px`]), where the drawing puts
/// the dock's cells.
pub(crate) fn dock_point_to_cell(
    view_px: (f64, f64),
    metrics: CellMetrics,
    origin_px: f64,
    outside: OutOfGrid,
    scale: f64,
    cols: u16,
    rows: u16,
) -> Option<SelectionPoint> {
    let left = metrics.side_left_px();
    cell_at(
        view_px, metrics, left, origin_px, outside, scale, cols, rows,
    )
    .map(|pointer| pointer.cell)
}

/// The one body of [`point_to_pointer`] and [`dock_point_to_cell`]:
/// `left_px` is the surface's horizontal start. The
/// pixel is the floor of the same `x`/`y` the cell comes from (physical,
/// 0-based from the surface's top-left) and sticks to the surface's edge
/// where the cell does: a negative to 0, past the far side to its last pixel.
#[allow(clippy::too_many_arguments)]
fn cell_at(
    view_px: (f64, f64),
    metrics: CellMetrics,
    left_px: u16,
    origin_px: f64,
    outside: OutOfGrid,
    scale: f64,
    cols: u16,
    rows: u16,
) -> Option<Pointer> {
    if cols == 0 || rows == 0 {
        return None;
    }
    let (cell_px_w, cell_px_h) = metrics.cell_px();
    let (cell_w, cell_h) = (f64::from(cell_px_w), f64::from(cell_px_h));
    // The view is `isFlipped`, so y arrives in the grid's direction (from the
    // top): no flipping back. The grid's size is told by `cols`/`rows`, not
    // the view - a point in the window margin sticks to the last cell.
    let x = view_px.0 * scale - f64::from(left_px);
    // The vertical origin is subtracted the same way as the padding and **in
    // `f64`**: with bottom-sticking the blank area is **at the top** and on a
    // click there the difference goes negative. Done in `u16` it would
    // overflow and a click on the window's upper half would select the last
    // row; in `f64` it stays negative and `as u16` **saturates** it to zero -
    // the same path the padding uses horizontally, no separate clamping arm.
    let window_y = view_px.1 * scale;
    let y = window_y - origin_px;
    match outside {
        // **Above the origin, if full, rejection, not clamping.** Clamping is
        // right only when that area is *blank*: when the fill band is drawn the
        // user sees text there and an anchor sticking to row 0 would put the
        // highlight somewhere other than where the eye sees it. The filled rows
        // cannot be represented by the boundary's row numbers (all in the
        // scrollback, so negative) - between "selected wrongly" and "cannot be
        // selected" the second is the honest one. **The fade is the edge**:
        // the row thinning away there is not aimed at, and the point clamps.
        OutOfGrid::Clamp { fill_rows, edge_px } => {
            let in_fade = edge_px > 0.0 && window_y < edge_px;
            if fill_rows > 0 && y < 0.0 && !in_fade {
                return None;
            }
        }
        OutOfGrid::Reject
            if x < 0.0
                || y < 0.0
                || x >= cell_w * f64::from(cols)
                || y >= cell_h * f64::from(rows) =>
        {
            return None;
        }
        OutOfGrid::Reject => {}
    }
    let row = ((y / cell_h) as u16).min(rows - 1);
    let col = (x / cell_w) as u16;
    let (col, half) = if col < cols {
        (col, cell_half(x, cell_w))
    } else {
        (cols - 1, CellHalf::Right)
    };
    // `max` then `min`, not `clamp`: a zero-sized metric would make `clamp`'s
    // range empty and `clamp` panics on that. NaN comes out as 0 too.
    let pixel = |at: f64, extent: f64| (at.max(0.0).min(extent - 1.0)) as u16;
    Some(Pointer {
        cell: SelectionPoint { col, row, half },
        px: Some((
            pixel(x, cell_w * f64::from(cols)),
            pixel(y, cell_h * f64::from(rows)),
        )),
    })
}

/// The cells the search panel covers - **pure**, with [`point_to_pointer`]'s
/// arithmetic: the panel's bottom edge and left edge in physical pixels (from
/// the view's top and left), `origin_px` the drawn frame's vertical origin
/// ([`bt_gpu::Origin`]).
///
/// The first fully visible row is rounded **up** (ceiling) below the panel: a
/// row whose half stays under the panel counts as covered. It can be
/// negative - the fill band's rows above the origin. The column is **floor**:
/// the cell in which the panel's left edge falls is covered.
pub(crate) fn cover_of(
    bottom_px: f64,
    left_px: f64,
    origin_px: f64,
    metrics: CellMetrics,
) -> SearchCover {
    let (cell_w, cell_h) = metrics.cell_px();
    let (cell_w, cell_h) = (f64::from(cell_w.max(1)), f64::from(cell_h.max(1)));
    let first_row = ((bottom_px - origin_px) / cell_h).ceil();
    let from_col = ((left_px - f64::from(metrics.grid_inset().left)) / cell_w).floor();
    SearchCover {
        // `as` saturates: no overflow in a giant window either.
        first_row: first_row as i32,
        from_col: from_col.max(0.0) as u16,
    }
}

/// The top of the dock's input line, in the view's physical pixels (from the top).
///
/// The dock band is at the window's bottom and its size is `bt-gpu`'s formula
/// ([`bt_gpu::dock_px`]; the **single** copy `split_into_grid` and the second
/// viewport use), the input line is below the band's breathing padding - the
/// padding's source is the gutter ([`CellMetrics::gutter_px`],
/// `Frame::dock_pos`). The line is given to [`point_to_pointer`] with this value
/// as **a one-row grid**: the column and half arithmetic comes from the same
/// body as the grid's, and so does the press's rejection ("the context line
/// and the band's padding do nothing") and the drag's clamping ("into the line").
/// Pure, testable.
pub(crate) fn dock_input_top_px(height_px: f64, metrics: CellMetrics, dock_rows: u16) -> f64 {
    height_px - f64::from(bt_gpu::dock_px(dock_rows, metrics)) + f64::from(metrics.gutter_px())
}

/// The half of x within a cell - the single input that draws the selection boundary.
///
/// The half **cannot be derived from `col`**: `col` truncates to an integer
/// and discards the truncation remainder, so the information about where in
/// the cell we are is not there. The source is the **remainder** before the
/// division (x relative to `cell_w`). For a negative x the remainder is also
/// negative and falls to the left half - the left edge rule is in [`point_to_pointer`].
///
/// **The midpoint is written to the right half** (`>=`): the two halves
/// partition exactly as `[0, w/2)` and `[w/2, w)` - no x is left without a
/// half, none falls into both halves and the rule becomes a single
/// comparison. Pressing exactly on the middle (when the mouse pixel falls
/// exactly on the boundary) leaves the cell **outside** at the start end and
/// **inside** at the end end - that is the meaning of the right half at the two ends
/// ([`CellHalf`]).
fn cell_half(x_px: f64, cell_w: f64) -> CellHalf {
    if x_px % cell_w >= cell_w / 2.0 {
        CellHalf::Right
    } else {
        CellHalf::Left
    }
}

/// What part of a gesture a wheel event is, for a page of the kit's: the pane scrolls the page's
/// boxes as AppKit does its views ([`bt_shell_common::native_view::Scrolls`]). The fingers coming
/// down (`MayBegin`, or `Began` with no touch before it) start a gesture — `Began` carries the
/// first move too, so it is a start **and** a move; `Changed` and `Stationary` move; `Ended` and
/// `Cancelled` lift; the momentum AppKit gives after is coasting until it ends; a wheel with no
/// phase at all steps. Pure, testable.
pub(crate) fn page_wheel_phases(phase: NSEventPhase, momentum: NSEventPhase) -> &'static [Phase] {
    if momentum.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled) {
        &[Phase::Stop]
    } else if !momentum.is_empty() {
        &[Phase::Coast]
    } else if phase.contains(NSEventPhase::Began) {
        &[Phase::Begin, Phase::Move]
    } else if phase.contains(NSEventPhase::MayBegin) {
        &[Phase::Begin]
    } else if phase.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled) {
        &[Phase::Lift]
    } else if phase.is_empty() {
        &[Phase::Wheel]
    } else {
        &[Phase::Move]
    }
}

/// The part of a pinch or a rotation an event of it is: its beginning, its end (or AppKit giving it
/// up: the page is told it as the end, so that it lets go of what it kept for the gesture), and
/// the rest.
pub(crate) fn page_gesture_phase(phase: NSEventPhase) -> GesturePhase {
    if phase.contains(NSEventPhase::Began) {
        GesturePhase::Begin
    } else if phase.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled) {
        GesturePhase::End
    } else {
        GesturePhase::Move
    }
}

/// The step of a swipe of three fingers, as the page says it (`dx` 1 to the right, `dy` 1 down):
/// AppKit's `deltaX` is positive for a swipe to the left and its `deltaY` positive for one up
/// (Apple's Cocoa Event Handling Guide).
pub(crate) fn page_swipe_step(delta_x: f64, delta_y: f64) -> (i32, i32) {
    let step = |delta: f64| {
        if delta > 0.0 {
            -1
        } else if delta < 0.0 {
            1
        } else {
            0
        }
    };
    (step(delta_x), step(delta_y))
}

/// A button of the pointer beyond the third as the page counts them (from 1: 4 is the first of the
/// ones at the side) and the bit that holds it in [`ViewIvars::page_held`]. AppKit counts from 0
/// (left, right, middle, then the others), and the bits are `1 << button number`; a button past
/// the last bit is no one's.
pub(crate) fn page_extra_button(number: isize) -> Option<(u8, u8)> {
    match u8::try_from(number) {
        Ok(n @ 3..=7) => Some((n + 1, 1 << n)),
        _ => None,
    }
}

/// What a press on the pane's view does in a window that is not the person's: behind another
/// application's window, or this application not active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FirstPress {
    /// The press is told to the view as it would be in the person's window (AppKit's first
    /// mouse), not only taken to bring the window forward.
    pub(crate) taken: bool,
    /// The window keeps its place, and the application stays as it is, until the button comes up
    /// (AppKit's delayed ordering): a drag out of the view begun meanwhile leaves them there, and
    /// a press that stays a click brings the window forward as the button comes up.
    pub(crate) stays_behind: bool,
}

/// The first press on a pane's view in a window that is not the person's: a page's (`page_up`)
/// is the page's, as in Finder a press on an item is the item's — a button acts, a row is
/// selected — and a press of the main button (`left`) on what the page carries (`carries`) leaves
/// the window behind, so that a drag of it out to the window in front ends there and the window
/// the drag began in never covers it. The terminal's grid takes no first press: a click that
/// brings the window forward is not a click a program in it (vim, a pager) should hear.
pub(crate) fn first_press(page_up: bool, left: bool, carries: bool) -> FirstPress {
    FirstPress {
        taken: page_up,
        stays_behind: page_up && left && carries,
    }
}

/// Where the person was when a press came to a window of bateri's behind another application's:
/// that application, and the window directly in front of bateri's window then.
#[derive(Debug)]
pub(crate) struct Front {
    pub(crate) app: Retained<NSRunningApplication>,
    pub(crate) above: Option<NSInteger>,
}

/// The window directly in front of `own` in `order` (the window numbers, front to back), none
/// where `own` is the frontmost or not in it.
pub(crate) fn window_above(order: &[NSInteger], own: NSInteger) -> Option<NSInteger> {
    let at = order.iter().position(|number| *number == own)?;
    at.checked_sub(1).map(|above| order[above])
}

/// Where the person was when a press that keeps this window behind came
/// ([`FirstPress::stays_behind`]), kept for the drag out that press may begin: where bateri was made
/// the active application all the same, that drag's end hands the front back to that application
/// and puts bateri's window back under the window that was in front of it (`carry`'s source).
/// AppKit holds a press's ordering only where the window server lets it (a press a tool posts
/// has no event number, and the window server will not hold it): the press then activates bateri
/// and orders its window front at once, and the window server shows it as the drag ends, over
/// the window the person dropped on.
///
/// The record is of one press, known by its time (`NSEvent::timestamp`, the same event is asked
/// of and then pressed): AppKit asks of a press it may not deliver, and a press it does not ask
/// of (bateri already in front) leaves nothing behind.
#[derive(Debug)]
pub(crate) struct LeftInFront<A> {
    asked: Option<(f64, A)>,
}

impl<A> Default for LeftInFront<A> {
    fn default() -> Self {
        Self { asked: None }
    }
}

impl<A> LeftInFront<A> {
    /// AppKit asked whether the press at `at` keeps the window behind, and it does: `front` is the
    /// application in front then, none where it is bateri.
    pub(crate) fn asked(&mut self, at: f64, front: Option<A>) {
        self.asked = front.map(|front| (at, front));
    }

    /// A press came at `at`: what was asked of another press is let go of.
    pub(crate) fn pressed(&mut self, at: f64) {
        if self.asked.as_ref().is_some_and(|(asked, _)| *asked != at) {
            self.asked = None;
        }
    }

    /// The press came up, a click and no drag out: nothing is handed back.
    pub(crate) fn released(&mut self) {
        self.asked = None;
    }

    /// The press began a drag out: the record goes with it.
    pub(crate) fn take(&mut self) -> Option<A> {
        self.asked.take().map(|(_, front)| front)
    }
}

/// Wheel delta → whole lines and the **carried remainder**. Pure, testable.
///
/// `unit` is the size of one line in delta terms: on a trackpad
/// (`hasPreciseScrollingDeltas`) the delta arrives in points and the unit is
/// the cell height (points); on a classic wheel the delta is already lines
/// and the unit is 1. The sign is kept - AppKit's `scrollingDeltaY` has the
/// "natural scrolling" preference applied and its positive is toward the
/// start of the document, i.e. the same as `Session::scroll_wheel`'s
/// "positive is backward" direction.
///
/// **Why the remainder is carried:** a trackpad showers deltas smaller than a
/// cell height; had each event been truncated to zero alone, a slow scroll
/// would never produce a line. The truncation is toward zero (`trunc`), the
/// remainder keeps its sign: when the direction reverses the accumulated
/// remainder melts first.
///
/// A non-finite total (zero unit, NaN delta) gives `(0, 0.0)` - had NaN
/// entered the remainder every later total would be NaN and the wheel would
/// silently die. A giant delta saturates with `as i32`; clamping to the
/// scrollback's length is in `bt-core`.
pub(crate) fn wheel_lines(delta: f64, unit: f64, carry: f64) -> (i32, f64) {
    let total = carry + delta / unit;
    if !total.is_finite() {
        return (0, 0.0);
    }
    let whole = total.trunc();
    (whole as i32, total - whole)
}

/// What a wheel event on the smooth path carries to `Session::scroll_wheel`:
/// the fractional amount, the same event's whole lines and the intent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SmoothWheel {
    /// The scroll arm's amount, in lines (positive is backward).
    pub(crate) rows: f64,
    /// The arrow and report arms' amount ([`wheel_lines`]'s whole lines).
    pub(crate) lines: i32,
    pub(crate) intent: ScrollIntent,
}

/// A wheel event's **intent** - pure, `NSEvent`-free, testable (the arm of
/// `smooth_scroll = "on"`; `"off"` never visits this function).
///
/// The separator is the **gesture phase**, not the delta's precision: an
/// event with a phase (trackpad, Magic Mouse) tracks the finger, an event
/// without one (classic wheel) is a notch. A phaseless but precise event
/// (synthetic events of external scrollers) also counts as a notch: since it
/// carries no phase that says when it ends, had it been tracked directly the
/// window would rest at half a line.
///
/// - **Gesture start** (`phase` `Began`/`MayBegin`, `momentum` `Began`):
///   [`ScrollIntent::GestureBegan`] - the finger touched again or momentum
///   began, an in-flight settling must end.
/// - **Gesture end** (`Ended`/`Cancelled`, in either phase):
///   [`ScrollIntent::Settle`] - settling to the nearest line. If momentum is
///   coming, its `Began` ends the settling; since the model is relative there
///   is no jump and no timer or threshold is needed.
/// - **In between** (`Changed`/`Stationary`): [`ScrollIntent::Direct`].
/// - **Notch**: [`ScrollIntent::Glide`] and its amount is **whole lines** - a
///   fractional notch target would leave the window at half a line and no
///   gesture end comes to settle it. The distance is thus the same as the
///   `"off"` arm's; only the gliding differs.
///
/// `lines` is from [`wheel_lines`] in every arm, because the route is chosen
/// in `bt-core` and the arrow/report arm reads it. The return is `(step, new
/// remainder)`; if the step is `None` there is nothing to send (a notch with
/// no whole line, a motionless in-between event).
pub(crate) fn smooth_wheel(
    delta: f64,
    unit: f64,
    carry: f64,
    phase: NSEventPhase,
    momentum: NSEventPhase,
) -> (Option<SmoothWheel>, f64) {
    let (lines, rest) = wheel_lines(delta, unit, carry);
    if phase.is_empty() && momentum.is_empty() {
        let step = (lines != 0).then_some(SmoothWheel {
            rows: f64::from(lines),
            lines,
            intent: ScrollIntent::Glide,
        });
        return (step, rest);
    }
    let rows = delta / unit;
    let rows = if rows.is_finite() { rows } else { 0.0 };
    let intent = if momentum.contains(NSEventPhase::Began)
        || phase.intersects(NSEventPhase::Began | NSEventPhase::MayBegin)
    {
        ScrollIntent::GestureBegan
    } else if momentum.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled)
        || phase.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled)
    {
        ScrollIntent::Settle
    } else {
        ScrollIntent::Direct
    };
    // A motionless in-between event (`Stationary`, zero delta) changes
    // nothing; it must not go to the `Term` lock.
    if intent == ScrollIntent::Direct && rows == 0.0 && lines == 0 {
        return (None, rest);
    }
    (
        Some(SmoothWheel {
            rows,
            lines,
            intent,
        }),
        rest,
    )
}

/// A mouse event's modifiers. Shift does not enter the report, it does the
/// arbitration - the rationale is in [`MouseModifiers`]'s doc.
fn modifiers(event: &NSEvent) -> MouseModifiers {
    let flags = event.modifierFlags();
    MouseModifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        // macOS's Option is xterm's Meta - the same key as the keyboard's
        // Meta encoding (`Option+←` → `\eb`).
        meta: flags.contains(NSEventModifierFlags::Option),
        control: flags.contains(NSEventModifierFlags::Control),
    }
}

/// Whether a keystroke goes to the terminal - a **pure decision**, tested: a
/// Command key, **except for one exception**, does not go.
///
/// The menu's shortcuts (Cmd-C, Cmd-V, Cmd-Q, Cmd-,, Cmd +/−/0) never reach
/// this question: AppKit gives a Command key to the main menu with
/// `performKeyEquivalent:` **before** `keyDown:` (`menu`). A Command key that
/// reaches here has no counterpart in the menu (Cmd-T) or its item is
/// disabled at that moment; had it fallen to the terminal it would type a
/// plain letter into the shell. The rest of the modifiers are not asked:
/// Cmd-Shift-T is also a shortcut attempt, not input.
///
/// **The exceptions are three keys and the list is closed:** ⌘⌫
/// ([`BACKSPACE`]), ⌘← ([`ARROW_LEFT`]) and ⌘→ ([`ARROW_RIGHT`]) pass; their
/// bytes are in [`encode_key`] (`\x15` = `^U` `kill-whole-line`, `\x01` =
/// `^A` `beginning-of-line`, `\x05` = `^E` `end-of-line`). All three are
/// macOS's line gestures and all three bytes are really bound in zsh. The
/// list staying **closed** is a design decision, not its length: a passing
/// key is written by name, otherwise an open rule would one day pass Cmd-T
/// too and type `t` into the shell (the entry of ⌘←/⌘→ is
/// justified in `encode_key`'s arm).
///
/// The exception asks **only the character**, not the modifiers beside it:
/// with CapsLock on ⌘⌫ must still delete the line and Shift or Control give
/// ⌫ no second meaning. The same as `page_scroll`'s rule "modifiers other
/// than Shift are not asked"; the opposite decision would silently swallow
/// the key for a user whose flag happens to be on.
///
/// If `chars` is missing (a pure modifier key) a Command event is swallowed:
/// the allow list's criterion is a character and there is no character.
fn reaches_terminal(flags: NSEventModifierFlags, chars: Option<&str>) -> bool {
    if !flags.contains(NSEventModifierFlags::Command) {
        return true;
    }
    // A single-character match, the precedent of `page_scroll` and **from the
    // same owner** ([`only_char`]): a multi-character `characters` that
    // **starts** with a key in the list does not enter the allow list.
    matches!(
        only_char(chars.unwrap_or_default()),
        Some(BACKSPACE | ARROW_LEFT | ARROW_RIGHT)
    )
}

/// Whether a key is ⏎ with nothing held beside it — the Return key and the
/// numpad's Enter (whose `characters` is U+0003). The one key a pane that waits
/// for its connection has ([`TerminalPane::hold_input`]): ⇧⏎, ⌃⏎ and the like
/// are keys for the program, which is not there to be typed to.
fn is_plain_enter(flags: NSEventModifierFlags, chars: Option<&str>) -> bool {
    let held = NSEventModifierFlags::Command
        | NSEventModifierFlags::Shift
        | NSEventModifierFlags::Control
        | NSEventModifierFlags::Option;
    !flags.intersects(held) && matches!(chars, Some("\r" | "\u{3}"))
}

/// A key as the first connection's row reads it ([`TerminalPane::setup_key`]): *Enter* and *Esc*
/// with no modifier held, and the rest.
fn setup_key_of(flags: NSEventModifierFlags, chars: Option<&str>) -> SetupKey {
    let held = NSEventModifierFlags::Command
        | NSEventModifierFlags::Shift
        | NSEventModifierFlags::Control
        | NSEventModifierFlags::Option;
    if is_plain_enter(flags, chars) {
        SetupKey::Enter
    } else if !flags.intersects(held) && chars == Some("\u{1b}") {
        SetupKey::Escape
    } else {
        SetupKey::Other
    }
}

/// Whether `keyDown:` stops after the text stack: `consumed` is
/// [`ViewIvars::consumed`], `committed` [`ViewIvars::committed`] and
/// `commanded` [`ViewIvars::commanded`], all read after `interpretKeyEvents:`
/// returns.
///
/// **The stack keeps the key unless it committed text and named a command
/// for it.** An input method may do both for one key: Korean 2-Set, with a
/// syllable pending, commits it with `insertText:` on Return, an arrow or Tab
/// **and then** names `insertNewline:`/`moveLeft:`/`insertTab:` for the same
/// event. Had `consumed` alone decided, the syllable would go out and the key
/// would be lost - the line is not submitted and the user presses Return a
/// second time. The text has already reached the session inside
/// `interpretKeyEvents:`, so falling to `encode_key` keeps the order: **the
/// text first, then the key's bytes**.
///
/// **A command beside a composition step that commits nothing stays kept**,
/// as every consumed key was before: `setMarkedText:` consumes too, and an
/// input method that updates or cancels its marked text and names
/// `cancelOperation:` or an arrow for the same key would otherwise send Esc or
/// the arrow on to the program - vim would leave insert mode in the middle of
/// a word. Only the shape that was observed (text committed, then a command)
/// opens the door.
///
/// An input method that ends a composition on Return **without** naming a
/// command (Japanese and Chinese conversion: Return accepts the candidate, it
/// does not submit the line) stays kept, as does every letter, completed dead
/// key and composition step. A command with nothing taken falls through as
/// it always did: its bytes come from `encode_key`, not from the selector.
fn stack_kept_the_key(consumed: bool, committed: &str, commanded: bool) -> bool {
    let key_follows_text = commanded && !committed.is_empty();
    consumed && !key_follows_text
}

/// The key's own part of `characters` when the stack committed text **and**
/// named a command for one event ([`stack_kept_the_key`] is `false` with
/// `consumed`): `committed` is what `insertText:` wrote during this
/// `keyDown:` ([`ViewIvars::committed`]), and it is cut from the front.
///
/// **`characters` can carry the committed text in front of the key.** A dead
/// key followed by Return, Esc or Tab (ABC, Option+e then Return, measured
/// in code review with an `NSTextInputClient` probe) arrives as `insertText:"´"` +
/// `insertNewline:` with `characters` = `"´\r"` (`"´\x1b"`, `"´\t"`): the
/// layout's dead state comes out in front of the key. Handed whole to
/// `encode_key`, that string has more than one character, goes out by its
/// plain-text arm and the shell receives `´´\r` - a line the user never
/// typed, run. Cut, it is `"\r"` and the accent goes out once, from
/// `insertText:`.
///
/// Korean 2-Set does not put the syllable there (`insertText:"한"` +
/// `insertNewline:`, `characters` = `"\r"`): nothing matches and the string
/// is left whole. Neither do Backspace and the arrows after a dead key (a
/// single `"\x7f"`, U+F702). Not `charactersIgnoringModifiers` instead: it
/// would also undo what the modifiers did to the key itself - Shift+Tab's
/// U+0019 would become `"\t"`.
fn key_after_commit<'a>(chars: &'a str, committed: &str) -> &'a str {
    chars.strip_prefix(committed).unwrap_or(chars)
}

pub(crate) struct ViewIvars {
    /// The view must be born **before** the session: the grid size is derived
    /// from the contentView's bounds and `Session::spawn` asks for that size.
    /// A keystroke cannot pass in between, but the reason is not that the
    /// window is not yet key (`makeKeyAndOrderFront` runs earlier): the gap
    /// closes inside `applicationDidFinishLaunching`, **before the run loop
    /// turns**, so no event can fall in between.
    session: OnceCell<Arc<Session>>,
    /// The pointer was last over the page of this pane and not over what lies on top of it
    /// ([`BateriView::over_page`]). A page's answer to a move sets the pointer's shape only
    /// while this holds: the window gets every move, and an answer to one made elsewhere (the
    /// handle of a divider between panes, the tab column) would set the shape over the
    /// cursor rects of the view that is there.
    page_over: Cell<bool>,
    /// The shape the page, or the browser in it, gave the pointer last, while it is over the page.
    page_shape: RefCell<Option<Retained<NSCursor>>>,
    /// How many files the drag that is over the view carries: read once, where it entered, for
    /// the page of a view with files to be told at every move.
    drag_count: Cell<usize>,
    /// Where the page was last told the drag is, and how many files: AppKit repeats
    /// `draggingUpdated:` while the pointer is still, and the page hears a change only.
    drag_told: Cell<Option<(f32, f32, usize)>>,
    /// The buttons pressed on the page of this pane and not yet let go (a bit each: left,
    /// right, middle). While one is held the page is told where the pointer goes and the release,
    /// wherever they are — over the page or not, in the window or out of it — and not that the
    /// pointer left it (the kit's specification, Section 4): a drag that leaves the page and comes
    /// back, or ends outside it, is followed to its end.
    page_held: Cell<u8>,
    /// The main button pressed an element of the page that carries and is held
    /// ([`TerminalPane::page_carries_at`]): while it is, the page is told the pointer is out of its
    /// room wherever another window is in front of it ([`carried_to`]).
    page_carrying: Cell<bool>,
    /// The application in front when a press that keeps this window behind came, for the drag out
    /// it may begin ([`LeftInFront`]).
    left_in_front: RefCell<LeftInFront<Front>>,
    /// The menu of the page that is open now ([`BateriView::show_page_menu`]), kept until the pop-up
    /// returns: what is picked is read against it, and a menu another reply of the page asks for
    /// while it is open is not shown (the main queue runs while a menu is tracked).
    page_menu: MenuUp,
    /// The mouse's gesture ledger: the selection drag, the presses reported to
    /// the application and the motion report's notch - the rules and
    /// rationales are in [`Gesture`], a tested struct. `Cell` + `Copy`: every
    /// event is take-modify-put, no borrow in the middle of a `Session` call.
    gesture: Cell<Gesture>,
    /// **Whether the text stack took this event** - `keyDown:`'s re-entry
    /// flag. It is pulled to `false` before `interpretKeyEvents:` is called;
    /// `insertText:` **and** `setMarkedText:` make it `true`, `keyDown:` reads
    /// it on return and if `false` drops the event to [`crate::keys::encode_key`].
    ///
    /// The invariant is **"the stack took the event"**, not "text arrived" -
    /// hence the name `consumed`. On a dead key's first stroke (`Option+ü`)
    /// `characters` is empty, so the fallback is accidentally harmless today;
    /// had only `insertText:` set the flag the invariant would be written on
    /// that accident and a non-empty composition start would send the key twice.
    ///
    /// `Cell`, an ivar: `interpretKeyEvents:` **calls us again**, so the value
    /// cannot be carried in `keyDown:`'s stack frame. Since there is a single
    /// thread (the main thread) it is not shared state - the precedent beside
    /// it is [`ViewIvars::gesture`].
    ///
    /// **A key that ends a dead key without a letter arrives as text and a
    /// command** (measured on the Turkish Q layout: Backspace, Left, Return
    /// and Esc after `^` give `insertText:"^"` and then `deleteBackward:`,
    /// `moveLeft:`, `insertNewline:`, `cancelOperation:`). So Backspace takes
    /// away the accent alone: it goes out, and `0x7f` after it deletes it.
    ///
    /// **It is not the whole verdict:** an input method can take the event
    /// and name a command for it too ([`ViewIvars::commanded`]), and then the
    /// key goes out after the text ([`stack_kept_the_key`]).
    consumed: Cell<bool>,
    /// **Whether the text stack named a command for this event** -
    /// `doCommandBySelector:` raises it, `keyDown:` lowers it beside
    /// [`ViewIvars::consumed`] before `interpretKeyEvents:` and reads it with
    /// that flag and [`ViewIvars::committed`] on return ([`stack_kept_the_key`]).
    ///
    /// The selector itself is not kept: the key's bytes come from
    /// `encode_key`, as they do for a command that arrives alone, so
    /// `insertNewline:` and `moveLeft:` need no table of their own. Only the
    /// fact counts - with `consumed` it is how Korean Return mid-syllable
    /// (`insertText:"한"` + `insertNewline:`) is told apart from Japanese
    /// Return mid-conversion (`insertText:` alone).
    ///
    /// A call from outside `keyDown:` (a menu, the responder chain) may leave
    /// it raised; nobody reads it there, and the next key lowers it first.
    commanded: Cell<bool>,
    /// **The text `insertText:` wrote during this `keyDown:`** - emptied
    /// beside [`ViewIvars::consumed`] before `interpretKeyEvents:`, taken on
    /// return. Text here **and** a command named is what sends the key on
    /// ([`stack_kept_the_key`]); then the key goes to `encode_key` and its
    /// `characters` may begin with this very text (a dead key followed by
    /// Return: `"´\r"`), which [`key_after_commit`] cuts so the text does not
    /// go out twice.
    ///
    /// Appended, not replaced: nothing promises one `insertText:` per event,
    /// and `characters` would then begin with all of them in order. A call
    /// from outside `keyDown:` (the character viewer) appends too; the next
    /// key empties it first.
    committed: RefCell<String>,
    /// The composition (marked text): the stack's not-yet-completed input,
    /// which `hasMarkedText`/`markedRange`/`selectedRange` answer with. It is
    /// drawn at the caret by the session's frame, which is told of every
    /// change from the same two places that write this field
    /// ([`BateriView::compose`], [`BateriView::composition_typed`]).
    ///
    /// An empty string means "no composition": `unmarkText` and `insertText:`
    /// empty it.
    marked_text: RefCell<String>,
    /// The wheel's remainder not yet turned into lines ([`wheel_lines`]). It
    /// is reset in three places, and in all three the remaining remainder does
    /// not belong to the next scroll: at the start of a new gesture (the
    /// previous gesture's crumb must not trigger the new one early or late),
    /// when the wheel is ignored (`Wheel::Ignored`: one mode's remainder must
    /// not carry to the next mode) and when it hits the end of the scrollback
    /// (momentum accumulated toward the end must not delay the first row in
    /// the opposite direction). When the wheel goes to the application
    /// (`Wheel::Sent`) it is **kept**: in a slow trackpad scroll, had each
    /// event's fraction been dropped, `less` would scroll jerkily. The smooth
    /// arm's two exceptions are in [`BateriView::smooth_scroll_wheel`].
    scroll_carry: Cell<f64>,
    /// Whether scrolling is smooth ([`smooth_wheel`]) or by line steps: the
    /// **resolved** state of `[motion] smooth_scroll`, Reduce Motion and
    /// `cursor_motion = "snap"` (`app::resolve_smooth_scroll`). It is born
    /// `true` because the setting's default is `"on"` and the hermetic timed
    /// run reads no settings; the window's `start` still writes the setting's value.
    smooth_scroll: Cell<bool>,
    /// The live inputs of the mouse translation: the metrics from `bt-gpu`,
    /// the grid the number `bt-core` knows. `Cell<Option<…>>` not `OnceCell`,
    /// because it is refreshed when the window size changes (`set_metrics`).
    /// It looks like a separate copy but is not: the very values that go to
    /// `start_session` and `DisplayLink::resize`, written at the same call site.
    ///
    /// **Vertically it does not come from the same frame as `origin`** and
    /// this is a known transition: this triple is refreshed on the window
    /// event (`set_metrics`), the offset on the next **frame** path. In the
    /// single frame in between `rows` is new and the offset old - but the frame
    /// standing on screen is also old, so `origin`'s staleness is the right
    /// one; the only thing that diverges is the clamp limit of a click on the
    /// bottom edge. Since geometry snaps the offset anyway the window closes
    /// in one frame. A degenerate size never causes this transition: the
    /// session rejects it (`Session::resize`) and `point_to_pointer` returns
    /// `None` at zero rows/columns, so both sides go silent at the same place.
    metrics: Cell<Option<(CellMetrics, (u16, u16))>>,
    /// The dock's row count; `0` → the window has no dock (an integration-less
    /// shell, the alternate screen). Written in the **same** call as `metrics`
    /// (`set_metrics`): when the dock goes away on the alternate screen the
    /// grid is resized too, so the two are two halves of the same geometry.
    dock_rows: Cell<u16>,
    /// The dock's width, columns — the window's, not the grid's: the
    /// always-up scroll bar's track narrows the grid only
    /// (`grid::Grid::dock_cols`). Written in the **same** call as `metrics`;
    /// every dock hit (the input block's clamp, the context row's column and
    /// budget) reads it, so a click on the dock's last columns is the dock's.
    dock_cols: Cell<u16>,
    /// The context row's strip: its column budget and the leftover pixels
    /// before its trailing zone (`grid::Grid::context`). Written with
    /// `metrics`; the context row's columns, rectangles and budget all read it.
    context: Cell<ContextStrip>,
    /// The hand-cursor rectangles the last `resetCursorRects` set up (what
    /// [`BateriView::sync_cursor_rects`] compares): the upload buttons' and the
    /// ⌘-hovered link's, one list.
    cursor_rects: RefCell<Vec<NSRect>>,
    /// The program's cursor rectangle and shape the last `resetCursorRects`
    /// set up ([`BateriView::program_cursor`]), compared beside the hands.
    program_cursor: Cell<Option<(NSRect, PointerShape)>>,
    /// The ⌘-hover and ⌘-click state ([`crate::hyperlink`]).
    link: RefCell<LinkState>,
    /// The drawn frame's vertical origin - the read end of the body the frame
    /// path writes ([`bt_gpu::Origin`]).
    ///
    /// Beside `metrics` but **not inside it**: that triple is refreshed on
    /// window events (`set_metrics`), while the origin changes per frame. Had
    /// it been put inside, the mouse would not have seen the bottom-sticking
    /// until the next resize.
    ///
    /// `OnceCell`: the link is born once with the session and its body never
    /// changes after that - what changes is the body's **content** and the
    /// frame path writes it. While absent (the single window before the link
    /// is set up) the origin is zero and the drawing is stuck to the ceiling,
    /// so the two are consistent.
    origin: OnceCell<Origin>,
    /// The tracking area over the scroll bar's strip
    /// ([`BateriView::track_scrollbar_strip`]): kept so the next rebuild
    /// removes it. `None` before the first geometry.
    strip_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    // SAFETY: NSView is designed for subclassing; BateriView does not
    // implement `Drop` and offers no initializer other than `initWithFrame:`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriView"]
    #[ivars = ViewIvars]
    pub(crate) struct BateriView;

    unsafe impl NSObjectProtocol for BateriView {}

    impl BateriView {
        /// A screen reader's hit test lands on this view, the deepest under a page of the kit
        /// (the page is drawn on it): the page's element at `point`, where one is, rather than
        /// the pane, which is all AppKit's own answer climbs to.
        #[unsafe(method_id(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: NSPoint) -> Option<Retained<AnyObject>> {
            match self.pane().and_then(|pane| pane.page_element_at(point)) {
                Some(element) => Some(element),
                // SAFETY: NSView's own answer, with the same point.
                None => unsafe { msg_send![super(self), accessibilityHitTest: point] },
            }
        }

        /// The condition for keystrokes to arrive here. `NSView`'s default is
        /// `false`; `makeFirstResponder` is silently refused without this.
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// A press in a window that is not the person's (behind another application's, or this
        /// application not active) is the page's as any press is ([`first_press`]); the
        /// terminal's grid takes none, as before.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, event: Option<&NSEvent>) -> bool {
            self.first_press(event).taken
        }

        /// A press on what a page carries leaves the window where it is and the application as
        /// it is until the button comes up ([`first_press`]): a drag out of it begins with the
        /// window the person drags to still in front (`carry::begin` keeps it so), and a click
        /// brings the window forward as it comes up.
        #[unsafe(method(shouldDelayWindowOrderingForEvent:))]
        fn should_delay_window_ordering(&self, event: &NSEvent) -> bool {
            let stays_behind = self.first_press(Some(event)).stays_behind;
            // Asked before AppKit activates anything for the press: the application in front now
            // is the one the person was in.
            let front = stays_behind.then(|| self.front_now()).flatten();
            self.ivars()
                .left_in_front
                .borrow_mut()
                .asked(event.timestamp(), front);
            stays_behind
        }

        /// The keyboard came to the terminal: the return from the
        /// search panel's field - Esc, close or a click on the terminal. The
        /// caret's focus is "window key **and** keyboard in the terminal" and
        /// the second bit comes from a single source, from here
        /// (`TerminalPane::keyboard_moved`).
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: `NSResponder`'s argumentless method returning `BOOL`.
            let accepted: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if accepted {
                self.keyboard_moved(true);
            }
            accepted
        }

        /// The keyboard left the terminal (the search field became first responder).
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // SAFETY: `NSResponder`'s argumentless method returning `BOOL`.
            let resigned: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if resigned {
                self.keyboard_moved(false);
                // ⌘F or another pane took the keyboard: `flagsChanged:` and
                // `mouseMoved:` now go elsewhere and could never clear this
                // view's link hover (underline, hand, target label).
                self.clear_link();
            }
            resigned
        }

        /// Edit ▸ Copy (Cmd-C): writes the selected text to the general
        /// pasteboard. If there is no selection or it is empty the pasteboard
        /// is left untouched (`clipboard::copy`). The window has a single
        /// selection - the grid's or the dock's - and its text is given by its
        /// owner through `Session::selection_text`.
        ///
        /// The menu item has no target: the action reaches the first
        /// responder through the responder chain, i.e. here (`menu`). The text
        /// is from `selection_text()` - the selection's single text path.
        #[unsafe(method(copy:))]
        fn copy_selection(&self, _sender: Option<&AnyObject>) {
            // An editor of the page with the keyboard copies what it has selected.
            if self.pane().is_some_and(|pane| pane.page_editor_menu('c')) {
                return;
            }
            if let Some(session) = self.ivars().session.get() {
                clipboard::copy(&NSPasteboard::generalPasteboard(), session.selection_text());
            }
        }

        /// Edit ▸ Cut (⌘X): writes the dock selection's text to the
        /// pasteboard and deletes the selection. It does
        /// something only while the editing gate is open (`Session::dock_cut`);
        /// the menu item is enabled then ([`BateriView::validate_menu_item`]),
        /// so the shortcut does not reach here with the gate closed either.
        /// There is nothing to cut in the grid.
        #[unsafe(method(cut:))]
        fn cut_selection(&self, _sender: Option<&AnyObject>) {
            if self.pane().is_some_and(|pane| pane.page_editor_menu('x')) {
                return;
            }
            if let Some(session) = self.ivars().session.get()
                && let Some(text) = session.dock_cut()
            {
                clipboard::copy(&NSPasteboard::generalPasteboard(), Some(text));
            }
        }

        /// A menu item's enablement: once `validateMenuItem:` is defined
        /// AppKit asks about **every** item, so the default answer is `true` -
        /// Copy, Paste and Select All are always enabled as today, except while
        /// a program's view is over the terminal ([`TerminalPane::view_owns_item`]).
        /// Two more exceptions: Cut is grey if the dock has no selection or the editing
        /// gate is closed (`vicmd`, stale mirror, a command running); Paste
        /// Escaped Text is grey if there is no text on the pasteboard -
        /// Paste itself is always enabled as today and silent on an empty pasteboard.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            // No `return`: `define_class!` converts the `bool` to `Bool` at the
            // **end** of the body, an early return does not compile.
            let action = item.action();
            // An editor of the page or a browser of it has the keyboard.
            let editing = self
                .pane()
                .is_some_and(|pane| pane.page_editing().is_some() || pane.browser_has_keyboard());
            if editing
                && [sel!(cut:), sel!(copy:), sel!(paste:), sel!(selectAll:)]
                    .into_iter()
                    .any(|edit| action == Some(edit))
            {
                // An editor of the page or a browser has the keyboard: these four are its.
                true
            } else if self.pane().is_some_and(|pane| pane.view_owns_item(item)) {
                // A view over the terminal owns Edit: the terminal under it is not what is copied
                // or pasted into.
                false
            } else if action == Some(sel!(cut:)) {
                self.ivars()
                    .session
                    .get()
                    .is_some_and(|session| session.can_cut())
            } else if action == Some(sel!(pasteEscaped:)) {
                clipboard::read(&NSPasteboard::generalPasteboard()).is_some()
            } else {
                true
            }
        }

        /// Edit ▸ Paste (Cmd-V): pastes the pasteboard's text into the session.
        ///
        /// It enters through the `paste()` path: if mode 2004 is set it is
        /// wrapped in bracketed paste, otherwise written raw. Raw bytes do not
        /// touch `session.write`. If there is a selection in the dock the
        /// payload replaces it - the deletion is inside `paste()` too.
        ///
        /// **An image with no text** is not pasted - a terminal's paste is
        /// text - but a coding agent that reads the clipboard's image itself
        /// on ⌃V (Claude Code, Codex…) hears ⌃V in its place, as the key
        /// sends it ([`image_paste_key`]): ⌘V attaches a screenshot the way
        /// it pastes text. Anywhere else, and with no image either, Cmd-V is
        /// silent. Text wins over an image: what copies both (a cell from a
        /// spreadsheet) pastes as before. An empty string beside an image is
        /// no text - it would paste nothing and hide the image.
        ///
        /// **In a pane a server keeps** a program reads the server's clipboard, and a path of
        /// this Mac means nothing there: what a paste cannot carry goes to the server first
        /// ([`BateriView::paste_to_server`]). The files of a Finder copy are uploaded as a drop
        /// is, and an image with no text is put in bateri's paste folder there and its path is
        /// pasted, whatever runs in the pane. A plain `ssh` and a local pane are as above.
        ///
        /// **A page whose view has files** is given what is on the pasteboard that is a file
        /// ([`BateriView::paste_files`]) in place of any of this: the files of a Finder copy, or
        /// an image with no text, saved as a file of its own.
        #[unsafe(method(paste:))]
        fn paste_clipboard(&self, _sender: Option<&AnyObject>) {
            if self.paste_files(&NSPasteboard::generalPasteboard()) {
                return;
            }
            if self.pane().is_some_and(|pane| pane.page_editor_menu('v')) {
                return;
            }
            let Some(session) = self.ivars().session.get() else {
                return;
            };
            if self.pane().is_some_and(|pane| pane.hold_input(false)) {
                return;
            }
            let board = NSPasteboard::generalPasteboard();
            if self.paste_to_server(&board) {
                return;
            }
            if let Some(text) = clipboard::read(&board).filter(|text| !text.is_empty()) {
                session.paste(text.into_bytes());
            } else if clipboard::has_image(&board)
                && let Some(key) = self
                    .pane()
                    .and_then(|pane| image_paste_key(pane.local_program_kind()))
            {
                send_key(session, key);
            }
        }

        /// Edit ▸ Paste Escaped Text (⌃⌘V): makes the
        /// pasteboard's text writable to the shell **as a single argument** and
        /// pastes it - with the Finder drop's backslash if there is no line
        /// break, wholly in single quotes if there is
        /// ([`crate::quote::paste_quote`]). What follows is Paste's path
        /// (`Session::paste`: bracketed wrapping, replacing the dock selection).
        ///
        /// Here, not in `TerminalPane` (the `paste:` precedent):
        /// while the search field is focused the responder chain does not pass
        /// through this view and the item is grey - pasting escaped text into
        /// the field has no meaning.
        #[unsafe(method(pasteEscaped:))]
        fn paste_escaped(&self, _sender: Option<&AnyObject>) {
            let Some(session) = self.ivars().session.get() else {
                return;
            };
            if self.pane().is_some_and(|pane| pane.hold_input(false)) {
                return;
            }
            if let Some(text) = clipboard::read(&NSPasteboard::generalPasteboard()) {
                session.paste(paste_quote(&text).into_bytes());
            }
        }

        /// Edit ▸ Select All (⌘A): while the dock owns the caret and the line
        /// has text it selects the dock's whole `BUFFER`, otherwise the grid's
        /// whole scrollback (`Session::select_all`; Terminal.app's norm).
        ///
        /// The menu item is caught **before** `keyDown:` by
        /// `performKeyEquivalent:`, so ⌘A never reaches the shell and
        /// `keyDown:`'s Cmd allow list does not change (the tab shortcuts' path).
        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            if self.pane().is_some_and(|pane| pane.page_editor_menu('a')) {
                return;
            }
            if let Some(session) = self.ivars().session.get() {
                session.select_all();
            }
        }

        /// The view's y axis is from the top: the mouse point arrives in the grid's direction.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            // Let the mouse's y arrive in the grid's direction (from the top):
            // no flipping back in the translation, no `bounds.height` cut-off -
            // not a constant that drifts when the window size changes but the type's promise.
            true
        }

        /// Left button pressed: whether the gesture is the application's or
        /// the terminal's, the decision is given by `bt-core`
        /// ([`BateriView::button_event`]).
        ///
        /// The `buttonNumber()` gate stays: AppKit reserves this selector for
        /// the left button and another button falling here would be reported
        /// with the **wrong** button - right and middle have their own
        /// selectors. It does not pass to `super`: the default `NSView`
        /// behaviour knows nothing of selection and would swallow the event.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.note_interaction();
            if event.buttonNumber() != 0 {
                return;
            }
            self.ivars()
                .left_in_front
                .borrow_mut()
                .pressed(event.timestamp());
            self.button_event(event, MouseButton::Left, true);
        }

        /// A drag with the left button held - **the single selector of two
        /// gestures**. If the press was reported ([`Gesture::dragged`]) the
        /// motion goes as a report too; otherwise the active end is moved to
        /// the mouse's current place, the anchor is in `bt-core`
        /// (`Session::update_selection` only moves the end). Events that do not
        /// change the drawn range (staying in the same half, crossing a cell
        /// boundary) are filtered out at the session's range gate - no frame is requested.
        ///
        /// A drag without a press is swallowed: there is no `mouseDragged:`
        /// without `mouseDown:` but AppKit's word is not trusted - were there
        /// one it would move the previous selection's end.
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.page_drag(event) {
                return;
            }
            self.drag_event(event, MouseButton::Left);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            if self.page_drag(event) {
                return;
            }
            self.drag_event(event, MouseButton::Right);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            if event.buttonNumber() != 2 {
                // A page of the kit follows a button at the side that is held, as it does the
                // others; the grid drops the drag.
                self.page_drag(event);
                return;
            }
            if self.page_drag(event) {
                return;
            }
            self.drag_event(event, MouseButton::Middle);
        }

        /// AppKit's call to rebuild the cursor rects: automatically when the
        /// frame changes, with `invalidateCursorRectsForView:` when the
        /// buttons' place or the program's shape changes
        /// ([`BateriView::sync_cursor_rects`]).
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.program_cursor_rect();
            self.hand_cursor_rects();
        }

        /// AppKit asks for the pointer's shape again, though the pointer did not move: every write
        /// of the window's title, the window becoming key, a frame that changed. The arrow is
        /// `NSView`'s answer, so over a page the shape it was given last is said again: a page says
        /// one only as the pointer moves.
        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, event: &NSEvent) {
            if self.page_pointer_is_over()
                && let Some(shape) = self.ivars().page_shape.borrow().as_ref()
            {
                shape.set();
                return;
            }
            // SAFETY: `NSResponder`'s method, which takes the event and returns nothing.
            let _: () = unsafe { msg_send![super(self), cursorUpdate: event] };
        }

        /// AppKit's call to rebuild the tracking areas — the view's size or
        /// window changed: the scroll bar's strip moves with the right edge.
        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            self.track_scrollbar_strip();
            // SAFETY: `NSView`'s argumentless method returning nothing.
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
        }

        /// The pointer came into the scroll bar's strip column — the
        /// tracking area's entry ([`BateriView::track_scrollbar_strip`]); the
        /// exact region (above the dock, a bar to draw) is asked here.
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                self.page_pointer(&pane, event);
                return;
            }
            if self.is_strip_event(event) {
                let inside = self.scrollbar_region(event.locationInWindow()).is_some();
                self.set_scrollbar_hover(inside);
                // The marks may have moved while the pointer was away
                // (`recheck_block_hover`): the tip and the hand rects catch up.
                self.block_hover(event.locationInWindow(), inside);
            } else {
                // SAFETY: `NSResponder`'s `mouseEntered:` takes an `NSEvent`,
                // returns nothing.
                let _: () = unsafe { msg_send![super(self), mouseEntered: event] };
            }
        }

        /// The pointer left the strip — into the grid, or out of the window
        /// across its right edge: the bar is let go. A window-level
        /// `mouseMoved:` would see neither the exit nor an unfocused pane.
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                // A button held on the page keeps the pointer the page's: it is not told it left.
                if self.ivars().page_held.get() == 0 {
                    self.page_pointer_left(&pane);
                }
                return;
            }
            if self.is_strip_event(event) {
                self.set_scrollbar_hover(false);
                self.block_hover(event.locationInWindow(), false);
            } else {
                // SAFETY: `NSResponder`'s `mouseExited:` takes an `NSEvent`,
                // returns nothing.
                let _: () = unsafe { msg_send![super(self), mouseExited: event] };
            }
        }

        /// A modifier key went down or up: ⌘ shows or clears the link
        /// under the pointer without the pointer moving
        /// ([`BateriView::link_flags`]). Then `NSResponder`'s default, which
        /// passes the event along the chain.
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            // A page of the kit hears the modifiers alone: what shows while ⌥ is held.
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                pane.page_input(Input::Mods(crate::native_page::mods_of(event.modifierFlags())));
            }
            // A modifier key by itself, down or up: a program that asked to hear every key
            // hears it (`bt-core` says whether it did, and a key the menu took is not
            // released to one that never heard it go down).
            if let Some(session) = self.ivars().session.get() {
                let flags = event.modifierFlags();
                if let Some(modifier) = modifier_event(
                    event.keyCode(),
                    flags.0 as u64,
                    mods_of(flags),
                    flags.contains(NSEventModifierFlags::CapsLock),
                ) {
                    session.write_key_event(&modifier);
                }
            }
            self.link_flags(event);
            // SAFETY: `NSResponder`'s `flagsChanged:` takes an `NSEvent`, returns nothing.
            let _: () = unsafe { msg_send![super(self), flagsChanged: event] };
        }

        /// A buttonless motion. Since the window is opened with
        /// `setAcceptsMouseMovedEvents:` it arrives in **every window**, even
        /// if the mode is not on: the event's cost is a coordinate arithmetic
        /// and if the cell did not change `bt-core` is not called at all
        /// ([`BateriView::motion_event`]). Turning it on by mode would need
        /// publishing the mode to `bt-shell-macos`, i.e. a new piece of shared
        /// state; if a symptom is seen we return to that arm.
        ///
        /// The context row's parts ([`BateriView::footer_hover`]) are asked
        /// **before** the motion report and independently of it: the context
        /// line is outside the grid and the report path rejects that area. The
        /// ⌘-hovered link ([`BateriView::link_motion`]) likewise: its hit
        /// test also covers the fill band, which the report keeps rejecting.
        ///
        /// **The scroll bar's strip comes first** ([`BateriView::scrollbar_motion`]):
        /// a motion there is the bar's hover and goes no further — the
        /// strip's tracking area delivers it here too, so a motion handled
        /// twice must not reach the report twice.
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.note_interaction();
            // A debug page covers the terminal: the pointer is over the page, and the
            // terminal's scroll bar under it reacts to nothing.
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                self.page_pointer(&pane, event);
                return;
            }
            if self.scrollbar_motion(event) {
                return;
            }
            self.footer_hover(event);
            self.link_motion(event);
            self.motion_event(event, None);
        }

        /// Left button released: if the press was reported the release is
        /// reported too, otherwise the drag ends and the selection stays
        /// on screen (Cmd-C copies it).
        ///
        /// There is **no** `buttonNumber()` gate here and the asymmetry is
        /// deliberate: with a gate, an unexpected button number would leave
        /// `dragging` stale `true` and every later scroll would silently
        /// extend the old selection (the very state [`BateriView::follow_pointer`] closes).
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.ivars().left_in_front.borrow_mut().released();
            self.button_event(event, MouseButton::Left, false);
        }

        /// Right button: the report path, and where the terminal owns the press
        /// (mouse mode off, the fill band, the dock) the terminal's context menu
        /// ([`BateriView::context_menu`]): Copy, Paste and Select All, headed by
        /// the link's items on a link. The press selects nothing - it would
        /// produce an unexpected highlight, and Copy is for the selection already there.
        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.note_interaction();
            self.button_event(event, MouseButton::Right, true);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.button_event(event, MouseButton::Right, false);
        }

        /// The context menu's Paste ([`crate::context_menu`]): the pane right-clicked takes
        /// the keyboard first, then Edit ▸ Paste's own path - pasted text waits for a Return,
        /// which must reach the pane it was pasted into.
        #[unsafe(method(pasteFromMenu:))]
        fn paste_from_menu(&self, sender: Option<&AnyObject>) {
            if let Some(pane) = self.pane() {
                pane.focus();
            }
            // The method's Rust form takes the selector it answers first.
            self.paste_clipboard(sel!(paste:), sender);
        }

        /// An entry of the menu a debug page asked for was picked: its index is the item's tag.
        #[unsafe(method(pageMenuPicked:))]
        fn page_menu_picked(&self, sender: Option<&AnyObject>) {
            if let Some(item) = sender.and_then(|sender| sender.downcast_ref::<NSMenuItem>())
                && let Some(pane) = self.pane()
            {
                pane.page_menu_pick(usize::try_from(item.tag()).unwrap_or(usize::MAX));
            }
        }

        /// The link context menu's items ([`BateriView::link_menu`]): the menu's
        /// link is parked in the link state and taken by the item.
        #[unsafe(method(openLinkFromMenu:))]
        fn open_link_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_open_link();
        }

        /// A web address's own item: the system's browser whatever `[apps] open_links_with` says.
        #[unsafe(method(openInYourBrowserFromMenu:))]
        fn open_in_your_browser_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_open_in_your_browser();
        }

        #[unsafe(method(revealLinkFromMenu:))]
        fn reveal_link_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_reveal_link();
        }

        #[unsafe(method(copyLinkFromMenu:))]
        fn copy_link_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_copy_link();
        }

        /// A remote link's items: download to the download folder, to
        /// a chosen folder, and its scp path.
        #[unsafe(method(downloadLinkFromMenu:))]
        fn download_link_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_download(false);
        }

        #[unsafe(method(downloadLinkToFromMenu:))]
        fn download_link_to_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_download(true);
        }

        #[unsafe(method(copyScpPathFromMenu:))]
        fn copy_scp_path_from_menu(&self, _sender: Option<&AnyObject>) {
            self.menu_copy_scp_path();
        }

        /// Middle button and **beyond**: AppKit sends everything past the
        /// fourth button to this selector too, while X10's two bits carry only
        /// three buttons and `3` is reserved for release. If the number is not
        /// 2 the event is dropped - reporting it as the middle button would
        /// tell the application a **wrong** button.
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.note_interaction();
            if event.buttonNumber() != 2 {
                // A browser's room has the two at a mouse's side (back, forward) first; a page of
                // the kit is told the others and the grid drops them.
                if !self.page_side_button(event, true) {
                    self.page_extra(event, true);
                }
                return;
            }
            self.button_event(event, MouseButton::Middle, true);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            if event.buttonNumber() != 2 {
                if !self.page_side_button(event, false) {
                    self.page_extra(event, false);
                }
                return;
            }
            self.button_event(event, MouseButton::Middle, false);
        }

        /// A pinch. A browser under the fingers has it first (the engine zooms the view, or its
        /// page does); then a page of the kit hears it (a box of its that zooms takes it,
        /// `pencere_drive::Page::magnify`); on the grid it is nothing, as it was.
        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            self.note_interaction();
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                let at = self.page_point(event);
                let by = event.magnification() as f32;
                let phase = page_gesture_phase(event.phase());
                let mods = crate::native_page::mods_of(event.modifierFlags());
                if pane.page_pinch_in_room(at, by, phase) {
                    return;
                }
                pane.page_touch(|page| page.magnify(at, by, phase, mods));
                return;
            }
            // SAFETY: `NSResponder`'s `magnifyWithEvent:` takes an `NSEvent`, returns nothing.
            let _: () = unsafe { msg_send![super(self), magnifyWithEvent: event] };
        }

        /// A double tap with two fingers: a page of the kit hears it.
        #[unsafe(method(smartMagnifyWithEvent:))]
        fn smart_magnify_with_event(&self, event: &NSEvent) {
            self.note_interaction();
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                let at = self.page_point(event);
                pane.page_touch(|page| page.smart_magnify(at));
                return;
            }
            // SAFETY: as `magnifyWithEvent:`.
            let _: () = unsafe { msg_send![super(self), smartMagnifyWithEvent: event] };
        }

        /// A rotation: a page of the kit hears it, in degrees as AppKit says them (positive
        /// counter-clockwise).
        #[unsafe(method(rotateWithEvent:))]
        fn rotate_with_event(&self, event: &NSEvent) {
            self.note_interaction();
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                let at = self.page_point(event);
                let degrees = event.rotation();
                let phase = page_gesture_phase(event.phase());
                let mods = crate::native_page::mods_of(event.modifierFlags());
                pane.page_touch(|page| page.rotate(at, degrees, phase, mods));
                return;
            }
            // SAFETY: as `magnifyWithEvent:`.
            let _: () = unsafe { msg_send![super(self), rotateWithEvent: event] };
        }

        /// A swipe of three fingers: a page of the kit hears it. The system's own use of it
        /// (back and forward) is the responder chain's, which the grid still gives it.
        #[unsafe(method(swipeWithEvent:))]
        fn swipe_with_event(&self, event: &NSEvent) {
            self.note_interaction();
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                let (dx, dy) = page_swipe_step(event.deltaX(), event.deltaY());
                pane.page_touch(|page| page.swipe(dx, dy));
                return;
            }
            // SAFETY: as `magnifyWithEvent:`.
            let _: () = unsafe { msg_send![super(self), swipeWithEvent: event] };
        }

        /// The force of a press on a trackpad that feels it: a page of the kit hears it.
        #[unsafe(method(pressureChangeWithEvent:))]
        fn pressure_change_with_event(&self, event: &NSEvent) {
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                let at = self.page_point(event);
                let stage = u8::try_from(event.stage().clamp(0, 2)).unwrap_or(0);
                let force = event.pressure();
                let force = if force.is_finite() { force.clamp(0.0, 1.0) } else { 0.0 };
                pane.page_touch(|page| page.pressure(at, stage, force));
                return;
            }
            // SAFETY: as `magnifyWithEvent:`.
            let _: () = unsafe { msg_send![super(self), pressureChangeWithEvent: event] };
        }

        /// Wheel and trackpad: if the application asked for mouse reports -
        /// whichever screen - the wheel goes to the application as a wheel
        /// report; if not, on the alternate screen it goes as arrows, on the
        /// primary screen it scrolls the visible window into the scrollback.
        /// Scrolling the window shows the scroll bar (`bt-gpu` draws it): the
        /// poke is **here**, at the input's gate, because what shows the bar is
        /// scrolling input, never output ([`BateriView::poke_scrollbar`]).
        ///
        /// The decision by mode is in `bt-core` (`Session::scroll_wheel`); this
        /// supplies the line, the pointer's cell and Shift. The horizontal
        /// delta is ignored - there is nothing to scroll horizontally
        /// (the horizontal wheel report, 66/67, is out of scope). macOS turns
        /// Shift+wheel on a classic mouse into a horizontal delta, so Shift's
        /// arm on this path mostly comes from the trackpad.
        ///
        /// If scrolling happens in the middle of a held drag the selection's
        /// end moves to the cell **now** under the mouse
        /// ([`BateriView::follow_pointer`]).
        ///
        /// **There are two arms** and the chooser is `ViewIvars::smooth_scroll`:
        /// the smooth arm ([`BateriView::smooth_scroll_wheel`]) sends the
        /// fractional amount and the intent, the line arm (the body below) is
        /// the very path from before `"on"`, byte for byte - the fallback of
        /// `smooth_scroll = "off"`, Reduce Motion and `cursor_motion = "snap"`.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.note_interaction();
            // A page of the kit's covers the terminal: the pane scrolls its boxes, with AppKit's
            // deltas (the person's speed, direction and momentum are in them: the events keep
            // coming after the fingers lift) and the part of the gesture each is.
            if let Some(pane) = self.pane()
                && pane.page_is_up()
            {
                // A wheel's line is a dozen points; a trackpad says its points.
                let step = if event.hasPreciseScrollingDeltas() { 1.0 } else { 12.0 };
                let dx = -(event.scrollingDeltaX() as f32) * step;
                let dy = -(event.scrollingDeltaY() as f32) * step;
                let at = self.page_point(event);
                let precise = event.hasPreciseScrollingDeltas();
                let mods = crate::native_page::mods_of(event.modifierFlags());
                for phase in page_wheel_phases(event.phase(), event.momentumPhase()) {
                    let (dx, dy) = if *phase == Phase::Begin { (0.0, 0.0) } else { (dx, dy) };
                    pane.page_wheel(at, dx, dy, *phase, precise, mods);
                }
                return;
            }
            let Some(session) = self.ivars().session.get() else {
                return;
            };
            let Some((metrics, _)) = self.ivars().metrics.get() else {
                return;
            };
            let Some(window) = self.window() else {
                return;
            };
            // A trackpad is in points: the unit is the cell height, lowered
            // from physical pixels to points (the measure comes physical from
            // `bt-gpu`). A classic wheel already gives lines.
            let unit = if event.hasPreciseScrollingDeltas() {
                f64::from(metrics.cell_px().1) / window.backingScaleFactor()
            } else {
                1.0
            };
            let carry = &self.ivars().scroll_carry;
            if event.phase().contains(NSEventPhase::Began) {
                carry.set(0.0);
            }
            if self.ivars().smooth_scroll.get() {
                self.smooth_scroll_wheel(event, session, unit);
                return;
            }
            let (lines, rest) = wheel_lines(event.scrollingDeltaY(), unit, carry.get());
            carry.set(rest);
            if lines == 0 {
                return;
            }
            if self.dock_wheel(event, session, lines) {
                return;
            }
            // The pointer's cell enters the report in mouse mode; its half does
            // not (`bt-core` does not read it). A point beyond the edge sticks,
            // `None` only on a zero-size grid.
            //
            // **The fill rejection does not apply here** and zero is passed
            // deliberately: the point here is not a selection end but a
            // coordinate going to the report, and had it been rejected this
            // `else` would have dropped **all** of the scrolling - a user who
            // took the pointer onto the band while it is on screen could not
            // scroll at all. A point above the band enters the report as row 0
            // as today: the application does not know about the fill anyway, it
            // is a terminal drawing.
            let Some(pointer) =
                self.window_point_pointer(event.locationInWindow(), OutOfGrid::CLAMP)
            else {
                return;
            };
            let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
            // Line path: the fractional amount is the line itself and the intent
            // is whole lines - the scroll arm goes through today's `scroll_locked` too.
            let wheel =
                session.scroll_wheel(f64::from(lines), lines, ScrollIntent::Lines, pointer, shift);
            // The scroll arm shows the bar, **zero included**: a wheel that
            // could not move at either end still says "this is the end". A
            // report or an arrow is the application's, not a scroll.
            if matches!(wheel, Wheel::Scrolled(_)) {
                self.poke_scrollbar();
            }
            match wheel {
                Wheel::Scrolled(0) | Wheel::Ignored => carry.set(0.0),
                Wheel::Scrolled(_) => self.follow_pointer(session),
                // The window did not scroll, the application draws its own
                // screen: the selection end does not move, the remainder is kept
                // (`ViewIvars::scroll_carry`).
                Wheel::Sent => {}
            }
        }

        /// The **arbitration** of a keystroke - five arms, and the order is the contract.
        ///
        /// The first four arms do **not enter** AppKit's text stack
        /// (`interpretKeyEvents:`) and each has its own rationale for not entering:
        ///
        /// 1. **A Cmd event** is swallowed (`reaches_terminal`); **the
        ///    exceptions** are in the closed allow list (⌘⌫ → `\x15`, ⌘← →
        ///    `\x01`, ⌘→ → `\x05`) and they also do **not enter** the stack,
        ///    going straight to [`encode_key`]. Had they entered the stack,
        ///    ⌘⌫ would become `deleteToBeginningOfLine:` there and ⌘←/⌘→
        ///    `moveToBeginningOfLine:`/`moveToEndOfLine:`, and
        ///    `doCommandBySelector:` would silently swallow all three; ⌘T
        ///    would reach `insertText:` and type `t` into the shell.
        /// 2. **Shift+PgUp/PgDn** is the terminal's scrolling
        ///    ([`page_scroll`]). The arm is **before** Control's, because
        ///    `page_scroll` does not ask about modifiers other than Shift -
        ///    Ctrl+Shift+PgUp scrolls today too and had the order been
        ///    reversed that key would have fallen to `\e[5~`.
        /// 3. **The dock selection's keys** ([`dock_key`]) are offered to
        ///    `Session::dock_key` before the stack, which would hand ⌫ and the
        ///    arrows to `doCommandBySelector:`; not while a composition is
        ///    pending (⌫ must cancel it). A key the session does not consume
        ///    falls through to the arms below.
        /// 4. **A Control event** goes straight to [`encode_key`]. It cannot
        ///    be left to AppKit to choose its arm: numpad Enter's `characters`
        ///    is U+0003 (Ctrl-C's byte) and Ctrl-Y's shares U+0019 with
        ///    Shift+Tab - if the stack chose the wrong arm every command would
        ///    be interrupted. A side gain: the Ctrl+Shift+Tab and Ctrl+numpad
        ///    Enter debts stay in their present state. **The cost, by name:** a
        ///    pending composition is not torn down by this arm - typing `^C`
        ///    after Option+ü and then `a` may produce `ã`, because the stack is
        ///    still waiting for the dead key. It was not measured and no
        ///    defence was built: putting the arm into the stack would leave
        ///    numpad Enter's U+0003 to AppKit's choice, so the trade is "every
        ///    command may be interrupted" against "a rare accent".
        /// 5. **The rest** is given to the stack; if the stack did not take the
        ///    event ([`ViewIvars::consumed`]), or committed text and also named
        ///    a command for it ([`ViewIvars::commanded`]), it falls to
        ///    `encode_key` anyway.
        /// A key went up: a page of the kit's is told, as it was told the key that went down;
        /// the terminal's program is told too if it asked to hear releases **and** heard the
        /// key go down (`Session::write_key_event` pairs them: a key the menu or the dock took
        /// has no release to tell). Then `NSResponder`'s own, which passes it along the chain.
        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            if let Some(pane) = self.pane()
                && pane.page_key_up(event)
            {
                return;
            }
            if let Some(session) = self.ivars().session.get() {
                let chars = event
                    .characters()
                    .map(|chars| chars.to_string())
                    .unwrap_or_default();
                let key = key_press(event, &chars);
                session.write_key_event(&key_event_of(event, KeyPhase::Release, key, None));
            }
            // SAFETY: `NSResponder`'s `keyUp:` takes an `NSEvent`, returns nothing.
            let _: () = unsafe { msg_send![super(self), keyUp: event] };
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.note_interaction();
            // A debug page of the kit's covers the terminal: its keys are the page's.
            if let Some(pane) = self.pane()
                && pane.page_key(event)
            {
                return;
            }
            let flags = event.modifierFlags();
            let Some(session) = self.ivars().session.get() else {
                return;
            };
            // `characters` gives the state with modifiers applied (Option-held
            // "ø", Ctrl-C → U+0003); the raw key code would be
            // `charactersIgnoringModifiers` and would require us to reimplement
            // the keyboard layout. Its absence (a pure modifier key) silences
            // the two arms below but **does not silence the stack**: on a
            // composition's first stroke `characters` is empty and a dead key
            // starts exactly there.
            //
            // It is read **before** the Cmd arm: the allow list's criterion is
            // now the key's identity, not its flags.
            let mut chars = event.characters().map(|c| c.to_string());
            // While Command is held a key is a shortcut, not input. The menu
            // catches it first with `performKeyEquivalent:` (Cmd-C/V/Q/,,
            // Cmd +/−/0); what it does not catch arrives here and is
            // **swallowed** (`reaches_terminal`) - except the three keys in the
            // allow list (⌘⌫, ⌘←, ⌘→).
            if !reaches_terminal(flags, chars.as_deref()) {
                return;
            }
            // Typing ends the dock's arrival scene (a key that is a shortcut,
            // swallowed above, does not): whoever types is waiting for no
            // entrance.
            self.skip_arrival();
            let command = flags.contains(NSEventModifierFlags::Command);
            // Shift+PgUp/PgDn is the terminal's scrolling, not the
            // application's key - but only if the session accepts. On the
            // alternate screen scrolling is refused (`None`) and the key goes
            // to the application by the path below as a plain PgUp: in less/vim
            // Shift+PgUp turns the page too, it is not swallowed. How many
            // lines a page is is `bt-core`'s decision (`scroll_page`).
            let shift = flags.contains(NSEventModifierFlags::Shift);
            if let Some(chars) = chars.as_deref()
                && let Some(pages) = page_scroll(chars, shift)
                && let Some(moved) = session.scroll_page(pages)
            {
                // A page scroll shows the bar, at the end too (the wheel's rule).
                self.poke_scrollbar();
                if moved != 0 {
                    self.follow_pointer(session);
                }
                return;
            }
            let ctrl = flags.contains(NSEventModifierFlags::Control);
            let option = flags.contains(NSEventModifierFlags::Option);
            // **A pane whose terminal waits for its connection takes the key**
            // (after the scrolling above, which is the pane's own and works on
            // the last screen): nothing of it goes to the terminal, the system
            // beeps, and ⏎ — plain, numpad Enter too — is the wait's one key:
            // try now, or log in. Before the stack and the dock's keys: an
            // accent composed into the wait is a line nobody will read.
            if let Some(pane) = self.pane()
                && pane.setup_key(
                    event.timestamp(),
                    setup_key_of(flags, chars.as_deref()),
                    event.isARepeat(),
                )
            {
                return;
            }
            if let Some(pane) = self.pane()
                && pane.hold_input(is_plain_enter(flags, chars.as_deref())) {
                    return;
                }
            // The key with no modifier applied: `c` for ⌃⇧C, `[` for ⌃[ whose
            // `characters` is Esc's. A program that asked for the kitty
            // protocol is told the key by it (`KeyPress::bare`).
            let bare = bare_of(event);
            // **The dock selection's keys**, BEFORE the stack: ⌫
            // and the arrows would fall to `doCommandBySelector:` in the stack
            // and take their bytes from `encode_key`, i.e. instead of deleting
            // the selection they would delete one character. A key that is not
            // consumed (gate closed, no selection, another key) follows its
            // present path below and input removes the selection.
            // **Not asked while a composition is pending**: ⌫ must cancel it
            // (had the ⌫ after Option+e not gone to the stack the next letter
            // would come out accented; found in code review).
            if self.ivars().marked_text.borrow().is_empty()
                && let Some(chars) = chars.as_deref()
                && let Some(key) = dock_key(KeyPress {
                    chars,
                    shift,
                    ctrl,
                    option,
                    command,
                    bare,
                })
                && session.dock_key(key)
            {
                return;
            }
            // `!command` is where the allow list is **applied**: the three keys that pass
            // the allow list do not enter the stack either. Had they, the stack
            // would turn them into
            // `deleteToBeginningOfLine:`/`moveToBeginningOfLine:`/`moveToEndOfLine:`,
            // `doCommandBySelector:` would silently swallow them and the arms
            // below would never see their bytes.
            if !ctrl && !command {
                // **A program that asked to hear every key** hears a key that types text as
                // the key it is, with its press, repeat and release, and not as the text
                // the stack would give: the stack cannot say a key was released. It is for
                // the plain keys of a layout only: Option composes text, a dead key or an
                // input method's composition is text no key made, and all three
                // keep going through the stack (their text arrives as `insertText:` and
                // a program that asked for the text hears `CSI 0 ; ; text u`).
                if !option
                    && let Some(text) = chars.as_deref().filter(|text| is_text(text))
                    && self.ivars().marked_text.borrow().is_empty()
                    && session.reports_every_key()
                    && types_with_a_layout(self)
                {
                    let key = KeyPress {
                        chars: text,
                        shift,
                        ctrl,
                        option,
                        command,
                        bare,
                    };
                    let legacy = KeyInput::Bytes(std::borrow::Cow::Owned(text.as_bytes().to_vec()));
                    session.write_key_event(&key_event_of(
                        event,
                        phase_of(event),
                        key,
                        Some(legacy),
                    ));
                    return;
                }
                // The text stack: it holds the dead-key state and when the
                // composition completes it gives the text back with
                // `insertText:`. The flag is lowered **before** the call; since
                // the stack calls us again, the ivar carries the answer, not
                // `keyDown:`'s stack frame. `commanded` and `committed` are
                // lowered beside it: the three are one answer.
                self.ivars().consumed.set(false);
                self.ivars().commanded.set(false);
                self.ivars().committed.borrow_mut().clear();
                // A one-event array: the stack consumes it synchronously and
                // the read below is valid after the return.
                self.interpretKeyEvents(&NSArray::from_slice(&[event]));
                let committed = self.ivars().committed.take();
                if stack_kept_the_key(
                    self.ivars().consumed.get(),
                    &committed,
                    self.ivars().commanded.get(),
                ) {
                    return;
                }
                // The text is out; **only the key's own part** of
                // `characters` follows it. A dead key followed by Return
                // brings `"´\r"` and the accent has already gone through
                // `insertText:` - sent whole, the shell would run `´´`
                // ([`key_after_commit`]). With nothing committed the cut
                // leaves the string as it is.
                chars = chars
                    .as_deref()
                    .map(|c| key_after_commit(c, &committed).to_owned());
            }
            // An event the stack did not take (or never visited): function
            // keys, Enter/Tab/Esc/Backspace, Control letters, Option
            // navigation/deletion (the stack gives them to `doCommandBySelector:`
            // and that method only records that it came) and ⌘⌫/⌘←/⌘→ that
            // passed the allow list. **And a key the stack committed text for
            // and named a command for** (Korean Return mid-syllable, a dead key
            // then Return): its text is already out, the key's own bytes follow.
            //
            // We do not pass to `super`: `NSResponder::keyDown:` beeps on a key
            // it does not recognise and every arrow key in the terminal would beep.
            let Some(chars) = chars else {
                return;
            };
            let key = KeyPress {
                chars: &chars,
                shift,
                ctrl,
                option,
                command,
                bare,
            };
            // What the key sends where nobody asked for more, and the key itself for the program
            // that did (`bt-core` chooses).
            session.write_key_event(&key_event_of(event, phase_of(event), key, encode_key(key)));
        }
    }

    /// The side of AppKit's text stack facing this view. All **11 required**
    /// methods of the protocol are here: `objc2-app-kit` marks none of them
    /// `#[optional]` and `define_class!` panics in a debug assertion on any
    /// that is missing - partial conformance is not an option.
    ///
    /// Three **write** the composition state (`insertText:`,
    /// `setMarkedText:`, `unmarkText`), three **read** it (`selectedRange`,
    /// `markedRange`, `hasMarkedText`); `doCommandBySelector:` only records
    /// that a command came and the remaining four give fixed answers - each
    /// with its own "why".
    unsafe impl NSTextInputClient for BateriView {
        /// The composition completed (or a plain letter arrived): the text goes to the PTY.
        ///
        /// The argument is `&AnyObject` - the stack can send an `NSString`
        /// **or** an `NSAttributedString`. The **single** decoding rule:
        /// downcast to `NSString`, failing that
        /// `NSAttributedString::string()`; if it is neither, the event is
        /// **not counted as consumed** and `keyDown:` drops it to
        /// `encode_key` - silently swallowing a type we do not recognise would
        /// lose the key altogether.
        ///
        /// `replacement_range` is ignored: we have no document the stack could
        /// edit, what is typed flows straight to the PTY and the owner of the
        /// line is the shell. **It has a known consequence**: when the accent
        /// popover has a letter chosen the call becomes
        /// `insertText:"é" replacementRange:{n-1,1}`, i.e. "replace the last
        /// letter with this"; since we skip the range, `eé` goes to the shell.
        /// The popover is off (`app::disable_press_and_hold`) and so the path is
        /// dead today; if that suppression does not hold this is the **silent
        /// half** of the symptom (the noisy half being that a held key does
        /// not repeat).
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, replacement_range: NSRange) {
            // A browser with the keyboard is where the text goes: as its key's text, or an input
            // method's commit.
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                if let Some(text) = resolve_text(string) {
                    browsers.insert(text);
                }
                return;
            }
            // An editor of the page with the keyboard is where the text goes — from a key, an
            // input method's commit, the character viewer, dictation — in place of the range
            // the system names, where it names one and nothing is composed.
            if let Some(pane) = self.pane()
                && let Some(editors) = pane.page_editing()
            {
                if let Some(text) = resolve_text(string) {
                    match range_of(replacement_range) {
                        Some(replace) if editors.marked().is_none() => {
                            let end = text.encode_utf16().count();
                            editors.compose(&text, (end, 0), Some(replace));
                            editors.unmark();
                        }
                        _ => editors.type_text(&text),
                    }
                }
                pane.page_edited();
                return;
            }
            // The composition is cleared **before the decoding rule**: even if
            // a type we do not recognise arrives the stack has finished that
            // composition, and had the state stayed there `hasMarkedText` would
            // say `true` forever.
            self.composition_typed();
            let Some(text) = resolve_text(string) else {
                return;
            };
            // The flag **before the session**: the invariant is "the stack took
            // this event", not "bytes were written". If the session is not yet
            // attached the key is lost but `encode_key` does not send it a second time.
            self.ivars().consumed.set(true);
            // What went out is noted for `keyDown:`: should the stack also
            // name a command for this event, the key's `characters` may
            // repeat it in front ([`key_after_commit`]).
            self.ivars().committed.borrow_mut().push_str(&text);
            // `type_text`, not `write`: if there is a selection in the dock the
            // letter is typed in its place.
            if let Some(session) = self.ivars().session.get() {
                session.type_text(&text);
            }
        }

        /// An editing command the stack recognises (Enter → `insertNewline:`,
        /// Tab → `insertTab:`, Esc → `cancelOperation:`, `^A` →
        /// `moveToBeginningOfParagraph:`…): **nothing is done here**, only
        /// [`ViewIvars::commanded`] is raised.
        ///
        /// The method cannot be left without a body, even an empty one:
        /// otherwise `NSResponder`'s default runs and **beeps** on a selector it
        /// does not recognise - the very rationale for not passing to `super`
        /// in `keyDown:`, through a new door. `consumed` is not set, so a
        /// command alone falls to `encode_key` and its bytes come from where
        /// they always did.
        ///
        /// **The record is for the command that follows a commit.** Korean
        /// 2-Set sends `insertText:"한"` and then `insertNewline:` for one
        /// Return; `insertText:` has raised `consumed`, and without this flag
        /// `keyDown:` would stop there and the Return would be lost
        /// ([`stack_kept_the_key`]).
        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, selector: Sel) {
            // In a browser the key the system's text did not take is the browser's: the key is sent
            // as it came, with the command's name beside it for the engine to run (as Chrome does).
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                browsers.commanded(&selector.name().to_string_lossy());
                return;
            }
            // In an editor of the page, the key the system's text did not take is the editor's.
            if let Some(pane) = self.pane()
                && pane.page_editing().is_some()
            {
                pane.page_editor_command();
                return;
            }
            self.ivars().commanded.set(true);
        }

        /// The composition continues (a dead key was pressed, not yet
        /// completed): it is kept and shown at the caret, the input method's
        /// caret at the end of the part it selects.
        ///
        /// This method sets the flag too ([`ViewIvars::consumed`]): the
        /// invariant is "the stack took the event", not "text arrived".
        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &AnyObject,
            selected_range: NSRange,
            replacement_range: NSRange,
        ) {
            // A browser draws what is composed itself: the engine is told it, and the part of it
            // the input method selects.
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                if let Some(text) = resolve_text(string) {
                    browsers.compose(text, (selected_range.location, selected_range.length));
                }
                return;
            }
            // An editor of the page draws what is composed, in its document, the part of it the
            // input method selects with it.
            if let Some(pane) = self.pane()
                && let Some(editors) = pane.page_editing()
            {
                if let Some(text) = resolve_text(string) {
                    let selected = (selected_range.location, selected_range.length);
                    editors.compose(&text, selected, range_of(replacement_range));
                }
                pane.page_edited();
                return;
            }
            let Some(text) = resolve_text(string) else {
                return;
            };
            self.ivars().consumed.set(true);
            // `NSNotFound` says no place: past any text's end, i.e. its end.
            self.compose(text, selected_range.location.saturating_add(selected_range.length));
        }

        /// The composition was cancelled or completed. The flag is **not
        /// set**: the stack also calls this from outside `keyDown:` (focus
        /// loss, mouse) and such a call does not count as consuming a key event.
        ///
        /// **A deliberate deviation from the contract:** Apple says "accept the
        /// marked text as if it were typed normally", we **discard** it. The
        /// reason is that we have no document to undo: `insertText:` flows the
        /// bytes straight to the PTY and the shell takes them into its line, so
        /// "accepting" would mean writing the pending accent somewhere the user
        /// never wanted. The cost stays, by name - clicking the window in the
        /// middle of a composition silently drops the pending `~`; alacritty and
        /// ghostty do the same thing in the same place.
        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                browsers.unmark();
                return;
            }
            // In an editor of the page what was composed is a document's text: it stays, as
            // Apple's contract says, typed.
            if let Some(pane) = self.pane()
                && let Some(editors) = pane.page_editing()
            {
                editors.unmark();
                pane.page_edited();
                return;
            }
            self.compose(String::new(), 0);
        }

        /// The selection range. Our model is one sentence: **document =
        /// composition text, caret at its end**. The selection in the
        /// terminal's grid (made with the mouse) does not enter this question -
        /// it is `bt-core`'s selection and not a text the stack could edit.
        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            // A browser's caret is the page's: only what is composed is known here.
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                return NSRange::new(browsers.marked().encode_utf16().count(), 0);
            }
            // An editor of the page is a document: its main selection.
            if let Some(editors) = self.pane().and_then(|pane| pane.page_editing()) {
                return editors
                    .selected()
                    .map_or(EMPTY_RANGE, |(start, len)| NSRange::new(start, len));
            }
            NSRange::new(self.marked_utf16_len(), 0)
        }

        /// The marked range; `NSNotFound` if there is no composition - the
        /// contract's counterpart of "nothing is marked", not a zero-length range.
        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            if let Some(browsers) = self.pane().and_then(|pane| pane.page_browsers())
                && browsers.has_keyboard()
            {
                return match browsers.marked().encode_utf16().count() {
                    0 => EMPTY_RANGE,
                    len => NSRange::new(0, len),
                };
            }
            if let Some(editors) = self.pane().and_then(|pane| pane.page_editing()) {
                return editors
                    .marked()
                    .map_or(EMPTY_RANGE, |(start, len)| NSRange::new(start, len));
            }
            match self.marked_utf16_len() {
                0 => EMPTY_RANGE,
                len => NSRange::new(0, len),
            }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            // No `return`: `define_class!` converts the `bool` at the end of the body.
            let browser = self
                .pane()
                .and_then(|pane| pane.page_browsers())
                .filter(|browsers| browsers.has_keyboard());
            match (browser, self.pane().and_then(|pane| pane.page_editing())) {
                (Some(browsers), _) => !browsers.marked().is_empty(),
                (None, Some(editors)) => editors.marked().is_some(),
                (None, None) => !self.ivars().marked_text.borrow().is_empty(),
            }
        }

        /// There is **no** document the stack could read back: everything
        /// typed flows to the PTY and the grid's content is `bt-core`'s, not
        /// the text stack's. `None` = "I have no text in this range".
        ///
        /// `actual_range` is not written: since we return no range there is no
        /// real range to fill in (Apple's contract).
        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            range: NSRange,
            actual_range: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            // An editor of the page has a document to read back.
            self.editor_substring(range, actual_range)
        }

        /// The attributes marked text can carry: **none**. The empty array
        /// says "I cannot apply underline, colouring, ruby - none of them":
        /// the whole composition is drawn alike, with one underline of ours.
        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        /// The rectangle the text input system anchors its surfaces to - the
        /// input source indicator (🌐/fn, a layout change), the accent
        /// popover, a candidate window - **in screen coordinates**.
        ///
        /// It is the **caret's**: the drawn frame's insertion point
        /// ([`bt_gpu::Origin::caret`]) - the caret's painted rectangle in the
        /// grid or the dock, or the cell of a cursor the program hid, which
        /// is where a program drawing its own caret leaves it; while a text is
        /// composed, the cell that text starts in. The view's own
        /// rectangle is not an answer: the indicator stood at the pane's
        /// top-left corner, far from where one types.
        ///
        /// With no insertion point (the cursor scrolled out of the window, no
        /// frame drawn yet) the answer is a cell-high, zero-width line at the
        /// view's bottom-left: the content sits on the window's bottom, so the
        /// caret is there or below. For a view without a window (not yet
        /// attached) there is no space to convert to, the answer is zero.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect_for_character_range(
            &self,
            range: NSRange,
            actual_range: NSRangePointer,
        ) -> NSRect {
            // We say we satisfy the whole asked range: we return a single
            // rectangle and that rectangle belongs to the whole range.
            // SAFETY: the pointer is either null or a valid `NSRange` on the
            // caller's stack; that is AppKit's contract.
            unsafe {
                if let Some(actual) = actual_range.as_mut() {
                    *actual = range;
                }
            }
            // A browser: about where the person pressed in it, the protocol saying no more of the
            // caret.
            if let Some(pane) = self.pane()
                && let Some(rect) = pane.browser_caret_on_screen()
            {
                return rect;
            }
            // An editor of the page: the box of the place the range starts at.
            if let Some(pane) = self.pane()
                && let Some(editors) = pane.page_editing()
            {
                return editors
                    .rect(range.location)
                    .and_then(|rect| pane.page_rect_on_screen(rect))
                    .unwrap_or(NSRect::ZERO);
            }
            let Some(window) = self.window() else {
                return NSRect::ZERO;
            };
            let caret = self
                .origin()
                .and_then(Origin::caret)
                .and_then(|caret| self.px_rect(caret))
                .unwrap_or_else(|| self.bottom_left_line());
            window.convertRectToScreen(self.convertRect_toView(caret, None))
        }

        /// Which character a point on screen corresponds to: **we have no
        /// answer**. The stack asks this to select text by dragging, and the
        /// grid's selection is our own path (`mouseDragged:`), not the
        /// stack's. `NSNotFound` is the contract's "I have no character at this point".
        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, point: NSPoint) -> NSUInteger {
            // An editor of the page has an answer: the place of its text under the point.
            self.pane()
                .and_then(|pane| {
                    let editors = pane.page_editing()?;
                    editors.index_at(pane.page_point_from_screen(point)?)
                })
                .unwrap_or(NOT_FOUND)
        }
    }

    /// The side of the drop from Finder facing this view. **All** of the
    /// protocol's methods are `#[optional]` - the very opposite of
    /// `NSTextInputClient` - so two suffice: the one that says the drop is
    /// accepted and the one that writes it.
    ///
    /// `prepareForDragOperation:` is deliberately absent: on an unimplemented
    /// method AppKit assumes "yes" and moves straight to
    /// `performDragOperation:`, so the body to write would be a constant `true`.
    unsafe impl NSDraggingDestination for BateriView {
        /// The pointer entered the window with the drop: the answer is **copy**
        /// - unless an upload sheet (probe included) is in progress in this tab.
        ///
        /// The type filtering was done at registration
        /// (`registerForDraggedTypes` in [`BateriView::new`]): this method is
        /// called only if there is a file URL on the pasteboard. The only thing
        /// asked is the sheet of the upload to the remote directory: two
        /// sheets cannot open on top of each other and a drop arriving
        /// meanwhile would be rejected in `performDragOperation:` - showing "+"
        /// would be a lie. While an upload is **flowing** the drop is accepted:
        /// it enters the queue.
        ///
        /// **Copy**, not move: the file in Finder must stay in place, we only
        /// write its path. A page whose view has files is told what is over it and
        /// where ([`BateriView::dragged_over`]), at the entering and at every move
        /// (`draggingUpdated:`), which is why that method is implemented: on a target that
        /// does not implement it AppKit keeps the answer given here.
        ///
        /// **The session is not asked and the asymmetry stands deliberately:**
        /// `performDragOperation:` below returns `false` while no session is
        /// attached, so the cursor may show "+" and the drop go back with a
        /// "poof". Asking here too would equalise the two answers but the
        /// criterion would be wrong - this method runs at the **start** of the
        /// drag and if there is no session at that moment it may have been born
        /// by the time of release. The absence of a session in the window is
        /// already unreachable ([`ViewIvars::session`]: since the run loop does
        /// not turn between the view and the session no event can fall in
        /// between), so there is no frame in which the asymmetry could be seen;
        /// let its name stay here anyway.
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.ivars().drag_told.set(None);
            if let Some(answer) = self.carried_over(sender) {
                // bateri's own carry: a pane that takes files has been told what is over it.
                return answer;
            }
            self.ivars()
                .drag_count
                .set(dropped_paths(&sender.draggingPasteboard()).len());
            self.ivars().drag_told.set(None);
            self.dragged_over(sender)
        }

        /// The drag moved over the view: the same answer, and the page of a view with files
        /// is told where the files are now.
        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if let Some(answer) = self.carried_over(sender) {
                return answer;
            }
            self.dragged_over(sender)
        }

        /// The drop was released: in a local session the paths are escaped and
        /// written to the input line; **in a remote session** a local path is
        /// not written to the remote shell - the drop is uploaded to the remote
        /// directory (the confirmation sheet and the queue are in
        /// `crate::uploader`) and no path is pasted on its own. **On a plain
        /// `ssh`** (not a terminal a server keeps, [`TerminalPane::server_target`])
        /// the drop is refused: bateri does nothing on that server, and the local
        /// path is no more written to its shell.
        ///
        /// The output is [`Session::paste`] - **not** `session.write`: the
        /// bracketed paste wrapping and the dock exception come free from there.
        /// While the dock owns the line a single-file drop enters
        /// the dock "as if typed" (`Session::can_be_typed`; a backslash is not a
        /// control character, it passes the raw branch without trouble) and this
        /// is the **right** behaviour: the user sees the drop as the
        /// continuation of the line being typed.
        ///
        /// There are two reasons for `false` and both are "there is nothing to
        /// write": the session is not yet attached, or no readable path came out
        /// of the drop. AppKit shows this as the drop's rejection - silently
        /// saying `true` would show the user that something happened when
        /// nothing did.
        ///
        /// There is **no** early `return` in the body and there cannot be:
        /// `define_class!` converts the answer to ObjC's `BOOL` and the
        /// conversion is applied only to the **tail expression**, so a `return
        /// false` would conflict with the outer signature and break the compilation.
        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.ivars().drag_count.set(0);
            self.ivars().drag_told.set(None);
            if let Some(pane) = self.pane() {
                pane.files_drag_left();
            }
        }

        /// The drag ended over the pane, taken or not.
        #[unsafe(method(draggingEnded:))]
        fn dragging_ended(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) {
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            match crate::carry::taken(sender) {
                // bateri's own carry first, then files: the one rule of the order. An address that
                // is no file goes to a page, or nowhere. The files it promised are of no use to a
                // terminal pane, and nobody else will ask for them: they are let go of.
                Some(carry) => match self.take_pane_files(sender, &carry) {
                    // A pane that takes files was given them: the record of the drag is kept
                    // for the bytes it reads later, and ends with the last of them.
                    Some(true) => true,
                    // A pane that takes files turned it away, or a terminal pane takes it.
                    other => {
                        let taken = other.unwrap_or_else(|| self.take_carry(&carry, sender));
                        crate::carry::release(sender);
                        taken
                    }
                },
                None => match self.drop_address(sender) {
                    Some(taken) => taken,
                    None => self.drop_files(sender),
                },
            }
        }
    }

    /// **The view is also a drag source**: a ⌘-drag of a remote link
    /// is a file promise to Finder ([`crate::promise::begin_drag`]).
    unsafe impl NSDraggingSource for BateriView {
        /// Copy only, inside and outside the application: the remote item
        /// stays where it is, a copy lands where it is dropped.
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }

        /// The drag ended: with no drop its promise's delegate is let go.
        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn session_ended(
            &self,
            session: &NSDraggingSession,
            _at: NSPoint,
            operation: NSDragOperation,
        ) {
            if let Some(pane) = self.pane() {
                pane.finder_drag_ended(session, operation);
            }
        }
    }
);

/// The first web address on the pasteboard that is not a file ([`links::is_web_address`] says
/// which is one): what Safari, a link of another application or a terminal's own link gives.
fn dropped_address(board: &NSPasteboard) -> Option<String> {
    let classes: Retained<NSArray<AnyClass>> = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: both conditions of the signature are met - the class array carries a real class
    // (`NSURL`) and no options dictionary is given (`None`).
    let objects = unsafe { board.readObjectsForClasses_options(&classes, None) }?;
    objects
        .iter()
        .filter_map(|object| {
            object
                .downcast_ref::<NSURL>()
                .filter(|url| !url.isFileURL())
                .and_then(NSURL::absoluteString)
                .map(|text| text.to_string())
        })
        .find(|text| bt_shell_common::links::is_web_address(text))
}

/// The file-system paths of the file URLs on the pasteboard.
///
/// The reading API is **chosen**: `readObjectsForClasses:options:` + the
/// `NSURL` class. `pasteboardItems()` would do the same job but would need
/// the `NSPasteboardItem` feature and the work left to us would still be
/// decoding the item into a URL.
///
/// The path is taken from `NSURL.path`: **percent-decoding is not written a
/// second time.** `bt-core`'s own decoder exists for OSC 7 and stays there
/// (the layering); here Foundation's own answer is read.
///
/// An item that cannot be decoded is **silently dropped**: not understanding
/// one part of a drop is no reason to drop all of it. The filtering has three
/// steps and the middle condition - the one that cannot be decoded into an
/// `NSURL`, the one that **does not say `isFileURL`** and the one that gives no path.
///
/// The middle step was added later: the `NSURL` class reads
/// `http://` too and `NSURL.path` answers it with `/foo`, so a user dropping a
/// web address would find a root-anchored path on the input line. The rule
/// is "only file URLs" and a text/URL drop is out of scope; the
/// registration was right, the code was missing.
pub(crate) fn dropped_paths(board: &NSPasteboard) -> Vec<String> {
    let classes: Retained<NSArray<AnyClass>> = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: both conditions of the signature are met - the class array
    // carries a real class (`NSURL`) and no options dictionary is given (`None`).
    let Some(objects) = (unsafe { board.readObjectsForClasses_options(&classes, None) }) else {
        return Vec::new();
    };
    objects
        .iter()
        .filter_map(|object| {
            object
                .downcast_ref::<NSURL>()
                .filter(|url| url.isFileURL())
                .and_then(NSURL::path)
                .map(|path| path.to_string())
        })
        .collect()
}

/// The modifiers of an event, as the terminal knows them.
fn mods_of(flags: NSEventModifierFlags) -> Mods {
    Mods::new(
        flags.contains(NSEventModifierFlags::Control),
        flags.contains(NSEventModifierFlags::Option),
        flags.contains(NSEventModifierFlags::Shift),
        flags.contains(NSEventModifierFlags::Command),
    )
}

/// The key of a keyboard event with no modifier applied (`c` for ⌃⇧C, `[` for ⌃[ whose
/// `characters` is Esc's); `None` where AppKit gives none or more than one character.
fn bare_of(event: &NSEvent) -> Option<char> {
    event
        .charactersByApplyingModifiers(NSEventModifierFlags::empty())
        .and_then(|bare| only_char(&bare.to_string()))
}

/// A keyboard event as [`KeyPress`] reads it.
fn key_press<'a>(event: &NSEvent, chars: &'a str) -> KeyPress<'a> {
    let flags = event.modifierFlags();
    KeyPress {
        chars,
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
        command: flags.contains(NSEventModifierFlags::Command),
        bare: bare_of(event),
    }
}

/// Whether a key that went down is a repeat of it.
fn phase_of(event: &NSEvent) -> KeyPhase {
    if event.isARepeat() {
        KeyPhase::Repeat
    } else {
        KeyPhase::Press
    }
}

/// A keyboard event as the kitty keyboard protocol hears it: which physical key, what it is in
/// the layout and in the standard one, what Shift makes of it and the state of Caps Lock.
/// `legacy` is what [`encode_key`] says the key sends where nobody asked for more.
fn key_event_of(
    event: &NSEvent,
    phase: KeyPhase,
    press: KeyPress<'_>,
    legacy: Option<KeyInput>,
) -> KeyEvent {
    key_event(
        Stroke {
            code: event.keyCode(),
            phase,
            press,
            caps_lock: event
                .modifierFlags()
                .contains(NSEventModifierFlags::CapsLock),
            shifted: event
                .charactersByApplyingModifiers(NSEventModifierFlags::Shift)
                .and_then(|shifted| only_char(&shifted.to_string())),
        },
        legacy,
    )
}

/// Whether the keyboard in use is a layout, whose keys are keys, and not an input method, whose
/// keys are the composition's: the one has to go through the text stack.
fn types_with_a_layout(view: &BateriView) -> bool {
    view.inputContext()
        .and_then(|context| context.selectedKeyboardInputSource())
        .is_none_or(|source| source.to_string().starts_with("com.apple.keylayout."))
}

/// A key [`encode_key`] gave, on its way to the PTY - the keyboard's and the
/// one Cmd-V sends in a paste's place ([`image_paste_key`]).
fn send_key(session: &Session, input: KeyInput) {
    match input {
        KeyInput::Bytes(bytes) => session.write(&bytes),
        // A function key's bytes depend on DECCKM and on whether a shell reads the
        // line, both in `bt-core`.
        KeyInput::Key(key, mods) => session.write_key(key, mods),
        // Whether a typing key is told apart is the program's choice (the kitty
        // protocol), in `bt-core`.
        KeyInput::Text(key) => session.write_text_key(&key),
    }
}

/// `NSNotFound`'s type in `NSRange` fields. The constant comes as `NSInteger`
/// while the ranges' two fields are `NSUInteger`; let the conversion be in one place.
const NOT_FOUND: NSUInteger = NSNotFound as NSUInteger;

/// "Nothing is marked" - `markedRange`'s answer with no composition.
const EMPTY_RANGE: NSRange = NSRange::new(NOT_FOUND, 0);

/// A range the text system names, where it names one (`NSNotFound` names none): where it starts
/// and how long it is, units of UTF-16.
fn range_of(range: NSRange) -> Option<(usize, usize)> {
    (range.location != NOT_FOUND).then_some((range.location, range.length))
}

/// How long a typed composition may stay drawn without the program's echo
/// ([`BateriView::composition_typed`]): longer than a shell's answer, here or
/// over a near connection, shorter than a pause one would notice.
const ECHO_WAIT: Duration = Duration::from_millis(120);

/// Reduces the text object the stack gave to a string - the **single**
/// decoding rule ([`NSTextInputClient::insertText_replacementRange`] and
/// `setMarkedText:` ask the same question).
///
/// The argument's type is documented as "must be of the right type" and in
/// practice two types come: a plain `NSString` (most paths) and an
/// `NSAttributedString` (marked text, the candidate window). `None` = neither;
/// the caller does not count that event as consumed and drops it to `encode_key`.
fn resolve_text(string: &AnyObject) -> Option<String> {
    if let Some(text) = string.downcast_ref::<NSString>() {
        return Some(text.to_string());
    }
    string
        .downcast_ref::<NSAttributedString>()
        .map(|text| text.string().to_string())
}

impl BateriView {
    /// A drag of bateri's own carry over the view (`draggingEntered:`, `draggingUpdated:`): `None`
    /// where it is not one (a drag of anywhere else, files or any type: the answer is
    /// [`BateriView::dragged_over`]'s), and for one the answer to it: copy where a terminal takes
    /// the words ([`TerminalPane::takes_carry`]) and they are words a terminal may be handed
    /// ([`crate::carry::bytes_of`]), none where it does not.
    fn carried_over(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Option<NSDragOperation> {
        let carry = crate::carry::taken(sender)?;
        let pane = self.pane();
        // A pane that takes files takes the carry of another pane as files: the answer is a move
        // where the two programs are on one machine and the system allows it, and the page is told
        // what is over it, as for files from Finder.
        if let (Some(pane), Some(origin)) = (&pane, crate::carry::origin(sender))
            && let Some(answer) =
                pane.carried_files_over(&origin, &carry, sender.draggingSourceOperationMask())
        {
            let at = self.convertPoint_fromView(sender.draggingLocation(), None);
            let told = (at.x as f32, at.y as f32, carry.files.len());
            if self.ivars().drag_told.replace(Some(told)) != Some(told) {
                pane.files_drag_over(PagePoint::new(told.0, told.1), told.2);
            }
            return Some(answer);
        }
        let mut takes = pane.as_ref().is_some_and(|pane| pane.takes_carry())
            && crate::carry::bytes_of(&carry).is_some();
        // Files of another pane's view that this terminal can be given neither as a path nor as a copy (a plain
        // `ssh` is a machine bateri keeps no folder on): the drop is turned away, as the cursor says.
        if takes
            && !carry.files.is_empty()
            && let (Some(pane), Some(origin)) = (&pane, crate::carry::origin(sender))
            && origin.pane.id() != pane.id()
        {
            takes = pane.terminal_takes_files_of(&origin);
        }
        Some(if takes {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        })
    }

    /// The release of bateri's own carry on a pane that takes files (not a terminal): the pane is
    /// given what another pane's view carried ([`crate::pane_carry`]). `None` where the pane is a
    /// terminal, whose [`Self::take_carry`] takes it.
    fn take_pane_files(
        &self,
        sender: &ProtocolObject<dyn NSDraggingInfo>,
        carry: &Carry,
    ) -> Option<bool> {
        let pane = self.pane()?;
        let origin = crate::carry::origin(sender)?;
        let mask = sender.draggingSourceOperationMask();
        // Not a pane that takes files: the terminal's.
        pane.carried_files_over(&origin, carry, mask)?;
        self.ivars().drag_count.set(0);
        self.ivars().drag_told.set(None);
        let at = self.convertPoint_fromView(sender.draggingLocation(), None);
        let at = PagePoint::new(at.x as f32, at.y as f32);
        Some(pane.take_pane_carry(&origin, carry, at, mask))
    }

    /// The release of bateri's own carry: its words enter the input line through the pane's
    /// `hold_input` gate and `Session::paste`, as a paste does (a path escaped as a dropped file's
    /// is; words as they are). Nothing is entered where the pane is not a terminal that takes
    /// one, where the words break the rule of a carry again here, or where the pane holds its input.
    fn take_carry(&self, carry: &Carry, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
        self.ivars().drag_count.set(0);
        self.ivars().drag_told.set(None);
        let Some(pane) = self.pane().filter(|pane| pane.takes_carry()) else {
            return false;
        };
        let (Some(session), Some(bytes)) =
            (self.ivars().session.get(), crate::carry::bytes_of(carry))
        else {
            return false;
        };
        if pane.hold_input(false) {
            return false;
        }
        // Files of another pane's view: the path is typed where the file is on this pane's machine
        // (the programs proved it); any other file is copied into the shell's folder, and nothing
        // is typed after the copy.
        if !carry.files.is_empty()
            && let Some(origin) = crate::carry::origin(sender)
            && origin.pane.id() != pane.id()
            && pane.terminal_files_way(&origin) == TerminalWay::Copy
        {
            let taken = pane.copy_carried_to_shell(&origin, carry);
            // The pane the files were let go on takes the keyboard, as the pane of a page does: what
            // the person types next is for it, not for the pane the drag began in.
            if taken {
                pane.focus();
            }
            return taken;
        }
        session.paste(bytes);
        pane.focus();
        true
    }

    /// The files dropped on the view (the kind of drag [`BateriView::dragged_over`] answers):
    /// what `performDragOperation:` does with them.
    fn drop_files(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
        let pane = self.pane();
        self.ivars().drag_count.set(0);
        self.ivars().drag_told.set(None);
        let paths = dropped_paths(&sender.draggingPasteboard());
        let at = self.convertPoint_fromView(sender.draggingLocation(), None);
        let at = PagePoint::new(at.x as f32, at.y as f32);
        let session = self.ivars().session.get();
        let remote = session.is_some_and(|session| session.remote_target().is_some());
        // What takes the files is what is up in the pane: a page of a view with files is
        // given them as files (the paths are told where the program reads the person's),
        // any other page is told their paths, and nothing is written to the program's line
        // or uploaded; with no page, a remote session uploads them and a local one has
        // their paths written to the line.
        !paths.is_empty()
            && match drop_way(pane.as_ref().and_then(|pane| pane.files_mode()), remote) {
                DropWay::Handles => {
                    let given = pane
                        .as_ref()
                        .is_some_and(|pane| pane.give_dropped(at, &paths));
                    if !given && let Some(pane) = &pane {
                        // Nothing was given: the page that heard files were over it is
                        // told they went.
                        pane.files_drag_left();
                    }
                    // The pane the files were let go on takes the keyboard (the window behind
                    // is not brought forward by it): what the person types next is for it, as
                    // the answer to a question the files asked.
                    if given && let Some(pane) = &pane {
                        pane.focus();
                    }
                    given
                }
                DropWay::Paths => pane.is_some_and(|pane| pane.page_files(at, paths)),
                DropWay::Upload => pane.is_some_and(|pane| pane.upload_drop(paths)),
                DropWay::Paste => session.is_some_and(|session| {
                    // A pane whose terminal is not there takes no paste, a drop included.
                    if pane.as_ref().is_some_and(|pane| pane.hold_input(false)) {
                        return false;
                    }
                    // One space after each path let go, as Terminal does: two drops in a row
                    // are two words.
                    let mut line = shell_quote(&paths).into_bytes();
                    line.push(b' ');
                    session.paste(line);
                    true
                }),
            }
    }

    /// The answer to a drag of a web address over the view: copy where a page of the kit is up,
    /// none anywhere else — a terminal takes no address, and an address is nothing to upload.
    /// `None` when the drag is not one of an address with no file in it. A drag of files is
    /// counted when it comes in, so the pasteboard is read again only for what has no files.
    fn address_over(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Option<NSDragOperation> {
        if self.ivars().drag_count.get() > 0 {
            return None;
        }
        let board = sender.draggingPasteboard();
        if !dropped_paths(&board).is_empty() {
            return None;
        }
        dropped_address(&board)?;
        let page = self.pane().is_some_and(|pane| pane.page_is_up());
        Some(if page {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        })
    }

    /// A web address let go on the view: the page of the kit that is up is told it where it was
    /// let go (`link_dropped`); every other pane turns it away. `None` when what was let go is not
    /// an address with no file in it, which is the files' ([`BateriView::drop_files`]).
    fn drop_address(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Option<bool> {
        let board = sender.draggingPasteboard();
        if !dropped_paths(&board).is_empty() {
            return None;
        }
        let url = dropped_address(&board)?;
        self.ivars().drag_count.set(0);
        self.ivars().drag_told.set(None);
        let at = self.convertPoint_fromView(sender.draggingLocation(), None);
        let at = PagePoint::new(at.x as f32, at.y as f32);
        Some(
            self.pane()
                .is_some_and(|pane| pane.page_link_dropped(at, url)),
        )
    }

    /// The answer to a drag over the view (`draggingEntered:`, `draggingUpdated:`): copy where
    /// a page is up or the pane takes a drop, and none where it does not; and the page of a
    /// view with files is told how many files are over it and where.
    fn dragged_over(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        if let Some(answer) = self.address_over(sender) {
            return answer;
        }
        let pane = self.pane();
        if let Some(pane) = &pane {
            let at = self.convertPoint_fromView(sender.draggingLocation(), None);
            let told = (at.x as f32, at.y as f32, self.ivars().drag_count.get());
            if self.ivars().drag_told.replace(Some(told)) != Some(told) {
                pane.files_drag_over(PagePoint::new(told.0, told.1), told.2);
            }
        }
        // Files over a page of the kit are the page's: it takes them whatever the session.
        if pane.as_ref().is_some_and(|pane| pane.page_is_up())
            || pane.as_ref().is_none_or(|pane| pane.accepts_drop())
        {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        }
    }

    /// A paste into a pane a server keeps, of what a terminal's paste cannot carry there: the
    /// files of a Finder copy, which go up as a drop of them does ([`TerminalPane::upload_drop`]:
    /// to the shell's directory after the sheet, or with a coding agent in front to the paste
    /// folder with their paths pasted; their names, which the copy holds as text too, are not
    /// pasted), and an image with no text, which goes to the server's paste folder and has its
    /// path pasted ([`TerminalPane::paste_image_up`]). `true` when it
    /// was one of these, refused with a beep included (a sheet already up); `false` leaves the
    /// paste to the terminal — text wins over an image here as anywhere.
    fn paste_to_server(&self, board: &NSPasteboard) -> bool {
        let Some(pane) = self.pane().filter(|pane| pane.server_target().is_some()) else {
            return false;
        };
        let paths = dropped_paths(board);
        if !paths.is_empty() {
            if !pane.upload_drop(paths) {
                crate::sheets::beep();
            }
            return true;
        }
        let has_text = clipboard::read(board).is_some_and(|text| !text.is_empty());
        if has_text || !clipboard::has_image(board) {
            return false;
        }
        if !clipboard::read_image_png(board).is_some_and(|png| pane.paste_image_up(png)) {
            crate::sheets::beep();
        }
        true
    }

    /// A paste into a page whose view has files: the files on the pasteboard (what Finder copies,
    /// whose names are not pasted as text), and an image with no text as a file of its own
    /// (a screenshot). `true` when it was the page's. Text wins over an image here as it does
    /// anywhere: what copies both pastes as text.
    fn paste_files(&self, board: &NSPasteboard) -> bool {
        let Some(pane) = self.pane().filter(|pane| pane.files_mode() == Some(true)) else {
            return false;
        };
        // The files a page copied come first: they are on the pasteboard as files too, for
        // Finder, and a paste of them is the page's own (a cut moves them; the files of Finder's
        // paste are a copy).
        if pane.paste_copied_files() {
            return true;
        }
        let paths = dropped_paths(board);
        if !paths.is_empty() {
            return pane.give_pasted(&paths);
        }
        let has_text = clipboard::read(board).is_some_and(|text| !text.is_empty());
        !has_text
            && clipboard::has_image(board)
            && clipboard::read_image_png(board).is_some_and(|png| pane.give_pasted_image(&png))
    }

    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            session: OnceCell::new(),
            page_over: Cell::new(false),
            page_shape: RefCell::new(None),
            drag_count: Cell::new(0),
            drag_told: Cell::new(None),
            page_held: Cell::new(0),
            page_carrying: Cell::new(false),
            left_in_front: RefCell::new(LeftInFront::default()),
            page_menu: MenuUp::default(),
            gesture: Cell::new(Gesture::default()),
            consumed: Cell::new(false),
            commanded: Cell::new(false),
            committed: RefCell::new(String::new()),
            marked_text: RefCell::new(String::new()),
            scroll_carry: Cell::new(0.0),
            smooth_scroll: Cell::new(true),
            metrics: Cell::new(None),
            dock_rows: Cell::new(0),
            dock_cols: Cell::new(0),
            context: Cell::new(ContextStrip::default()),
            cursor_rects: RefCell::new(Vec::new()),
            program_cursor: Cell::new(None),
            link: RefCell::new(LinkState::default()),
            origin: OnceCell::new(),
            strip_area: RefCell::new(None),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer and the
        // ivars are set.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // The single condition for being a drag destination: the view must say
        // **in advance** which types it accepts, otherwise `draggingEntered:` is
        // never called. The list has two types, and no plain-text one: a plain-text drop is out
        // of scope and the escape rule is thus not conditional on the type (the second is
        // bateri's own carry, taken by its source and not by its type: [`crate::carry::taken`]).
        //
        // SAFETY: the `unsafe` block is only for the **static** access of
        // `NSPasteboardTypeFileURL` (the `clipboard` precedent); it is a real
        // pasteboard type registration and does not resolve to `None`.
        this.registerForDraggedTypes(&NSArray::from_slice(&[
            unsafe { NSPasteboardTypeFileURL },
            // A web address let go on a page of the kit, which tells the page ([`BateriView::drop_address`]).
            unsafe { NSPasteboardTypeURL },
            crate::carry::carry_type(),
        ]));
        this
    }

    /// The number of **UTF-16 code units** of the composition text - that is `NSRange`'s unit.
    ///
    /// Not bytes: `ü` is one code unit but two bytes, and a dead-key
    /// composition lives exactly on those letters. Had `String::len()` been
    /// written the stack would see the composition's length as longer than it is.
    fn marked_utf16_len(&self) -> usize {
        self.ivars().marked_text.borrow().encode_utf16().count()
    }

    /// The composition changed, or was given up (`text` empty): kept for the
    /// stack's questions and shown at the caret. `caret` is in UTF-16 units.
    ///
    /// Only the stack ends one. A view that loses the keyboard does not: what
    /// is pending is still pending there (measured: a dead key, another
    /// responder and back, then `a` types `â`), and an input method that ends
    /// it on the way out does so with its own `insertText:` or an empty
    /// `setMarkedText:` - given up here first, a half-typed word would be lost.
    fn compose(&self, text: String, caret: usize) {
        if let Some(session) = self.ivars().session.get() {
            session.set_composing(&text, caret);
        }
        *self.ivars().marked_text.borrow_mut() = text;
    }

    /// The composition is being typed. What is on the screen of it stays until
    /// the program's echo draws the letter in its place - taken away at once,
    /// the letter would blink - and no longer than [`ECHO_WAIT`]: a password
    /// prompt echoes nothing.
    fn composition_typed(&self) {
        if self.ivars().marked_text.take().is_empty() {
            return;
        }
        let Some(session) = self.ivars().session.get() else {
            return;
        };
        if session.type_composed()
            && let Ok(when) = DispatchTime::try_from(ECHO_WAIT)
        {
            let session = Arc::downgrade(session);
            let _ = DispatchQueue::main().after(when, move || {
                if let Some(session) = session.upgrade() {
                    session.sweep_composing();
                }
            });
        }
    }

    /// Attaches the session; from this moment the keys go to the PTY.
    pub(crate) fn attach(&self, session: Arc<Session>) {
        // Had a second call been silently dropped the keys would go to the old
        // session and the window would look like it does not type - without
        // leaving even a line of trace.
        assert!(
            self.ivars().session.set(session).is_ok(),
            "session bound a second time"
        );
    }

    /// Refreshes the mouse translation's inputs: from the `start_session` and
    /// `resize` path, with the very grid that goes to the session and the
    /// link. They are written at the same call site — the metrics, the dock's
    /// rows and the dock's columns; one cannot change while another stays
    /// stale.
    pub(crate) fn set_metrics(&self, grid: crate::grid::Grid, dock_rows: u16) {
        self.ivars()
            .metrics
            .set(Some((grid.cell, (grid.cols, grid.rows))));
        self.ivars().dock_rows.set(dock_rows);
        self.ivars().dock_cols.set(grid.dock_cols);
        self.ivars().context.set(grid.context);
        // The strip's width comes from the cell's scale: a new screen or font
        // re-sizes the tracking area even when the view's size is the same.
        self.track_scrollbar_strip();
    }

    /// Whether scrolling goes smooth or by line steps - the window gives the
    /// resolved `bool` at launch and on every save/system notification
    /// (`TerminalPane::set_smooth_scroll`).
    ///
    /// The switch to `false` does not touch a gliding in flight: Reduce Motion
    /// and `snap` already end it in the link, and in `"off"` itself the next
    /// line step drops the remaining fraction and increments the generation
    /// (`ScrollIntent::Lines`) and the gliding in flight settles in its own time.
    pub(crate) fn set_smooth_scroll(&self, smooth: bool) {
        self.ivars().smooth_scroll.set(smooth);
    }

    /// `scrollWheel:`'s smooth arm ([`smooth_wheel`]). Its only difference
    /// from the line arm is the amount and the intent; the pointer, Shift and
    /// the route are the same.
    ///
    /// **The remainder's rule** is the same sentence as the line arm's, with
    /// two exceptions: in the scroll arm (`Wheel::Scrolled`) the remainder is
    /// **reset** - the owner of the fractional position there is `Session`,
    /// the remainder has no consumer and if it stayed it would leak into a
    /// later mode (arrow, report) - but it is **kept on a notch**, because the
    /// notch's whole line is born of the remainder and `Scrolled(0)` there
    /// means not "the end" but "a gliding request". The `Ignored` of an event
    /// with no whole line does not erase the remainder either: the arrow and
    /// report arms reject zero lines and in a slow trackpad scroll had every
    /// small event reset the remainder `less` would never move.
    ///
    /// The **settling** of a trackpad gesture glides during a drag too and the
    /// end does not follow it until the next `mouseDragged:`: the amount is
    /// under half a line and this limit is known and accepted.
    fn smooth_scroll_wheel(&self, event: &NSEvent, session: &Session, unit: f64) {
        let carry = &self.ivars().scroll_carry;
        let (step, rest) = smooth_wheel(
            event.scrollingDeltaY(),
            unit,
            carry.get(),
            event.phase(),
            event.momentumPhase(),
        );
        carry.set(rest);
        let Some(mut step) = step else {
            return;
        };
        // The wheel above the dock is the dock's (with whole lines; there is no
        // gliding since there is no dock window resting at half a line). **The
        // gesture's start and end stay the grid's** (found in code review): had the
        // `Settle` of a scroll that began in the grid and ended with momentum
        // above the dock been swallowed, the grid would hang at half a line.
        if !matches!(
            step.intent,
            ScrollIntent::GestureBegan | ScrollIntent::Settle
        ) && self.dock_wheel(event, session, step.lines)
        {
            return;
        }
        // **A notch does not glide during a held drag**, it goes by line
        // steps: the gliding's amount scrolls the window in the frame path and
        // there nobody moves the selection's end to the mouse - while the mouse
        // is still the end would stay on the old row (found in code review). The line
        // step returns `Scrolled(n)` and `follow_pointer` runs as today; when
        // selecting, precision in scrolling comes before ornament.
        if step.intent == ScrollIntent::Glide && self.ivars().gesture.get().dragging() {
            step.intent = ScrollIntent::Lines;
        }
        // The pointer's cell and the fill rejection's zero, with the
        // rationale in the line arm (`scrollWheel:`).
        let Some(pointer) = self.window_point_pointer(event.locationInWindow(), OutOfGrid::CLAMP)
        else {
            return;
        };
        let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
        let wheel = session.scroll_wheel(step.rows, step.lines, step.intent, pointer, shift);
        // The line arm's rule: every scroll shows the bar, a glide request
        // and a gesture's start or settle (`Scrolled(0)`) too.
        if matches!(wheel, Wheel::Scrolled(_)) {
            self.poke_scrollbar();
        }
        match wheel {
            Wheel::Ignored if step.lines == 0 => {}
            Wheel::Scrolled(0) if step.intent == ScrollIntent::Glide => {}
            Wheel::Scrolled(0) | Wheel::Ignored => carry.set(0.0),
            Wheel::Scrolled(_) => {
                // In the whole-line arms (notch, the line step in a drag) the
                // remainder's source is the notch, kept as in the line arm.
                if !matches!(step.intent, ScrollIntent::Glide | ScrollIntent::Lines) {
                    carry.set(0.0);
                }
                self.follow_pointer(session);
            }
            Wheel::Sent => {}
        }
    }

    /// Scrolling input moved the grid: the scroll bar shows. Silent if the
    /// view is not yet attached to a pane or the pane has no link yet.
    fn poke_scrollbar(&self) {
        if let Some(pane) = self.pane() {
            pane.poke_scrollbar();
        }
    }

    /// The pointer is over the scroll bar's strip, or not
    /// (`bt_gpu::DisplayLink::set_scrollbar_hover`; a no-op on the same value).
    fn set_scrollbar_hover(&self, on: bool) {
        if let Some(pane) = self.pane() {
            pane.set_scrollbar_hover(on);
        }
    }

    /// The thumb is held, or let go (`bt_gpu::DisplayLink::set_scrollbar_drag`).
    fn set_scrollbar_drag(&self, on: bool) {
        if let Some(pane) = self.pane() {
            pane.set_scrollbar_drag(on);
        }
    }

    /// The pointer leaves the bar alone: the window resigned key, so the
    /// tracking area — active in the key window only — will report no exit.
    pub(crate) fn release_scrollbar_hover(&self) {
        self.set_scrollbar_hover(false);
    }

    /// Rebuilds the tracking area over the scroll bar's strip: the column
    /// the bar owns at the right edge, its width the bar's own conversion
    /// ([`bt_gpu::scrollbar_strip_px`]), the view's full height — the exact
    /// region (above the dock, a bar to draw) is the drawn frame's
    /// ([`Self::scrollbar_region`]), asked on every event, because the dock's
    /// top moves with its band and no event marks that.
    ///
    /// **Why a tracking area**: the window gives its buttonless motion to the
    /// first responder only and never says the pointer left, so an
    /// unfocused split pane's bar could not widen and one the pointer left
    /// across the window's edge would stay wide. Entered, exited and moved,
    /// in the key window.
    fn track_scrollbar_strip(&self) {
        let ivars = self.ivars();
        // Taken out first: no borrow is held while AppKit runs.
        let old = ivars.strip_area.borrow_mut().take();
        if let Some(old) = old {
            self.removeTrackingArea(&old);
        }
        let (Some((metrics, _)), Some(window)) = (ivars.metrics.get(), self.window()) else {
            return;
        };
        let bounds = self.bounds();
        let width = f64::from(bt_gpu::scrollbar_strip_px(metrics)) / window.backingScaleFactor();
        let width = width.min(bounds.size.width);
        if width <= 0.0 {
            return;
        }
        let rect = NSRect::new(
            NSPoint::new(bounds.size.width - width, 0.0),
            NSSize::new(width, bounds.size.height),
        );
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveInKeyWindow;
        // SAFETY: `owner` is this view, which outlives the area — the area is
        // removed here before a new one is added and the view owns both; no
        // user info.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                rect,
                options,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&area);
        ivars.strip_area.replace(Some(area));
        // A removed area says no exit and a new one no entry: the strip moved
        // under a resting pointer (a split, a font, a screen), so the hover
        // is asked again — or an unfocused pane, which gets no window
        // motion, would keep its bar wide. Outside the key window the area
        // is inactive and so is the hover.
        let inside = self.pane().is_some_and(|pane| pane.is_active())
            && self
                .scrollbar_region(window.mouseLocationOutsideOfEventStream())
                .is_some();
        self.set_scrollbar_hover(inside);
    }

    /// Whether an entered/exited event is the strip's tracking area's.
    fn is_strip_event(&self, event: &NSEvent) -> bool {
        let ours = self.ivars().strip_area.borrow();
        match (event.trackingArea(), ours.as_ref()) {
            (Some(area), Some(ours)) => std::ptr::eq(&*area, &**ours),
            _ => false,
        }
    }

    /// Whether this view is the window's first responder — a buttonless
    /// motion from the window reaches only that one; the caret's keyboard bit
    /// is seeded from it (`TerminalPane::start_session`).
    pub(crate) fn is_first_responder(&self) -> bool {
        let me: &NSResponder = self;
        self.window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|responder| std::ptr::eq(&*responder, me))
    }

    /// A window point in the drawn frame's physical pixels, with the scroll
    /// bar's layout from the same publication ([`bt_gpu::Origin::scrollbar`]):
    /// the mouse side never lays the bar out a second time.
    fn scrollbar_at(&self, in_window: NSPoint) -> Option<(ScrollbarLayout, f32, f32)> {
        let layout = self.ivars().origin.get()?.scrollbar();
        let scale = self.window()?.backingScaleFactor();
        let point = self.convertPoint_fromView(in_window, None);
        Some((layout, (point.x * scale) as f32, (point.y * scale) as f32))
    }

    /// The scroll bar's region at a window point: the layout and the point's
    /// y, if the point is in the bar's strip **and** there is a bar to draw
    /// and grab (history to travel, not the alternate screen, not `"never"`).
    /// Anywhere else — or with no bar — the point is the grid's as before.
    fn scrollbar_region(&self, in_window: NSPoint) -> Option<(ScrollbarLayout, f32)> {
        let (layout, x, y) = self.scrollbar_at(in_window)?;
        layout.contains(x, y).then_some((layout, y))
    }

    /// A press in the scroll bar's strip. On a drawn block mark the left
    /// button takes the window to that block ([`TerminalPane::go_to_block`])
    /// and starts no drag. Elsewhere it grabs the thumb:
    /// on the thumb it holds it where it was pressed; on the track the
    /// thumb's middle jumps to the pointer at once and the drag goes on from
    /// there. The bar is held — up, wide, darkest — until the release.
    /// Right and middle have no gesture on the bar and are swallowed: the
    /// strip's presses never reach the application or the link menu.
    fn scrollbar_press(
        &self,
        session: &Session,
        button: MouseButton,
        layout: ScrollbarLayout,
        y: f32,
        in_window: NSPoint,
    ) {
        self.with_gesture(|g| g.begin_press(button));
        // A press puts the tip away: a drag moves no tip along, a click
        // takes the window elsewhere.
        if let Some(pane) = self.pane() {
            pane.hide_block_tip();
        }
        if button != MouseButton::Left {
            return;
        }
        // The thumb's vertical span is the same at either width.
        let [_, top, _, bottom] = layout.thumb(0.0);
        let on_thumb = (top..bottom).contains(&y);
        // A block mark off the thumb: its block comes two rows below the
        // window's top and the press starts no drag. On the thumb the thumb
        // wins — the marks there are the window's own blocks, and the
        // thumb's left half must stay grabbable ([`Self::block_rects`]).
        if !on_thumb
            && let Some((handle, _)) = self.block_under(in_window)
            && self.pane().is_some_and(|pane| pane.go_to_block(handle))
        {
            return;
        }
        // On the thumb the scroll goes to where the thumb already is: a glide
        // still in flight stops, so a held thumb does not drift from the
        // pointer.
        let grab = if on_thumb {
            y - top
        } else {
            (bottom - top) / 2.0
        };
        session.scroll_to(layout.position_at(y, grab), false);
        self.with_gesture(|g| g.pressed_scrollbar(grab));
        self.set_scrollbar_drag(true);
        self.poke_scrollbar();
    }

    /// `Drag::Scrollbar`: the thumb's top goes to the pointer less the grab,
    /// read through the drawn frame's layout — out of the strip too.
    fn scrollbar_drag(&self, event: &NSEvent, grab: f32) {
        let Some(session) = self.ivars().session.get() else {
            return;
        };
        let Some((layout, _, y)) = self.scrollbar_at(event.locationInWindow()) else {
            return;
        };
        // The history went away mid-drag (cleared, the alternate screen):
        // nothing to move until the release.
        if layout.drawable() {
            session.scroll_to(layout.position_at(y, grab), false);
        }
    }

    /// The drawn block mark at a window point, as its handle and its
    /// target in the view's points — the drawn frame's publication
    /// ([`bt_gpu::Origin::block_at`]); `None` off every mark, or with the
    /// bar thin (it draws no block lane).
    fn block_under(&self, in_window: NSPoint) -> Option<(BlockHandle, NSRect)> {
        let origin = self.ivars().origin.get()?;
        let (_, x, y) = self.scrollbar_at(in_window)?;
        let (handle, target) = origin.block_at(x, y)?;
        Some((handle, self.px_rect(target)?))
    }

    /// A rectangle in the drawn frame's physical pixels, `[x0, y0, x1, y1]`
    /// from the top-left, as the view's points — the view is flipped, so y
    /// keeps its direction.
    fn px_rect(&self, [x0, y0, x1, y1]: [f32; 4]) -> Option<NSRect> {
        let scale = self.window()?.backingScaleFactor();
        let point = |value: f32| f64::from(value) / scale;
        Some(NSRect::new(
            NSPoint::new(point(x0), point(y0)),
            NSSize::new(point(x1 - x0), point(y1 - y0)),
        ))
    }

    /// Where the line being typed stands in the drawn frame, in the view's points: the caret's
    /// cell — where it is going, if it is on its way — and the top of the dock's plate, if there
    /// is a dock.
    pub(crate) fn line_place(&self) -> Option<(NSRect, Option<f64>)> {
        let origin = self.ivars().origin.get()?;
        let scale = self.window()?.backingScaleFactor();
        let plate = origin.dock_plate().map(|top| f64::from(top) / scale);
        Some((self.px_rect(origin.caret_home()?)?, plate))
    }

    /// A cell-high, zero-width line at the view's bottom-left, in its points:
    /// where the caret is when the drawn frame gives none
    /// (`firstRectForCharacterRange:`). The height is the cell's, or nothing
    /// before the metrics.
    fn bottom_left_line(&self) -> NSRect {
        let height = self
            .ivars()
            .metrics
            .get()
            .zip(self.window())
            .map_or(0.0, |((metrics, _), window)| {
                f64::from(metrics.cell_px().1) / window.backingScaleFactor()
            });
        let bottom = self.bounds().size.height;
        NSRect::new(
            NSPoint::new(0.0, (bottom - height).max(0.0)),
            NSSize::new(0.0, height.min(bottom)),
        )
    }

    /// The pointer moved on the scroll bar's strip (`inside`) or left it: the
    /// block mark under it shows its tip, anywhere else none; the hand cursor
    /// follows the drawn marks. The same mark again asks nothing
    /// ([`TerminalPane::show_block_tip`]).
    fn block_hover(&self, in_window: NSPoint, inside: bool) {
        let Some(pane) = self.pane() else {
            return;
        };
        // A held thumb shows no tip: the drag moves the thumb over the marks
        // frame by frame, and each move asks again (`recheck_block_hover`).
        let inside = inside && !pane.thumb_held();
        match inside.then(|| self.block_under(in_window)).flatten() {
            Some((handle, mark)) => {
                let strip = self.scrollbar_at(in_window).zip(self.window()).map_or(
                    mark.origin.x,
                    |((layout, ..), window)| {
                        f64::from(layout.strip_x()) / window.backingScaleFactor()
                    },
                );
                pane.show_block_tip(Some(handle), mark, strip);
            }
            None => pane.hide_block_tip(),
        }
        self.sync_cursor_rects();
    }

    /// The drawn block marks' targets in the view's points — the hand
    /// cursor's rectangles ([`bt_gpu::Origin::block_targets`]); none while the
    /// bar is thin. A mark whose middle lies on the thumb has none: a press
    /// there grabs the thumb ([`Self::scrollbar_press`]), and the hand would
    /// promise a click that does not come.
    fn block_rects(&self) -> Vec<NSRect> {
        let Some(origin) = self.ivars().origin.get() else {
            return Vec::new();
        };
        let [_, top, _, bottom] = origin.scrollbar().thumb(0.0);
        origin
            .block_targets()
            .into_iter()
            .filter(|&[_, y0, _, y1]| !(top..bottom).contains(&((y0 + y1) / 2.0)))
            .filter_map(|target| self.px_rect(target))
            .collect()
    }

    /// Asks again where the pointer is over the block marks — the drawn
    /// marks changed under a still pointer (`bt_gpu::DisplayLink::on_marks_published`):
    /// the bar widened and drew them, output moved them, the thumb moved over
    /// them. Outside the key window the strip's tracking area is quiet and so
    /// is this.
    ///
    /// **Away from the strip a moved mark matters to nobody**: no tip
    /// stands, and the hand rects are synced again when the pointer comes
    /// into the strip (`mouseEntered:`, [`Self::scrollbar_motion`]). Output
    /// streaming under the always-up bar moves the marks every drawn frame;
    /// without this the window's cursor rects were rebuilt every frame.
    pub(crate) fn recheck_block_hover(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let at = window.mouseLocationOutsideOfEventStream();
        let inside =
            self.pane().is_some_and(|pane| pane.is_active()) && self.scrollbar_region(at).is_some();
        if !inside && !self.pane().is_some_and(|pane| pane.block_tip_shown()) {
            return;
        }
        self.block_hover(at, inside);
    }

    /// `Release::Scrollbar`: the thumb is let go. A drag that ended off the
    /// strip got no exit — the tracking area is quiet while a button is
    /// down — so the hover is asked again here.
    fn scrollbar_release(&self, event: &NSEvent) {
        self.set_scrollbar_drag(false);
        let inside = self.scrollbar_region(event.locationInWindow()).is_some();
        self.set_scrollbar_hover(inside);
    }

    /// A buttonless motion's first stop: the scroll bar's strip. `true` →
    /// the motion goes no further: it was the bar's hover, or it reached
    /// this view only through the strip's tracking area — the column over
    /// the dock of a view that is not first responder, whose report, link
    /// and buttons are the first responder's to handle, as before.
    ///
    /// A buttonless motion is also the evidence that a thumb drag lost its
    /// release ([`Gesture::lost_scrollbar`]): the bar is let go, or it would
    /// stay held and dark until the next press.
    fn scrollbar_motion(&self, event: &NSEvent) -> bool {
        if self.with_gesture(Gesture::lost_scrollbar) {
            self.set_scrollbar_drag(false);
        }
        let inside = self.scrollbar_region(event.locationInWindow()).is_some();
        self.set_scrollbar_hover(inside);
        self.block_hover(event.locationInWindow(), inside);
        if inside {
            // The pointer on the bar is not over the grid's text: a
            // ⌘-hovered link under the strip clears.
            self.clear_link();
            return true;
        }
        !self.is_first_responder()
    }

    /// Reports the keyboard's place to the owner pane; silent if the view is
    /// not yet attached to a pane. The owner is from `superview()`:
    /// the pane is this view's direct parent.
    fn keyboard_moved(&self, here: bool) {
        if let Some(pane) = self.pane() {
            pane.keyboard_moved(here);
        }
    }

    /// The cells the search panel covers ([`SearchCover`]) - `panel` is in the
    /// view's own coordinates (points). If there is no metrics or scale
    /// nothing is covered.
    pub(crate) fn search_cover(&self, panel: NSRect) -> SearchCover {
        let (Some((metrics, _)), Some(window)) = (self.ivars().metrics.get(), self.window()) else {
            return SearchCover::default();
        };
        let scale = window.backingScaleFactor();
        let origin = self.ivars().origin.get().map_or(0.0, Origin::px);
        // The view is flipped: the panel's bottom edge is `maxY`.
        cover_of(
            (panel.origin.y + panel.size.height) * scale,
            panel.origin.x * scale,
            f64::from(origin),
            metrics,
        )
    }

    /// The mouse translation's measure and grid ([`ViewIvars::metrics`]).
    pub(crate) fn metrics(&self) -> Option<(CellMetrics, (u16, u16))> {
        self.ivars().metrics.get()
    }

    /// The drawn frame's origin body ([`ViewIvars::origin`]); `None` before the link.
    pub(crate) fn origin(&self) -> Option<&Origin> {
        self.ivars().origin.get()
    }

    /// The session; `None` before it is born.
    pub(crate) fn session(&self) -> Option<&Arc<Session>> {
        self.ivars().session.get()
    }

    /// The ⌘-hover and ⌘-click state ([`crate::hyperlink`]).
    pub(crate) fn link_state(&self) -> &RefCell<LinkState> {
        &self.ivars().link
    }

    /// Binds the mouse translation's vertical origin; once, right after the
    /// link is born.
    ///
    /// A separate call from `set_metrics`, because its source is separate: that
    /// triple comes from the window geometry, this one from the link, and the
    /// link is set up after `set_metrics`
    /// (`pane::TerminalPane::start_session`). Had a second call been silently
    /// dropped the mouse would read the old body, i.e. an origin that is zero forever.
    pub(crate) fn attach_origin(&self, origin: Origin) {
        assert!(
            self.ivars().origin.set(origin).is_ok(),
            "origin bound a second time"
        );
    }

    /// The common body of the mouse button's **six** selectors: press or
    /// release, three buttons.
    ///
    /// The decision is given by `bt-core` ([`Session::mouse_button`]) - the
    /// mode is neither kept nor asked here. This is only the AppKit
    /// translation: the cell, the modifiers and the answer's three arms.
    ///
    /// **A press and a release go through different cell gates** and this is
    /// not an inconsistency, it is the two faces of [`OutOfGrid`]'s single
    /// rule. A press *starts* a gesture: a point falling outside the grid is
    /// rejected, so a press on the title bar, the left padding, the dock band
    /// and the fill band produces neither a report nor a selection. A release *ends* a started gesture: the point is
    /// clamped, because a dropped release would leave a **button stuck** in
    /// the application.
    ///
    /// On release `Clamp`'s `fill_rows` is passed as zero: the area above the
    /// band must give a cell too, `bt-core` does the clamping.
    fn button_event(&self, event: &NSEvent, button: MouseButton, pressed: bool) {
        // A debug page covers the terminal: a press is the page's, not the grid's.
        if let Some(pane) = self.pane()
            && pane.page_is_up()
        {
            // A release while the main button that pressed what the page carries is held is told
            // where it is as the moves were ([`BateriView::held_page_point`]): under another
            // window it is no drop on what that window hides. A press of the main button says
            // whether it pressed such a thing.
            let at = if pressed {
                self.page_point(event)
            } else {
                self.held_page_point(event)
            };
            if button == MouseButton::Left {
                self.ivars()
                    .page_carrying
                    .set(pressed && pane.page_carries_at(at));
            }
            // The buttons held on the page: while one is, the page follows the pointer wherever
            // it goes ([`ViewIvars::page_held`]).
            let (button, bit) = match button {
                MouseButton::Left => (PageButton::Left, 1),
                MouseButton::Right => (PageButton::Right, 2),
                MouseButton::Middle => (PageButton::Middle, 4),
            };
            let held = self.ivars().page_held.get();
            self.ivars()
                .page_held
                .set(if pressed { held | bit } else { held & !bit });
            pane.page_input(if pressed {
                Input::Press {
                    at,
                    button,
                    mods: crate::native_page::mods_of(event.modifierFlags()),
                    // The system's own count of a quick run of presses: 2 is a double click.
                    count: u32::try_from(event.clickCount()).unwrap_or(1).max(1),
                }
            } else {
                Input::Release {
                    at,
                    button,
                    mods: crate::native_page::mods_of(event.modifierFlags()),
                }
            });
            return;
        }
        let Some(session) = self.ivars().session.get() else {
            return;
        };
        if !pressed {
            match self.with_gesture(|g| g.released(button)) {
                Release::Report => {
                    let clamp = OutOfGrid::CLAMP;
                    if let Some(pointer) =
                        self.window_point_pointer(event.locationInWindow(), clamp)
                    {
                        self.report_button(session, button, false, pointer, event);
                    }
                }
                // The gesture in the dock ended: if it was a click without a drag the caret goes there.
                Release::Dock => session.dock_click(),
                // A ⌘-click on a link: opened if the pointer is still over the
                // range locked at the press and this is the first click.
                Release::Link => self.link_release(event),
                Release::Scrollbar => self.scrollbar_release(event),
                Release::Done => {}
            }
            return;
        }
        // A thumb still held at a press lost its release: let the bar go
        // (the ledger's `begin_press` forgets the route on its own, the link
        // would keep the bar held and dark).
        if button == MouseButton::Left && self.with_gesture(Gesture::lost_scrollbar) {
            self.set_scrollbar_drag(false);
        }
        // **The scroll bar's strip before everything**: while there is a bar
        // to draw and grab, a press there is the bar's in every mode — no
        // report, no selection, no ⌘-link, no context button. A program
        // asking for the mouse on the primary screen does not get the
        // strip's presses; the overlay scroller's bargain.
        if let Some((layout, y)) = self.scrollbar_region(event.locationInWindow()) {
            self.scrollbar_press(session, button, layout, y, event.locationInWindow());
            return;
        }
        // The upload line's buttons and the load indicator: on the
        // context line, without entering the gesture ledger -
        // a click is a button, it starts no drag.
        if button == MouseButton::Left && self.context_control(event) {
            return;
        }
        self.forget_link_menu();
        self.with_gesture(|g| g.begin_press(button));
        // **A ⌘-press on the shown link is the link's in every mode**:
        // neither a report (vim, htop, Claude Code see nothing) nor a selection,
        // Shift or not. Only a **verified** hover counts — the press before the
        // path's `stat` returned takes today's route.
        //
        // A **remote** link can also be dragged out to Finder: the
        // ledger keeps the press point and the first motion past the threshold
        // starts the file promise drag ([`Drag::Link`]).
        if button == MouseButton::Left
            && let Some(draggable) = self.link_press(event)
        {
            let at = event.locationInWindow();
            let from = draggable.then_some((at.x, at.y));
            self.with_gesture(|g| g.pressed_link(from));
            return;
        }
        // **The dock's input line before the grid** and without asking the
        // mouse mode at all: the band is not the application's screen but the
        // terminal's own surface. Only the left button; the
        // context line and the band's padding are rejected, so a press there does nothing.
        if button == MouseButton::Left
            && let Some(point) = self.window_point_dock(event.locationInWindow(), OutOfGrid::Reject)
        {
            let shift = modifiers(event).shift;
            let clicks = event.clickCount();
            match self.with_gesture(|g| g.pressed_dock(clicks, shift)) {
                Press::Select(kind) => session.dock_select(kind, point),
                Press::Extend => session.dock_extend(point),
            }
            return;
        }
        let Some(pointer) = self.window_point_pointer(event.locationInWindow(), OutOfGrid::Reject)
        else {
            // The fill band and the dock are never the application's screen: a
            // right click there is the terminal's, its context menu.
            if button == MouseButton::Right {
                self.context_menu(event);
            }
            return;
        };
        let cell = pointer.cell;
        let answer = self.report_button(session, button, true, pointer, event);
        // Mouse mode off (or Shift, the mode's escape): the right click is the
        // terminal's — its context menu. `pressed` sets no bit for a right
        // `Select`, so the menu swallowing `rightMouseUp:` leaves nothing stale.
        if button == MouseButton::Right && answer == Click::Select {
            self.context_menu(event);
        }
        let shift = modifiers(event).shift;
        let clicks = event.clickCount();
        match self.with_gesture(|g| g.pressed(button, answer, clicks, shift)) {
            // The anchor goes **with its half**: whichever half of the cell the
            // press is in, the boundary passes there and stays there throughout
            // the drag. On a single click the two ends are the same and the
            // selection is empty - a click without a drag selects nothing, Cmd-C
            // does not touch the pasteboard; the first motion in the opposite
            // direction does not empty the selection, it grows from the mouse's
            // end. On a double/triple click it takes the whole word/line under
            // the same point.
            Some(Press::Select(kind)) => session.set_selection(kind, cell, cell),
            Some(Press::Extend) => session.extend_selection(cell),
            None => {}
        }
    }

    /// Take-modify-put on the gesture ledger ([`ViewIvars::gesture`]). No
    /// `Session` call inside the closure: the ledger stays pure.
    fn with_gesture<R>(&self, change: impl FnOnce(&mut Gesture) -> R) -> R {
        let cell = &self.ivars().gesture;
        let mut gesture = cell.get();
        let answer = change(&mut gesture);
        cell.set(gesture);
        answer
    }

    /// The common body of a held drag: if the gesture is the application's a
    /// motion report, if the terminal's the selection's end. The route was
    /// locked at the press and is not asked again here
    /// ([`Gesture::dragged`]): releasing Shift or the application turning the
    /// mode off in the middle of the same gesture must not change the path.
    fn drag_event(&self, event: &NSEvent, button: MouseButton) {
        let at = event.locationInWindow();
        match self.with_gesture(|g| g.dragged(button, (at.x, at.y))) {
            // A ⌘-press on a remote link moved past the threshold: the file
            // promise drag to Finder. AppKit owns the mouse from here.
            Drag::Link => self.link_drag(event),
            // The thumb follows the pointer, out of the strip too.
            Drag::Scrollbar(grab) => self.scrollbar_drag(event, grab),
            Drag::Report => self.motion_event(event, Some(button)),
            Drag::Select => {
                if let Some((session, cell)) = self.session_cell(event) {
                    session.update_selection(cell);
                }
            }
            // A drag that began in the dock stays in the dock: the point is
            // clamped into the input block, it does not overflow onto the grid.
            // **A drag past the block's edge scrolls the vertical window**:
            // so the selection can extend to invisible rows in an
            // input past the ceiling. One row per event, i.e. as the mouse moves
            // beyond the edge - there is no periodic timer.
            Drag::SelectDock => {
                let at = event.locationInWindow();
                let clamp = OutOfGrid::CLAMP;
                if let Some(session) = self.ivars().session.get() {
                    let edge = self.dock_edge(at);
                    if edge != 0 {
                        session.dock_scroll(edge);
                    }
                    if let Some(point) = self.window_point_dock(at, clamp) {
                        session.dock_drag(point);
                    }
                }
            }
            Drag::Ignore => {}
        }
    }

    /// Sends the button report and, **if it was reported**, stamps the
    /// throttling's notch to that cell ([`Gesture::stamp`]). The criterion is
    /// the answer itself, because in the `Select` and `Ignored` arms nothing
    /// went to the application and stamping would silently swallow the first
    /// hover report there.
    fn report_button(
        &self,
        session: &Session,
        button: MouseButton,
        pressed: bool,
        pointer: Pointer,
        event: &NSEvent,
    ) -> Click {
        let answer = session.mouse_button(button, pressed, pointer, modifiers(event));
        if answer == Click::Sent {
            self.stamp_report(session, pointer);
        }
        answer
    }

    /// Stamps the throttle's notch with the place a report went to, in the
    /// unit the application's reports are in ([`Session::pixel_mouse`]).
    fn stamp_report(&self, session: &Session, pointer: Pointer) {
        match pointer.px.filter(|_| session.pixel_mouse()) {
            Some(px) => self.with_gesture(|g| g.stamp_pixel(px)),
            None => self.with_gesture(|g| g.stamp(pointer.cell)),
        }
    }

    /// Releases the buttons a lost `mouseUp:` left pressed in the application
    /// ([`Gesture::take_lost_releases`]). Silently dropping the bit is not
    /// enough: the application still thinks the button is **held** and grows its
    /// own selection on every motion report, so the release itself must be sent.
    ///
    /// The stale-bit cleanup at a press ([`Gesture::begin_press`]) does not
    /// replace this: that fixes the terminal's own ledger and runs only when the
    /// user **presses the same button again**.
    fn flush_lost_releases(&self, session: &Session, event: &NSEvent) {
        let lost: Vec<MouseButton> = self.with_gesture(|g| g.take_lost_releases().collect());
        if lost.is_empty() {
            return;
        }
        // The continuation of a gesture, not its start: the coordinate is clamped.
        let clamp = OutOfGrid::CLAMP;
        let Some(pointer) = self.window_point_pointer(event.locationInWindow(), clamp) else {
            return;
        };
        for button in lost {
            self.report_button(session, button, false, pointer, event);
        }
    }

    /// The single path of the motion report: buttonless (`mouseMoved:`) and
    /// held (`*MouseDragged:`).
    ///
    /// **The throttling is before the `bt-core` call** ([`Gesture::moved_to`]):
    /// if the cell did not change the `Term` lock is never taken. The notch is
    /// written even if no report goes - so that with the mode off too there
    /// remains a single resultless call per cell change, not per pixel.
    ///
    /// **While the application has DECSET 1016 on the notch is the pixel**
    /// ([`Gesture::moved_to_pixel`]): its reports are in pixels and a cell is
    /// too coarse for them, so every pixel of movement takes the lock - also
    /// when no mouse reporting is on (a program that leaves 1016 set and
    /// exits). The view cannot ask the mode, `Term` owns it; the cost is the
    /// per-event lock alacritty's own mouse path pays anyway.
    ///
    /// The cell's gate depends on the button ([`OutOfGrid`]): a held drag is
    /// the continuation of a started gesture and is clamped, while a buttonless
    /// motion *states* a place and is rejected outside the grid - a pointer
    /// roaming over the title bar must not report row 0 to the application.
    fn motion_event(&self, event: &NSEvent, button: Option<MouseButton>) {
        if self.pane().is_some_and(|pane| pane.page_is_up()) {
            return;
        }
        let Some(session) = self.ivars().session.get() else {
            return;
        };
        let outside = if button.is_some() {
            OutOfGrid::CLAMP
        } else {
            self.flush_lost_releases(session, event);
            OutOfGrid::Reject
        };
        let Some(pointer) = self.window_point_pointer(event.locationInWindow(), outside) else {
            return;
        };
        // The notch is the unit the application's reports are in: a pixel
        // while it has DECSET 1016 on, the cell otherwise.
        let moved = match pointer.px.filter(|_| session.pixel_mouse()) {
            Some(px) => self.with_gesture(|g| g.moved_to_pixel(px)),
            None => self.with_gesture(|g| g.moved_to(pointer.cell)),
        };
        if !moved {
            return;
        }
        session.mouse_motion(button, pointer, modifiers(event));
    }

    /// The session + the end under the event (cell and its half). `None` if
    /// the three (`session`, metrics, grid) are not all present: the
    /// selection's end cannot be moved with half the information. A point
    /// falling on the fill band below the top fade is also `None`
    /// ([`point_to_pointer`]).
    ///
    /// Today its only consumer is the drag; the button events want the session
    /// and the cell separately ([`BateriView::button_event`]), because the
    /// release takes the cell through another gate (`fill_rows = 0`).
    fn session_cell(&self, event: &NSEvent) -> Option<(Arc<Session>, SelectionPoint)> {
        let session = Arc::clone(self.ivars().session.get()?);
        let cell = self.event_cell(event)?;
        Some((session, cell))
    }

    /// Lowers the event point to a selection end. `None` while the metrics or
    /// the window do not exist yet, while the grid is zero-sized and above the
    /// fill band below the top fade - a point beyond the edge sticks, and the
    /// fade is the edge.
    fn event_cell(&self, event: &NSEvent) -> Option<SelectionPoint> {
        self.window_point_cell(event.locationInWindow(), self.clamp_above())
    }

    /// Lowers a point in window coordinates to a selection end - [`Self::event_cell`]'s
    /// eventless form: in key-driven scrolling there is no mouse event carrying the mouse's place.
    ///
    /// `outside` is a **parameter**, not a field: the same point becomes a
    /// selection end or a coordinate going to a report depending on its caller,
    /// and when it falls outside the grid the two want different things
    /// ([`OutOfGrid`]).
    fn window_point_cell(&self, in_window: NSPoint, outside: OutOfGrid) -> Option<SelectionPoint> {
        self.window_point_pointer(in_window, outside)
            .map(|pointer| pointer.cell)
    }

    /// [`Self::window_point_cell`] with the pixel too: what the mouse reports
    /// to the application are made of (`bt-core`'s [`Pointer`]).
    /// Where `event` is in the view, points from its top-left corner (the view is flipped): the
    /// coordinates a debug page of the kit is asked in.
    fn page_point(&self, event: &NSEvent) -> PagePoint {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        PagePoint::new(at.x as f32, at.y as f32)
    }

    /// Whether the pointer of `event` is over the page of the pane, and not over something that
    /// lies on top of it: the point is in the pane's visible area, and the view the window finds
    /// there is the pane or one of its own (the page's field). The handle of a divider reaches a
    /// few points into the panes either side of the gap; the tab column and the other pane are
    /// other views.
    fn over_page(&self, pane: &TerminalPane, event: &NSEvent) -> bool {
        let in_window = event.locationInWindow();
        let at = pane.convertPoint_fromView(in_window, None);
        let visible = pane.visibleRect();
        let inside = at.x >= visible.origin.x
            && at.x < visible.origin.x + visible.size.width
            && at.y >= visible.origin.y
            && at.y < visible.origin.y + visible.size.height;
        if !inside {
            return false;
        }
        let Some(content) = self.window().and_then(|window| window.contentView()) else {
            return false;
        };
        // `hitTest:` takes the point in the coordinates of the receiver's superview.
        // SAFETY: reading the superview on the main thread; the `Retained` keeps it alive.
        let above = unsafe { content.superview() };
        let there = above.map_or(in_window, |above| {
            above.convertPoint_fromView(in_window, None)
        });
        content
            .hitTest(there)
            .is_some_and(|hit| hit.isDescendantOf(pane))
    }

    /// What the press `event` (none: AppKit asks of no press) on this view is in a window that is
    /// not the person's ([`first_press`]): the page up is asked whether the main button there is on
    /// what it carries.
    fn first_press(&self, event: Option<&NSEvent>) -> FirstPress {
        let pane = self.pane().filter(|pane| pane.page_is_up());
        let left = event.is_some_and(|event| event.r#type() == NSEventType::LeftMouseDown);
        let carries = left
            && pane
                .as_ref()
                .zip(event)
                .is_some_and(|(pane, event)| pane.page_carries_at(self.page_point(event)));
        first_press(pane.is_some(), left, carries)
    }

    /// Where the person is, unless bateri is the application in front: that application, and the
    /// window directly in front of this view's ([`window_above`]).
    fn front_now(&self) -> Option<Front> {
        let mtm = self.mtm();
        if NSApplication::sharedApplication(mtm).isActive() {
            return None;
        }
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let above = self.window().and_then(|window| {
            let order = NSWindow::windowNumbersWithOptions(
                NSWindowNumberListOptions::AllApplications,
                mtm,
            )?;
            let order: Vec<NSInteger> = order.iter().map(|number| number.integerValue()).collect();
            window_above(&order, window.windowNumber())
        });
        Some(Front { app, above })
    }

    /// Where the person was when the press that begins a drag out came to this window behind
    /// another application's ([`LeftInFront`]): the drag hands the front back there.
    pub(crate) fn take_left_in_front(&self) -> Option<Front> {
        self.ivars().left_in_front.borrow_mut().take()
    }

    /// Whether another window is in front of this view's at the place of `event`: the frontmost
    /// window a press there would reach is not this one — another application's the person drags
    /// to while this window stayed behind it, one that floats over it, or none (the desktop).
    fn covered_at(&self, event: &NSEvent) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        let screen = window.convertPointToScreen(event.locationInWindow());
        NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(screen, 0, self.mtm())
            != window.windowNumber()
    }

    /// Where the page is told the pointer of `event` is while a button pressed on it is held: where
    /// it is, and out of the page's room where another window is in front of the page while the
    /// main button that pressed what the page carries is held ([`carried_to`]).
    fn held_page_point(&self, event: &NSEvent) -> PagePoint {
        let at = self.page_point(event);
        if self.ivars().page_carrying.get() {
            carried_to(at, self.covered_at(event))
        } else {
            at
        }
    }

    /// A move of the pointer, for the page of the pane if it is over it (or a button pressed on
    /// it is held). Leaving the page is told to it once, and then it hears nothing and sets no pointer ([`BateriView::page_over`]):
    /// the cursor rects of what the pointer is over decide the shape.
    fn page_pointer(&self, pane: &TerminalPane, event: &NSEvent) {
        // A button held on the page keeps the pointer the page's: it is told where the pointer
        // goes, over the page or not ([`ViewIvars::page_held`]).
        let held = self.ivars().page_held.get() != 0;
        if held || self.over_page(pane, event) {
            self.ivars().page_over.set(true);
            pane.page_input(Input::Move {
                at: self.held_page_point(event),
                mods: crate::native_page::mods_of(event.modifierFlags()),
            });
        } else {
            self.page_pointer_left(pane);
        }
    }

    /// A move with a button held, for the page of the pane if one is up ([`BateriView::page_pointer`],
    /// which follows a press of the page's wherever the pointer goes). `true` when a page is up:
    /// nothing of the drag is the grid's.
    fn page_drag(&self, event: &NSEvent) -> bool {
        let Some(pane) = self.pane().filter(|pane| pane.page_is_up()) else {
            return false;
        };
        self.page_pointer(&pane, event);
        true
    }

    /// A button of the pointer beyond the third went down or came up, for the page of the pane if
    /// one is up: told as its own event, never as a press ([`Input::Extra`]), and held like the
    /// others, so that the page follows the pointer until it is let go ([`ViewIvars::page_held`]).
    /// A side button of the mouse over a room of a browser (`true`: the room took it).
    fn page_side_button(&self, event: &NSEvent, pressed: bool) -> bool {
        let Some(pane) = self.pane().filter(|pane| pane.page_is_up()) else {
            return false;
        };
        pane.page_side_button(
            self.page_point(event),
            event.buttonNumber(),
            pressed,
            crate::native_page::mods_of(event.modifierFlags()),
        )
    }

    fn page_extra(&self, event: &NSEvent, pressed: bool) {
        let Some(pane) = self.pane().filter(|pane| pane.page_is_up()) else {
            return;
        };
        let Some((button, bit)) = page_extra_button(event.buttonNumber()) else {
            return;
        };
        let held = self.ivars().page_held.get();
        self.ivars()
            .page_held
            .set(if pressed { held | bit } else { held & !bit });
        pane.page_input(Input::Extra {
            at: self.page_point(event),
            button,
            down: pressed,
            mods: crate::native_page::mods_of(event.modifierFlags()),
        });
    }

    /// The pointer is not over the page any more: it is told once, and its answer sets no pointer.
    fn page_pointer_left(&self, pane: &TerminalPane) {
        if self.ivars().page_over.replace(false) {
            self.ivars().page_shape.replace(None);
            pane.page_input(Input::Leave);
        }
    }

    /// Whether the pointer was last over the page, and so whether its answer to a move may set the
    /// pointer's shape.
    pub(crate) fn page_pointer_is_over(&self) -> bool {
        self.ivars().page_over.get()
    }

    /// Gives the pointer the shape what it is over asked for, the page or a browser in it, and
    /// keeps it for AppKit to be told again (`cursorUpdate:`).
    pub(crate) fn set_page_shape(&self, shape: Retained<NSCursor>) {
        shape.set();
        self.ivars().page_shape.replace(Some(shape));
    }

    /// The text of `range` of the editor of the page with the keyboard, cut to its document, and
    /// the range it came to in `actual_range`: what an input method reads back around the caret.
    fn editor_substring(
        &self,
        range: NSRange,
        actual_range: NSRangePointer,
    ) -> Option<Retained<NSAttributedString>> {
        let editors = self.pane().and_then(|pane| pane.page_editing())?;
        let length = editors.length()?;
        let start = range.location.min(length);
        let len = range.length.min(length - start);
        let text = editors.text(start, len)?;
        // SAFETY: the pointer is either null or a valid `NSRange` on the caller's stack; that is
        // AppKit's contract.
        unsafe {
            if let Some(actual) = actual_range.as_mut() {
                *actual = NSRange::new(start, len);
            }
        }
        Some(NSAttributedString::from_nsstring(&NSString::from_str(
            &text,
        )))
    }

    /// A key an editor of the page gives to the system's handling of text: an input method, a
    /// dead key, a character. What it makes comes back through this view's text input, which hands
    /// it to the editor ([`TerminalPane::page_editing`]).
    pub(crate) fn type_into_editor(&self, event: &NSEvent) {
        self.interpretKeyEvents(&NSArray::from_slice(&[event]));
    }

    /// The page is gone: the pointer is over nothing of it, whatever it was last over.
    pub(crate) fn forget_page_pointer(&self) {
        self.ivars().page_over.set(false);
        self.ivars().page_shape.replace(None);
        self.ivars().page_held.set(0);
        self.ivars().page_carrying.set(false);
    }

    /// Pops up the menu a debug page asked for, where it said (the view's points). Items are
    /// enabled by hand: a targeted item would otherwise always be enabled. The pick comes back
    /// as [`BateriView::page_menu_picked`] with the entry's index in the tag, to be read against
    /// the menu shown ([`BateriView::shown_page_menu`]). A menu is shown while none is: tracking
    /// runs the main queue, so a reply of the page may ask for another while this one is open, and
    /// the person picks from what they see.
    pub(crate) fn show_page_menu(&self, menu: &PageMenu) {
        if !self.ivars().page_menu.raise(menu) {
            return;
        }
        let mtm = self.mtm();
        let shown = NSMenu::new(mtm);
        shown.setAutoenablesItems(false);
        for (index, entry) in menu.entries.iter().enumerate() {
            // A Paste is the host's own line: the kit's words, and the pasteboard is read only
            // when it is picked ([`TerminalPane::page_menu_pick`]). Its keys are the host's too,
            // ⌘V, not what the page says: the page does not choose them, and a line the person
            // sees must show what the key they press does.
            let (title, keys, enabled) = match entry {
                PageMenuEntry::Separator => {
                    shown.addItem(&NSMenuItem::separatorItem(mtm));
                    continue;
                }
                PageMenuEntry::Item {
                    title,
                    keys,
                    enabled,
                } => (title, keys.as_ref(), enabled),
                PageMenuEntry::Paste { title, enabled, .. } => (title, None, enabled),
            };
            // The keys that do the same on the page, shown at the end of the line in the menu's
            // own glyphs. A pop-up menu matches key equivalents only while it is open, so they
            // take no key from the page.
            let (key, mask) = match entry {
                PageMenuEntry::Paste { .. } => ("v".to_owned(), NSEventModifierFlags::Command),
                _ => keys
                    .map(crate::native_page::key_equivalent)
                    .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty())),
            };
            // SAFETY: `initWithTitle:action:keyEquivalent:` takes two `NSString`s and a selector
            // this view implements; `setTarget:` keeps the target weakly and the view outlives
            // the menu's modal tracking.
            let item = unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    Some(sel!(pageMenuPicked:)),
                    &NSString::from_str(&key),
                );
                item.setTarget(Some(self));
                item
            };
            item.setKeyEquivalentModifierMask(mask);
            item.setTag(index as isize);
            item.setEnabled(*enabled);
            shown.addItem(&item);
        }
        let at = NSPoint::new(f64::from(menu.at.x), f64::from(menu.at.y));
        shown.popUpMenuPositioningItem_atLocation_inView(None, at, Some(self));
        self.ivars().page_menu.lower();
    }

    /// The menu of the page that is open: what a pick is read against.
    pub(crate) fn shown_page_menu(&self) -> Option<ShownMenu> {
        self.ivars().page_menu.shown()
    }

    fn window_point_pointer(&self, in_window: NSPoint, outside: OutOfGrid) -> Option<Pointer> {
        let (metrics, (cols, rows)) = self.ivars().metrics.get()?;
        let point = self.convertPoint_fromView(in_window, None);
        let scale = self.window()?.backingScaleFactor();
        // The origin is the **drawn** frame's value: without a link (the first
        // window) it is zero and the drawing is stuck to the ceiling, so the two are consistent.
        let origin_px = self.ivars().origin.get().map_or(0.0, Origin::px);
        point_to_pointer(
            (point.x, point.y),
            metrics,
            f64::from(origin_px),
            outside,
            scale,
            cols,
            rows,
        )
    }

    /// Window point → row + column + half in the dock's input block. `None`
    /// if there is no dock or the point is outside the input block (under `Reject`).
    ///
    /// The geometry is from the **drawn frame** ([`bt_gpu::Origin::dock`]):
    /// the block's top and its row count are published in the same write
    /// as the grid's origin, so while the band grows the mouse reads neither the
    /// grid nor the block a frame behind. If no frame has been drawn yet, the
    /// PTY pad's single-row block ([`dock_input_top_px`]); the height in that
    /// arm is from the view's bounds - the drawable's size is set in the same
    /// call as that (`TerminalPane::sync_geometry`).
    ///
    /// A drawn frame with **zero** input rows (a remote session's status bar,
    /// or no band at all while a program reads the keyboard itself) is left
    /// to [`point_to_pointer`]'s rejection of a zero-row grid: no point is the
    /// dock's, so a click on the lowered grid's bottom row reaches the grid.
    pub(crate) fn window_point_dock(
        &self,
        in_window: NSPoint,
        outside: OutOfGrid,
    ) -> Option<SelectionPoint> {
        let (metrics, _) = self.ivars().metrics.get()?;
        // The dock's own width, in both arms below: the grid's would clamp a
        // click on the dock's last columns to the grid's edge.
        let cols = self.ivars().dock_cols.get();
        let dock_rows = self.ivars().dock_rows.get();
        if dock_rows == 0 {
            return None;
        }
        let point = self.convertPoint_fromView(in_window, None);
        let scale = self.window()?.backingScaleFactor();
        let (top, rows) = match self.ivars().origin.get().and_then(Origin::dock) {
            Some((top, rows)) => (f64::from(top), rows),
            None => (
                dock_input_top_px(self.bounds().size.height * scale, metrics, dock_rows),
                1,
            ),
        };
        dock_point_to_cell((point.x, point.y), metrics, top, outside, scale, cols, rows)
    }

    /// A key, a press, the wheel or a mouse move: the remote load indicator
    /// keeps sampling while the user is around. A stamp, no
    /// `Term` lock — it runs at mouse-move rate.
    fn note_interaction(&self) {
        if let Some(pane) = self.pane() {
            pane.note_interaction();
        }
    }

    /// A key reached the terminal: the pane's dock arrival, if any, ends.
    fn skip_arrival(&self) {
        if let Some(pane) = self.pane() {
            pane.skip_arrival();
        }
    }

    /// The owner pane of this view - its direct superview;
    /// `None` if the view is not yet attached to a pane. There is no linear
    /// search in a window list or reaching for the application delegate: the
    /// owner is in the view tree.
    pub(crate) fn pane(&self) -> Option<Retained<TerminalPane>> {
        // SAFETY: reading the superview; the returned `Retained` keeps it alive
        // for the caller and we are on the main thread (`MainThreadOnly`).
        let parent = unsafe { self.superview() }?;
        parent.downcast::<TerminalPane>().ok()
    }

    /// Window point → dock-local column on the context line and the context
    /// line's budget: the line is **below** the input
    /// block, the column pitch is the small class's advance. `None` if there is
    /// no dock, no frame yet or the point is not on the context line.
    ///
    /// The **single** geometry of click and hover; the button's column range
    /// comes from the same layout as the drawing (`bt_core::transfer_button_at`),
    /// so the column the two see and the drawn fill cannot diverge.
    fn context_column(&self, in_window: NSPoint) -> Option<(u16, u16)> {
        let (metrics, _) = self.ivars().metrics.get()?;
        let budget = self.context_budget()?;
        let (top, rows) = self.ivars().origin.get().and_then(Origin::dock)?;
        let scale = self.window()?.backingScaleFactor();
        let at = self.convertPoint_fromView(in_window, None);
        let col = context_col_at(
            metrics,
            top,
            rows,
            self.context_trailing(budget),
            (at.x * scale, at.y * scale),
        )?;
        Some((col, budget))
    }

    /// Where the context row's trailing zone starts and how far the strip's
    /// leftover moves it - what the last frame drew, read from the plan the
    /// cells were placed by (`Session::footer_trailing`; the click and hover
    /// re-plan the same way) and the grid's offset. `None` → the row stands
    /// where the small grid puts it.
    fn context_trailing(&self, budget: u16) -> Option<ContextTrailing> {
        let session = self.ivars().session.get()?;
        ContextTrailing::new(
            session.footer_trailing(budget),
            self.ivars().context.get().offset_px,
        )
    }

    /// The rectangle, at view points, of the dock-local `[start, end)` column
    /// range on the context line - the inverse of [`Self::context_column`],
    /// from the same geometry ([`context_span_px`]): the anchor of the "Show
    /// files (N)" popover and the buttons' hand cursor
    /// ([`Self::hand_cursor_rects`]).
    pub(crate) fn context_span_rect(&self, start: u16, end: u16) -> Option<NSRect> {
        let (metrics, _) = self.ivars().metrics.get()?;
        let (top, rows) = self.ivars().origin.get().and_then(Origin::dock)?;
        let scale = self.window()?.backingScaleFactor();
        let trailing = self.context_trailing(self.context_budget()?);
        let (x, y, width, height) = context_span_px(metrics, top, rows, trailing, start, end);
        Some(NSRect::new(
            NSPoint::new(x / scale, y / scale),
            NSSize::new(width / scale, height / scale),
        ))
    }

    /// The context line's budget (`grid::Grid::context`, the very number the
    /// dock was laid out with); `None` if there is no metrics.
    pub(crate) fn context_budget(&self) -> Option<u16> {
        self.ivars().metrics.get()?;
        Some(self.ivars().context.get().cols)
    }

    /// The upload buttons' hand cursor: AppKit's **cursor
    /// rect**, the button's whole fill. Not `set()`, because the window's
    /// re-evaluation of the cursor (every `↑ N%` write of the title, becoming
    /// key, the frame) sends the view `cursorUpdate:` and `NSView`'s default
    /// sets the arrow - measured; a hand set by hand turned back into an arrow
    /// at every percentage change and came back at the next refresh. The cursor
    /// rect is that evaluation's **input**: inside the rectangle AppKit sets the
    /// hand itself, outside the arrow, in a non-key window none at all.
    ///
    /// The ⌘-hovered link's cells join the **same** list: one
    /// `resetCursorRects`, one comparison in [`Self::sync_cursor_rects`].
    fn hand_cursor_rects(&self) {
        let rects = self.hand_rects();
        let hand = NSCursor::pointingHandCursor();
        for rect in &rects {
            self.addCursorRect_cursor(*rect, &hand);
        }
        self.ivars().cursor_rects.replace(rects);
    }

    /// The program's pointer shape (OSC 22) over the grid: a cursor rect, for
    /// [`Self::hand_cursor_rects`]' reason. AppKit sets it when the pointer
    /// moves into the rectangle or the rects are rebuilt — a shape asked for
    /// while the pointer stands still shows at its next move.
    fn program_cursor_rect(&self) {
        let program = self.program_cursor();
        if let Some((rect, shape)) = program {
            self.addCursorRect_cursor(rect, &pointer::cursor(shape));
        }
        self.ivars().program_cursor.set(program);
    }

    /// Where the program's shape shows and which it is: the grid's part of
    /// the view — above the dock's input block, left of the scroll bar's strip
    /// while there is a bar, so bateri's own parts keep their cursors — and
    /// `Session::pointer_shape`. `None` without a shape, and while ⌘ shows a
    /// link: AppKit leaves overlapping cursor rects undefined, and over a
    /// link the hand is bateri's (the protocol lets the terminal choose there).
    fn program_cursor(&self) -> Option<(NSRect, PointerShape)> {
        let shape = self.session()?.pointer_shape()?;
        if !self.link_rects().is_empty() {
            return None;
        }
        let scale = self.window()?.backingScaleFactor();
        let bounds = self.bounds();
        let mut size = bounds.size;
        if let Some(origin) = self.origin() {
            if let Some((top, _)) = origin.dock() {
                size.height = size.height.min(f64::from(top) / scale);
            }
            let bar = origin.scrollbar();
            if bar.drawable() {
                size.width = size.width.min(f64::from(bar.strip_x()) / scale);
            }
        }
        Some((NSRect::new(bounds.origin, size), shape))
    }

    /// Every hand-cursor rectangle: the context row's parts, the shown link
    /// and the scroll bar's drawn block marks.
    fn hand_rects(&self) -> Vec<NSRect> {
        let mut rects = self.footer_rects();
        rects.extend(self.link_rects());
        rects.extend(self.block_rects());
        rects
    }

    /// The context row's clickable parts, in view points — the same ranges as
    /// their clicks and their popovers' anchors (`TerminalPane::footer_spans`,
    /// the drawing's plan); empty without a row.
    fn footer_rects(&self) -> Vec<NSRect> {
        let (Some(pane), Some(context)) = (self.pane(), self.context_budget()) else {
            return Vec::new();
        };
        pane.footer_spans(context)
            .into_iter()
            .filter_map(|(_, start, end)| self.context_span_rect(start, end))
            .collect()
    }

    /// Makes the installed cursor rects refresh if they are stale: buttons
    /// appeared or went away (so the hand does not hang), or the dock's
    /// **drawn** place moved - point size, window size, the band's gliding, the
    /// alternate screen — or the program's shape or its rectangle changed. The
    /// rectangle is read from the last drawn frame and AppKit's own triggers
    /// (the frame) can run before that frame, so the criterion is the geometry
    /// itself. The callers are every motion, every refresh
    /// (`TerminalPane::footer_hover`, `show_transfer`) and the program's new
    /// shape (`Wake::pointer_changed`); on the same rectangles it is a no-op,
    /// i.e. the cursor is not re-evaluated.
    pub(crate) fn sync_cursor_rects(&self) {
        let fresh = self.hand_rects();
        if *self.ivars().cursor_rects.borrow() == fresh
            && self.ivars().program_cursor.get() == self.program_cursor()
        {
            return;
        }
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
    }

    /// Whether the click landed on a part of the context row — an upload
    /// button, the server's name, the load indicator, the listening ports — and did its
    /// work (`TerminalPane::footer_click`; ⌘ opens the port under it); `true`
    /// → the click was consumed. The geometry is [`Self::context_column`]'s.
    fn context_control(&self, event: &NSEvent) -> bool {
        let command = event
            .modifierFlags()
            .contains(NSEventModifierFlags::Command);
        self.context_column(event.locationInWindow())
            .zip(self.pane())
            .is_some_and(|((col, context), pane)| pane.footer_click(col, context, command))
    }

    /// The mouse's **current** place on the context line ([`Self::context_column`]):
    /// an eventless question - so the hover is recomputed when the line changes
    /// under the mouse (refresh, the list closed, the window became key).
    pub(crate) fn pointer_context_column(&self) -> Option<(u16, u16)> {
        self.context_column(self.window()?.mouseLocationOutsideOfEventStream())
    }

    /// The context row's part under the mouse: a frame only when the part
    /// changes (`TerminalPane::footer_hover`).
    fn footer_hover(&self, event: &NSEvent) {
        if let Some(pane) = self.pane() {
            pane.footer_hover(self.context_column(event.locationInWindow()));
        }
    }

    /// If the wheel is above the dock's input block it gives it to the dock's
    /// vertical window; `true` → the event was consumed. If the
    /// dock does not overflow (`Session::dock_scroll` `false`) the event is the
    /// grid's, as today.
    fn dock_wheel(&self, event: &NSEvent, session: &Session, lines: i32) -> bool {
        self.window_point_dock(event.locationInWindow(), OutOfGrid::Reject)
            .is_some()
            && session.dock_scroll(lines)
    }

    /// Where the point is relative to the dock's input block: `1` if above (the
    /// window should scroll backward), `-1` if below, `0` if inside or there is
    /// no dock - `Session::dock_scroll`'s direction. The geometry is
    /// [`Self::window_point_dock`]'s.
    fn dock_edge(&self, in_window: NSPoint) -> i32 {
        let Some((metrics, _)) = self.ivars().metrics.get() else {
            return 0;
        };
        let Some((top, rows)) = self.ivars().origin.get().and_then(Origin::dock) else {
            return 0;
        };
        let Some(window) = self.window() else {
            return 0;
        };
        let y = self.convertPoint_fromView(in_window, None).y * window.backingScaleFactor()
            - f64::from(top);
        let height = f64::from(metrics.cell_px().1) * f64::from(rows);
        if y < 0.0 {
            1
        } else if y >= height {
            -1
        } else {
            0
        }
    }

    /// The selection's clamp over the drawn frame: the fill band's length and
    /// the top fade's height - from the **same body** as the origin
    /// ([`bt_gpu::Origin`]), so the three belong to the same frame. Zero and
    /// zero if there is no link: no band, no fade and no drawing.
    fn clamp_above(&self) -> OutOfGrid {
        let origin = self.ivars().origin.get();
        OutOfGrid::Clamp {
            fill_rows: origin.map_or(0, Origin::fill_rows),
            edge_px: origin.map_or(0.0, |origin| f64::from(origin.edge_px())),
        }
    }

    /// A window scroll; if there is a held drag it moves the selection's end to
    /// the cell **now** under the mouse - the mouse did not move but the content
    /// under it changed. Going down into the scrollback with the button held
    /// (wheel or Shift+PgUp) extends the selection there; the anchor is in
    /// `bt-core` at the grid's absolute position, it does not slide. The two
    /// triggers pass through a **single** path so that the same gesture does not
    /// show two different behaviours.
    ///
    /// The mouse position is read from the window, not the event
    /// (`mouseLocationOutsideOfEventStream`): a key event has no position.
    ///
    /// `dragging` alone is not enough: if `mouseUp:` never reaches this view (a
    /// modal in the middle of a drag, a system gesture) the flag stays stale
    /// `true` and every buttonless scroll would silently extend the old
    /// selection - the next Cmd-C copies it. Whether the button is **really**
    /// held is asked of the system; if not, the stale flag is lowered here.
    fn follow_pointer(&self, session: &Session) {
        if !self.ivars().gesture.get().dragging() {
            return;
        }
        if NSEvent::pressedMouseButtons() & 1 == 0 {
            self.with_gesture(Gesture::lost_drag);
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        // If `None` comes the end is **not moved**: if the mouse went over the
        // fill band the selection stays at its last valid cell, it does not
        // jump to row 0. In the top fade, or above the window, it does — that
        // is the window's edge.
        if let Some(cell) = self.window_point_cell(
            window.mouseLocationOutsideOfEventStream(),
            self.clamp_above(),
        ) {
            session.update_selection(cell);
        }
    }
}

/// The context line's cell band, in physical pixels and in the view's
/// (flipped) space: `[top, bottom)`. `top`/`rows` are the drawn frame's dock
/// (`Origin::dock`). The band is the fill itself (`Frame::dock_button_draws`);
/// the gap above it and the breathing padding below it are outside the fill.
fn context_band_px(metrics: CellMetrics, top: f32, rows: u16) -> (f64, f64) {
    let band_top = f64::from(top)
        + f64::from(metrics.cell_px().1) * f64::from(rows)
        + f64::from(bt_gpu::context_row_offset(rows, metrics));
    (band_top, band_top + f64::from(metrics.cell_px().1))
}

/// Physical-pixel point → dock-local column on the context line; `None` if
/// outside the band or the left padding. The column pitch is the small
/// class's advance, and the trailing zone's columns sit the strip's leftover
/// further right (`trailing`, [`bt_gpu::context_col_under`]). The inverse of
/// [`context_span_px`]: click, hover and the hand cursor read these two, so
/// the column and the rectangle cannot diverge.
fn context_col_at(
    metrics: CellMetrics,
    top: f32,
    rows: u16,
    trailing: Option<ContextTrailing>,
    (x, y): (f64, f64),
) -> Option<u16> {
    let (band_top, band_bottom) = context_band_px(metrics, top, rows);
    let x = x - f64::from(metrics.side_left_px());
    if y < band_top || y >= band_bottom || x < 0.0 {
        return None;
    }
    bt_gpu::context_col_under(x, f64::from(metrics.context_cell_px()), trailing)
}

/// The rectangle of the dock-local `[start, end)` column range, physical
/// pixels: `(x, y, width, height)` - the inverse of [`context_col_at`]. Both
/// edges go through `bt_gpu::context_shift_px`, the function the drawing
/// positions the cells and the buttons' fills by.
fn context_span_px(
    metrics: CellMetrics,
    top: f32,
    rows: u16,
    trailing: Option<ContextTrailing>,
    start: u16,
    end: u16,
) -> (f64, f64, f64, f64) {
    let (band_top, band_bottom) = context_band_px(metrics, top, rows);
    let cell = f64::from(metrics.context_cell_px());
    let edge = |col: u16| {
        f64::from(metrics.side_left_px())
            + f64::from(col) * cell
            + f64::from(bt_gpu::context_shift_px(col, trailing))
    };
    let x = edge(start);
    let width = edge(end.max(start)) - x;
    (x, band_top, width, band_bottom - band_top)
}

#[cfg(test)]
mod tests {
    use super::*;

    use objc2_foundation::ns_string;

    #[test]
    fn a_page_is_told_the_part_of_the_gesture_each_wheel_event_is() {
        let none = NSEventPhase::None;
        assert_eq!(
            page_wheel_phases(none, none),
            [Phase::Wheel],
            "a mouse's wheel"
        );
        assert_eq!(
            page_wheel_phases(NSEventPhase::MayBegin, none),
            [Phase::Begin]
        );
        assert_eq!(
            page_wheel_phases(NSEventPhase::Began, none),
            [Phase::Begin, Phase::Move],
            "the first move of a gesture starts it"
        );
        assert_eq!(
            page_wheel_phases(NSEventPhase::Changed, none),
            [Phase::Move]
        );
        assert_eq!(
            page_wheel_phases(NSEventPhase::Stationary, none),
            [Phase::Move]
        );
        assert_eq!(page_wheel_phases(NSEventPhase::Ended, none), [Phase::Lift]);
        assert_eq!(
            page_wheel_phases(NSEventPhase::Cancelled, none),
            [Phase::Lift]
        );
        assert_eq!(page_wheel_phases(none, NSEventPhase::Began), [Phase::Coast]);
        assert_eq!(
            page_wheel_phases(none, NSEventPhase::Changed),
            [Phase::Coast]
        );
        assert_eq!(page_wheel_phases(none, NSEventPhase::Ended), [Phase::Stop]);
    }

    #[test]
    fn a_page_is_told_the_part_of_a_pinch_or_a_rotation_each_event_is() {
        assert_eq!(page_gesture_phase(NSEventPhase::Began), GesturePhase::Begin);
        assert_eq!(
            page_gesture_phase(NSEventPhase::Changed),
            GesturePhase::Move
        );
        assert_eq!(page_gesture_phase(NSEventPhase::Ended), GesturePhase::End);
        assert_eq!(
            page_gesture_phase(NSEventPhase::Cancelled),
            GesturePhase::End,
            "AppKit giving the gesture up is its end: the page lets go of what it kept"
        );
        assert_eq!(
            page_gesture_phase(NSEventPhase::None),
            GesturePhase::Move,
            "a pinch with no phase (a device that has none) is a move"
        );
    }

    /// AppKit's swipe is positive to the left and up; the page's is positive to the right and down.
    #[test]
    fn a_swipe_is_told_to_the_page_right_and_down_positive() {
        assert_eq!(page_swipe_step(1.0, 0.0), (-1, 0), "to the left");
        assert_eq!(page_swipe_step(-1.0, 0.0), (1, 0), "to the right");
        assert_eq!(page_swipe_step(0.0, 1.0), (0, -1), "up");
        assert_eq!(page_swipe_step(0.0, -1.0), (0, 1), "down");
        assert_eq!(page_swipe_step(0.0, 0.0), (0, 0));
        assert_eq!(page_swipe_step(1.0, -1.0), (-1, 1));
    }

    /// The buttons at a mouse's side are the page's by their own number: AppKit counts the left,
    /// right and middle from 0, the page from 1, and the bit that holds one is below the byte's end.
    #[test]
    fn a_button_beyond_the_third_is_counted_from_one_and_held_by_its_own_bit() {
        for (number, button, bit) in [(3, 4, 8), (4, 5, 16), (5, 6, 32), (7, 8, 128)] {
            assert_eq!(page_extra_button(number), Some((button, bit)));
        }
        // The three the page knows as presses are not its extras, and a button past the last bit
        // is no one's.
        for number in [-1, 0, 1, 2, 8, 20] {
            assert_eq!(page_extra_button(number), None, "{number}");
        }
        // The held bits of the three are 1, 2 and 4 (`button_event`), and the others do not meet.
        assert!([1u8, 2, 4].iter().all(|bit| bit & 0b1111_1000 == 0));
    }

    /// In a window behind another application's, a press on a page is the page's, and a press of
    /// the main button on what it carries leaves the window behind until the button comes up;
    /// the terminal's grid takes no first press, whatever the button.
    #[test]
    fn a_press_in_a_window_behind_is_a_pages_and_never_the_grids() {
        let taken = |stays_behind| FirstPress {
            taken: true,
            stays_behind,
        };
        let none = FirstPress {
            taken: false,
            stays_behind: false,
        };
        assert_eq!(
            first_press(true, true, true),
            taken(true),
            "a row that carries"
        );
        assert_eq!(
            first_press(true, true, false),
            taken(false),
            "a button: it acts, and the window comes forward at once"
        );
        assert_eq!(
            first_press(true, false, false),
            taken(false),
            "another button"
        );
        for (left, carries) in [(true, true), (true, false), (false, false)] {
            assert_eq!(first_press(false, left, carries), none, "the grid");
        }
    }

    /// AppKit asks the view the two questions of a press in a window behind, and the view answers
    /// both from [`first_press`]; a page is told the pointer out of its room under another window
    /// for its moves and its release alike, and the drag, once begun, leaves the window where it
    /// is. A source scan, because a view needs a window server.
    #[test]
    fn a_drag_out_of_a_window_behind_leaves_it_behind() {
        let source = include_str!("view.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let method = |selector: &str| {
            let head = format!("#[unsafe(method({selector}))]");
            let at = source.find(&head).unwrap_or_else(|| panic!("{selector}"));
            &source[at..at + source[at..].find("\n        }\n").expect("its end")]
        };
        assert!(
            method("acceptsFirstMouse:").contains("self.first_press(event).taken"),
            "{}",
            method("acceptsFirstMouse:")
        );
        assert!(
            method("shouldDelayWindowOrderingForEvent:")
                .contains("self.first_press(Some(event)).stays_behind")
        );
        let body = |head: &str| {
            let at = source.find(head).unwrap_or_else(|| panic!("{head}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let pointer = body("    fn page_pointer(");
        assert!(
            pointer.contains("at: self.held_page_point(event),"),
            "{pointer}"
        );
        let button = body("    fn button_event(");
        assert!(button.contains("self.held_page_point(event)"), "{button}");
        assert!(
            button.contains(".set(pressed && pane.page_carries_at(at));"),
            "{button}"
        );
        assert!(
            body("    pub(crate) fn forget_page_pointer(")
                .contains("self.ivars().page_carrying.set(false);"),
            "a drag that began, or a page that went, holds no press"
        );
        let carry = include_str!("carry.rs");
        let begin = &carry[carry.find("pub(crate) fn begin(").expect("begin")..];
        let begin = &begin[..begin.find("\n}\n").expect("its end")];
        let kept = begin
            .find(".preventWindowOrdering();")
            .expect("the window is kept where it is");
        let session = begin
            .find("view.beginDraggingSessionWithItems_event_source(")
            .expect("the session");
        assert!(kept < session, "{begin}");
        // The application in front at the press goes with the drag, and gets the front back at
        // its end where the press made bateri the active one.
        assert!(
            method("shouldDelayWindowOrderingForEvent:")
                .contains(".asked(event.timestamp(), front);")
        );
        assert!(method("mouseDown:").contains(".pressed(event.timestamp());"));
        assert!(method("mouseUp:").contains(".left_in_front.borrow_mut().released();"));
        assert!(
            begin.contains("pane.view().take_left_in_front(),"),
            "{begin}"
        );
        let ended = &carry[carry
            .find("#[unsafe(method(draggingSession:endedAtPoint:operation:))]")
            .expect("the drag's end")..];
        let ended = &ended[..ended.find("\n        }\n").expect("its end")];
        let active = ended
            .find("NSApplication::sharedApplication(self.mtm()).isActive()")
            .expect("only where bateri was made active");
        let handed = ended
            .find(".activateWithOptions(NSApplicationActivationOptions::empty());")
            .expect("the application gets the front back");
        let ordered = ended
            .find("window.orderWindow_relativeTo(NSWindowOrderingMode::Below, above);")
            .expect("and bateri's window goes back under the one in front of it");
        assert!(active < handed && handed < ordered, "{ended}");
    }

    /// The window bateri's goes back under is the one directly in front of it when the press came.
    #[test]
    fn the_window_in_front_of_bateris_is_the_one_before_it() {
        assert_eq!(window_above(&[7, 3, 9, 4], 9), Some(3));
        assert_eq!(window_above(&[7, 3, 9, 4], 7), None, "frontmost");
        assert_eq!(window_above(&[7, 3, 9, 4], 5), None, "not in the list");
        assert_eq!(window_above(&[], 5), None);
    }

    /// The application in front when a press that keeps the window behind came is kept for that
    /// press alone: a press AppKit asked of and did not deliver, a click, a drag that took it, and a
    /// press with bateri in front leave nothing to hand the front back to.
    #[test]
    fn the_application_in_front_is_kept_for_the_press_it_was_in_front_of() {
        let mut kept = LeftInFront::default();
        kept.asked(1.0, Some("Finder"));
        kept.pressed(1.0);
        assert_eq!(kept.take(), Some("Finder"), "the drag of that press");
        assert_eq!(kept.take(), None, "taken once");

        kept.asked(2.0, Some("Finder"));
        kept.pressed(3.0);
        assert_eq!(kept.take(), None, "asked of a press that did not come");

        kept.asked(4.0, Some("Finder"));
        kept.pressed(4.0);
        kept.released();
        assert_eq!(kept.take(), None, "a click: the window comes forward");

        kept.asked(5.0, Some("Finder"));
        kept.asked(6.0, None);
        kept.pressed(6.0);
        assert_eq!(kept.take(), None, "bateri was in front");
    }

    /// A pinch over a browser is the browser's before it is the page's: the room is asked first,
    /// and what it leaves goes to the page of the kit as it did. A source scan, because a view
    /// needs a window server.
    #[test]
    fn a_pinch_over_a_browser_goes_to_the_browser_before_the_page() {
        let source = include_str!("view.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let head = "#[unsafe(method(magnifyWithEvent:))]";
        let at = source.find(head).expect("magnifyWithEvent:");
        let body = &source[at..at + source[at..].find("\n        }\n").expect("its end")];
        let room = body
            .find("pane.page_pinch_in_room(at, by, phase)")
            .expect("the room is asked");
        let page = body.find("page.magnify(").expect("the page is told");
        assert!(room < page, "{body}");
        assert!(body[room..page].contains("return;"), "{body}");
        let pane = include_str!("pane.rs");
        let ask = &pane[pane
            .find("fn page_pinch_in_room(")
            .expect("the pane's question")..];
        let ask = &ask[..ask.find("\n    }\n").expect("its end")];
        assert!(
            ask.contains("self.page_is_up()")
                && ask.contains("browsers.magnify(self, at, by, phase)"),
            "{ask}"
        );
    }

    /// The mouse's side buttons go to a browser's room before the page of the kit hears them: the
    /// room has back and forward (3 and 4), and the page has the rest, or those where no room is
    /// under the pointer. A source scan, because a view needs a window server.
    #[test]
    fn a_side_button_over_a_browser_goes_to_the_browser_before_the_page() {
        let source = include_str!("view.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        for (selector, down) in [("otherMouseDown:", "true"), ("otherMouseUp:", "false")] {
            let head = format!("#[unsafe(method({selector}))]");
            let at = source.find(&head).unwrap_or_else(|| panic!("{selector}"));
            let body = &source[at..at + source[at..].find("\n        }\n").expect("its end")];
            let room = body
                .find(&format!("self.page_side_button(event, {down})"))
                .unwrap_or_else(|| panic!("{selector}: the room is asked"));
            let page = body
                .find(&format!("self.page_extra(event, {down})"))
                .unwrap_or_else(|| panic!("{selector}: the page is told"));
            assert!(room < page, "{body}");
        }
        let ask = &source[source
            .find("    fn page_side_button(")
            .expect("the view's question")..];
        let ask = &ask[..ask.find("\n    }\n").expect("its end")];
        assert!(
            ask.contains("pane.page_is_up()")
                && ask.contains("pane.page_side_button(")
                && ask.contains("event.buttonNumber()"),
            "{ask}"
        );
        let pane = include_str!("pane.rs");
        let ask = &pane[pane
            .find("fn page_side_button(")
            .expect("the pane's question")..];
        let ask = &ask[..ask.find("\n    }\n").expect("its end")];
        assert!(
            ask.contains("self.page_is_up()") && ask.contains("browsers.side_button("),
            "{ask}"
        );
    }

    /// The wheel's phase reaches the room's swipe: the page's reading of it (the fingers coming
    /// down, moving, leaving, the momentum) is what the swipe follows, and a swipe the arrow follows
    /// is kept from the engine. A source scan.
    #[test]
    fn the_wheel_phase_reaches_the_rooms_swipe() {
        let pane = include_str!("pane.rs");
        let wheel = &pane[pane
            .find("    pub(crate) fn page_wheel(")
            .expect("page_wheel")..];
        let wheel = &wheel[..wheel.find("\n    }\n").expect("its end")];
        let squeezed: String = wheel.split_whitespace().collect();
        assert!(
            squeezed.contains(
                "browsers.wheel(self,at,crate::native_browser::Wheel{dx,dy,phase,precise},mods)"
            ) || squeezed.contains(
                "browsers.wheel(self,at,crate::native_browser::Wheel{dx,dy,phase,precise,},mods,)"
            ),
            "{wheel}"
        );
    }

    /// A page of the kit hears a pinch, a double tap, a rotation, a swipe and the force of a press
    /// when one is up, and the grid is the responder chain's, as it was: each handler hands the
    /// event to `super` where no page is up. A source scan, because a view needs a window server.
    #[test]
    fn a_trackpads_fingers_reach_a_page_and_the_grid_leaves_them_to_the_responder_chain() {
        let source = include_str!("view.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        for (selector, tell) in [
            ("magnifyWithEvent:", "page.magnify("),
            ("smartMagnifyWithEvent:", "page.smart_magnify("),
            ("rotateWithEvent:", "page.rotate("),
            ("swipeWithEvent:", "page.swipe("),
            ("pressureChangeWithEvent:", "page.pressure("),
        ] {
            let head = format!("#[unsafe(method({selector}))]");
            let at = source.find(&head).unwrap_or_else(|| panic!("{selector}"));
            let body = &source[at..at + source[at..].find("\n        }\n").expect("its end")];
            assert!(body.contains("pane.page_is_up()"), "{selector}");
            assert!(body.contains(tell), "{selector}");
            assert!(
                body.contains(&format!(
                    "msg_send![super(self), {}",
                    selector.trim_end_matches(':')
                )) || body.contains(&format!("msg_send![super(self), {selector}")),
                "{selector}: no page, no change"
            );
        }
        // The pointer's events say the modifiers they were made with: a `Mods::default()` is a ⌘
        // let go of.
        for needle in ["Input::Move {", "Input::Release {", "Input::Extra {"] {
            let at = source.find(needle).unwrap_or_else(|| panic!("{needle}"));
            assert!(
                source[at..at + 220].contains("mods: crate::native_page::mods_of("),
                "{needle}"
            );
        }
    }

    /// What the view takes as a drop is two kinds, in one order: bateri's own carry first, then
    /// files, and nothing of a plain-text type. A carry is the process's own (its source, not the
    /// type's name), is entered by a terminal alone and goes through the pane's gate and
    /// `Session::paste`; it is never uploaded, remote pane or not. A source scan, because a drop
    /// needs a window server and a drag from another process.
    #[test]
    fn a_drop_is_bateris_own_carry_first_then_files_and_never_text_from_anywhere_else() {
        let source = include_str!("view.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |signature: &str, end: &str| {
            let at = source
                .find(signature)
                .unwrap_or_else(|| panic!("{signature}"));
            &source[at..at + source[at..].find(end).expect("its end")]
        };
        // Registered for the file URL, the carry's type and a web address (which only a page is
        // given), and no plain-text type.
        let new = body("    pub(crate) fn new(mtm", "        this\n    }");
        assert!(
            new.contains("NSPasteboardTypeFileURL") && new.contains("crate::carry::carry_type()")
        );
        assert!(new.contains("NSPasteboardTypeURL"));
        assert!(!new.contains("NSPasteboardTypeString"));
        // The carry's arm is before the files' in the release, and in the entering and the moves.
        let perform = body("        fn perform_drag_operation(", "\n        }\n");
        assert!(
            perform.find("crate::carry::taken(sender)") < perform.find("self.drop_files(sender)")
        );
        // The files a carry promised are let go of where a terminal pane took the drop: nobody
        // will ask for them, and the drop ended with an operation.
        assert!(
            perform.contains("crate::carry::release(sender)"),
            "{perform}"
        );
        // A web address that is no file goes to a page of the kit (`link_dropped`) and nowhere
        // else: not typed or pasted into a terminal, not uploaded; and it is looked at before
        // the files, which are never an address.
        assert!(
            perform.find("self.drop_address(sender)") < perform.find("self.drop_files(sender)")
        );
        let address = body("    fn drop_address(", "\n    }\n");
        assert!(address.contains("pane.page_link_dropped("), "{address}");
        assert!(
            !address.contains("paste")
                && !address.contains("upload")
                && !address.contains("write("),
            "{address}"
        );
        for signature in [
            "        fn dragging_entered(",
            "        fn dragging_updated(",
        ] {
            let moved = body(signature, "\n        }\n");
            assert!(
                moved.find("self.carried_over(sender)") < moved.find("self.dragged_over(sender)"),
                "{signature}"
            );
        }
        // A carry is the process's own: its source, and not the pasteboard's say-so.
        let over = body("    fn carried_over(", "\n    }\n");
        assert!(over.contains("crate::carry::taken(sender)?"), "{over}");
        assert!(over.contains("pane.takes_carry()") && over.contains("crate::carry::bytes_of("));
        // Taken by a terminal, through the gate and the one paste; not uploaded.
        let take = body("    fn take_carry(", "\n    }\n");
        assert!(take.contains("pane.takes_carry()"), "{take}");
        assert!(take.contains("crate::carry::bytes_of(carry)"), "{take}");
        assert!(
            take.find("pane.hold_input(false)") < take.find("session.paste(bytes)"),
            "{take}"
        );
        // The pane that took the drop has the keyboard after it, whether it typed the paths or
        // copied the files: the drag kept it in the pane it began in.
        assert!(
            take.find("session.paste(bytes)") < take.rfind("pane.focus()")
                && take.matches("pane.focus()").count() == 2,
            "{take}"
        );
        assert!(
            !take.contains("upload") && !take.contains("write("),
            "{take}"
        );
        // A file dropped from Finder goes through the same gate where it is pasted.
        let files = body("    fn drop_files(", "\n    }\n");
        let paste = &files[files.find("DropWay::Paste").expect("the paste arm")..];
        assert!(
            paste.find("hold_input(false)") < paste.find("session.paste("),
            "{paste}"
        );
    }

    /// The first connection's row reads its keys before the wait's gate, and the gate itself
    /// holds a paste or a drop while the row is up — the terminal under it is the holder, which
    /// waits for the row's answer.
    #[test]
    fn the_first_connections_row_reads_its_keys_before_the_waits_gate() {
        let none = NSEventModifierFlags::empty();
        assert_eq!(setup_key_of(none, Some("\r")), SetupKey::Enter);
        assert_eq!(setup_key_of(none, Some("\u{3}")), SetupKey::Enter);
        assert_eq!(setup_key_of(none, Some("\u{1b}")), SetupKey::Escape);
        assert_eq!(setup_key_of(none, Some("y")), SetupKey::Other);
        assert_eq!(setup_key_of(none, None), SetupKey::Other);
        // ⇧⎋ and ⌃⎋ are keys for a program.
        for held in [
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Option,
        ] {
            assert_eq!(setup_key_of(held, Some("\u{1b}")), SetupKey::Other);
        }
        let view = include_str!("view.rs");
        let view = &view[..view.find("#[cfg(test)]").unwrap_or(view.len())];
        let keys = view.find("pane.setup_key(").expect("the row's keys");
        assert!(
            keys < view
                .find("pane.hold_input(is_plain_enter")
                .expect("the wait's gate")
        );
        let pane = include_str!("pane.rs");
        let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
        let gate = &pane[pane.find("pub(crate) fn hold_input(").expect("the gate")..];
        assert!(gate.find("setup_holds_input()") < gate.find("on_wait("));
    }

    #[test]
    fn only_a_bare_return_is_the_waits_key() {
        let none = NSEventModifierFlags::empty();
        assert!(is_plain_enter(none, Some("\r")));
        assert!(is_plain_enter(none, Some("\u{3}")), "the numpad's Enter");
        // CapsLock, the numpad and Fn flags are not modifiers of the key.
        assert!(is_plain_enter(
            NSEventModifierFlags::CapsLock | NSEventModifierFlags::NumericPad,
            Some("\r")
        ));
        for held in [
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Command,
        ] {
            assert!(!is_plain_enter(held, Some("\r")), "{held:?}");
        }
        assert!(!is_plain_enter(none, Some("a")));
        assert!(!is_plain_enter(none, Some("\r\r")));
        assert!(!is_plain_enter(none, None));
    }

    /// The cell [`point_to_pointer`] puts a point in; the pixel has its own tests.
    fn point_to_cell(
        view_px: (f64, f64),
        metrics: CellMetrics,
        origin_px: f64,
        outside: OutOfGrid,
        scale: f64,
        cols: u16,
        rows: u16,
    ) -> Option<SelectionPoint> {
        point_to_pointer(view_px, metrics, origin_px, outside, scale, cols, rows)
            .map(|pointer| pointer.cell)
    }

    /// The scenes' grid measure; the padding is an **argument**, because two
    /// separate things are asked: the cell arithmetic (padding zero) and the padding itself.
    fn grid(gutter: u16) -> CellMetrics {
        CellMetrics::new(9, 18, 9, gutter, 1, 1.0).expect("non-zero cell")
    }

    #[test]
    fn a_click_on_the_docks_last_column_beside_the_track_is_the_docks() {
        // The always-up form narrows the grid, not the dock: a click on the
        // dock's last column — under where the track ends, beside the grid's
        // right edge — lands on that column, not clamped back to the grid's.
        let cell = grid(8);
        let reserve = bt_gpu::ScrollbarMode::Always.reserve_px(cell);
        let grid =
            crate::grid::split_into_grid(900.0, 600.0, cell, bt_gpu::DOCK_ROWS, reserve, 0.0);
        let top = crate::view::dock_input_top_px(600.0, cell, bt_gpu::DOCK_ROWS);
        let last = grid.dock_cols - 1;
        let x = f64::from(cell.side_left_px()) + (f64::from(last) + 0.25) * 9.0;
        let hit = crate::view::dock_point_to_cell(
            (x, top + 4.0),
            cell,
            top,
            crate::view::OutOfGrid::Reject,
            1.0,
            grid.dock_cols,
            1,
        )
        .expect("the dock's last column was rejected");
        assert_eq!(hit.col, last);
        assert!(hit.col >= grid.cols, "the column is not beyond the grid's");
        // With the grid's columns the same click is rejected: the reading
        // the dock must not use.
        assert!(
            point_to_cell(
                (x, top + 4.0),
                cell,
                top,
                crate::view::OutOfGrid::Reject,
                1.0,
                grid.cols,
                1,
            )
            .is_none()
        );
    }

    #[test]
    fn a_click_on_the_lowered_grids_bottom_row_is_the_grids() {
        // No band (a program reading the keyboard itself): the grid is drawn
        // the whole PTY share lower, so its bottom row sits where the dock's
        // input row was. The drawn frame's dock is a zero-row block below the
        // window (`Frame::dock_hit`), so the dock rejects the point and the
        // grid takes it — the bottom row, not a phantom dock row.
        let metrics = grid(8);
        let rows: u16 = 10;
        let share = f64::from(bt_gpu::dock_px(bt_gpu::DOCK_ROWS, metrics));
        let height = f64::from(rows) * 18.0 + share;
        let click = (40.0, height - 9.0);
        let dock_top = height + f64::from(metrics.gutter_px());
        assert_eq!(
            dock_point_to_cell(click, metrics, dock_top, OutOfGrid::Reject, 1.0, 40, 0),
            None,
            "a zero-row dock takes no point"
        );
        let cell = point_to_cell(click, metrics, share, OutOfGrid::Reject, 1.0, 40, rows)
            .expect("the grid takes it");
        assert_eq!(cell.row, rows - 1);
    }

    #[test]
    fn the_button_rect_and_the_pointer_column_read_one_geometry() {
        // The button's hand cursor (cursor rect) and the click/hover's column
        // must read the same band and the same pitch: were they to diverge the
        // hand would appear beside the button. Two dock shapes: with an input
        // line (a gap between lines) and a remote session (input line zero).
        let metrics = CellMetrics::new(16, 33, 13, 8, 2, 1.0).expect("cell");
        for (top, rows) in [(500.0_f32, 2_u16), (620.0, 0)] {
            let (start, end) = (40_u16, 52_u16);
            let (x, y, width, height) = context_span_px(metrics, top, rows, None, start, end);
            assert_eq!(height, f64::from(metrics.cell_px().1));
            let at = |px: f64, py: f64| context_col_at(metrics, top, rows, None, (px, py));
            let mid = y + height / 2.0;
            assert_eq!(
                at(x + 0.01, mid),
                Some(start),
                "left edge is the first column"
            );
            assert_eq!(
                at(x + width - 0.01, mid),
                Some(end - 1),
                "inside the right edge is the last column"
            );
            assert_eq!(
                at(x + width, mid),
                Some(end),
                "right edge is outside the range"
            );
            assert_eq!(at(x + 0.01, y), Some(start), "the band's top is inside");
            assert_eq!(at(x + 0.01, y - 0.01), None, "above the band is outside");
            assert_eq!(at(x + 0.01, y + height), None, "below the band is outside");
            assert_eq!(
                at(f64::from(metrics.side_left_px()) - 0.01, mid),
                None,
                "left padding is outside"
            );
        }
    }

    #[test]
    fn the_trailing_zones_rectangle_and_columns_follow_the_strips_leftover() {
        // A window whose strip leaves 5 px over: the zone (columns 40..52 here)
        // is drawn that much further right, and the hand cursor's rectangle,
        // the popover's anchor and the click's column all move with it. The
        // lead does not. Pixel -> column and column -> pixel are the one
        // function pair the drawing positions by.
        let metrics = CellMetrics::new(16, 33, 13, 8, 2, 1.0).expect("cell");
        let side = f64::from(metrics.side_left_px());
        let trailing = ContextTrailing::new(Some(40), 5);
        for (top, rows) in [(500.0_f32, 2_u16), (620.0, 0)] {
            let (x, y, width, height) = context_span_px(metrics, top, rows, trailing, 40, 52);
            assert_eq!(x, side + 40.0 * 13.0 + 5.0, "the zone moved");
            assert_eq!(width, 12.0 * 13.0, "and kept its width");
            let mid = y + height / 2.0;
            let at = |px: f64| context_col_at(metrics, top, rows, trailing, (px, mid));
            assert_eq!(at(x + 0.01), Some(40), "left edge is the first column");
            assert_eq!(at(x + width - 0.01), Some(51), "inside the right edge");
            assert_eq!(at(x + width), Some(52), "the right edge is outside");
            // Every column of the zone: the middle of the rectangle's cells.
            for col in 40..52_u16 {
                let (cx, _, cw, _) = context_span_px(metrics, top, rows, trailing, col, col + 1);
                assert_eq!(at(cx + cw / 2.0), Some(col), "column {col}");
            }
            // The lead is where the grid has it; the leftover's pixels belong
            // to the column before the zone, which no control occupies.
            let (lead, _, _, _) = context_span_px(metrics, top, rows, trailing, 3, 8);
            assert_eq!(lead, side + 3.0 * 13.0);
            assert_eq!(at(lead + 0.5), Some(3));
            assert_eq!(at(side + 40.0 * 13.0 + 2.0), Some(39));
        }
    }

    #[test]
    fn the_ports_and_the_pointer_meet_at_the_right_margin_at_every_width() {
        // The whole chain on real numbers: the grid's strip, the dock's plan
        // for its budget, the rectangle the mouse derives and the column it
        // maps back. The zone's right edge is the window's width minus the
        // right margin whatever remainder the strip leaves, and a press in the
        // middle of the ports finds them - on a dock with an input row and on
        // a remote one (the context row alone).
        let metrics = CellMetrics::new(16, 33, 13, 8, 2, 1.0)
            .expect("cell")
            .with_corners(20.5, 20.5);
        let right = f64::from(metrics.side_right_px());
        let context = bt_core::DockContext {
            cwd: "/Users/me/web".to_owned(),
            branch: "main".to_owned(),
            ports: [3000, 6006]
                .map(|port| bt_core::FooterPort { port, open: true })
                .to_vec(),
            ..bt_core::DockContext::default()
        };
        let mut leftovers = Vec::new();
        for width in [900.0, 901.0, 905.0, 910.0, 923.0, 1100.0, 1111.0] {
            let grid =
                crate::grid::split_into_grid(width, 600.0, metrics, bt_gpu::DOCK_ROWS, 0.0, 0.0);
            let budget = grid.context.cols;
            leftovers.push(grid.context.offset_px);
            let trailing = ContextTrailing::new(
                bt_core::footer_trailing(&context, budget),
                grid.context.offset_px,
            );
            let (start, end) =
                bt_core::footer_span(&context, budget, bt_core::FooterControl::Ports)
                    .expect("the ports are drawn");
            assert_eq!(end, budget, "the zone ends at the budget");
            for (top, rows) in [(500.0_f32, 2_u16), (620.0, 0)] {
                let (x, y, w, h) = context_span_px(metrics, top, rows, trailing, start, end);
                assert_eq!(x + w, width - right, "{width}: the zone's right edge");
                let mid = y + h / 2.0;
                let col = context_col_at(metrics, top, rows, trailing, (x + w / 2.0, mid))
                    .expect("on the row");
                assert_eq!(
                    bt_core::footer_hit(&context, budget, col).map(|hit| hit.control),
                    Some(bt_core::FooterControl::Ports),
                    "{width}: the middle of the ports finds the ports"
                );
                // The press just left of the zone is the path's, not the ports'.
                let before = context_col_at(metrics, top, rows, trailing, (x - 1.0, mid));
                assert!(
                    before.is_none_or(|col| bt_core::footer_hit(&context, budget, col).is_none()),
                    "{width}: beside the ports"
                );
            }
        }
        assert!(
            leftovers.contains(&0) && leftovers.iter().any(|&px| px > 0),
            "widths with and without a leftover: {leftovers:?}"
        );
    }

    #[test]
    fn a_round_corner_moves_the_pointer_mapping_with_the_drawing() {
        // The margin beside a 20.5 pt corner is 13 px, not the 8 px gutter:
        // the cell drawn at column c starts at 13 + 16·c, so a press, the
        // dock's context column, its button rectangle and the search panel's
        // covered columns all start there.
        let metrics = CellMetrics::new(16, 33, 13, 8, 2, 1.0)
            .expect("cell")
            .with_corners(20.5, 0.0);
        let side = f64::from(metrics.side_left_px());
        assert_eq!(side, 13.0);

        let press = |x: f64| point_to_cell((x, 5.0), metrics, 0.0, OutOfGrid::Reject, 1.0, 40, 1);
        assert_eq!(press(10.0), None, "between the gutter and the margin");
        assert_eq!(
            press(side + 3.0 * 16.0 + 8.0).map(|point| point.col),
            Some(3)
        );

        let (x, y, width, height) = context_span_px(metrics, 500.0, 2, None, 40, 52);
        assert_eq!(x, side + 40.0 * 13.0);
        let mid = y + height / 2.0;
        let at = |px: f64| context_col_at(metrics, 500.0, 2, None, (px, mid));
        assert_eq!(at(x + 0.01), Some(40));
        assert_eq!(at(x + width - 0.01), Some(51));
        assert_eq!(at(f64::from(metrics.gutter_px()) + 0.5), None);

        let cover = cover_of(40.0, side + 16.0 * 3.5, 0.0, metrics);
        assert_eq!(cover.from_col, 3);
    }

    #[test]
    fn the_search_panel_covers_whole_rows_and_the_columns_under_it() {
        // 9×18 cell, 4 px padding. The panel's bottom is 40 px: rows 0 and 1
        // (0…36) and half of row 2 are covered, the first fully visible row is 3.
        let cover = cover_of(40.0, 4.0 + 9.0 * 30.5, 0.0, grid(4));
        assert_eq!(
            cover,
            SearchCover {
                first_row: 3,
                from_col: 30
            }
        );
        // A panel ending at a row boundary does not cover that row.
        assert_eq!(cover_of(36.0, 4.0, 0.0, grid(4)).first_row, 2);
        // The origin is below (bottom-stuck content): the panel does not touch
        // the grid at all, the band's rows are in the open - negative.
        assert_eq!(cover_of(40.0, 4.0, 76.0, grid(4)).first_row, -2);
        // The left edge inside the padding is clamped to column 0.
        assert_eq!(cover_of(40.0, 0.0, 0.0, grid(4)).from_col, 0);
    }

    /// The tests' common scene: 100×33 grid, 9×18 cell, @2x.
    /// The view is 450×297 points.
    ///
    /// **The left padding is zero in this scene** and that is deliberate: what
    /// the tests below ask is the arithmetic of the cell and its half, and
    /// shifting the expected x values by the padding would make their
    /// rationales unreadable. The padding's own test is `the_gutter_shifts_the_grid_origin`.
    fn scene_point(view_px: (f64, f64)) -> Option<SelectionPoint> {
        point_to_cell(view_px, grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33)
    }

    /// The scene's cell and half are read separately: let the cell tests look
    /// at the cell, the half tests at the half.
    fn scene(view_px: (f64, f64)) -> Option<(u16, u16)> {
        scene_point(view_px).map(|point| (point.col, point.row))
    }

    fn scene_half(view_px: (f64, f64)) -> Option<CellHalf> {
        scene_point(view_px).map(|point| point.half)
    }

    #[test]
    fn view_origin_maps_to_top_left_cell() {
        // The view is `isFlipped`: the top-left corner is cell (0,0). Had y come
        // from the bottom it would have landed on row 32.
        assert_eq!(scene((0.0, 0.0)), Some((0, 0)));
    }

    #[test]
    fn cell_middle_stays_in_same_cell() {
        // The middle of a cell gives the same cell - floor rounding, not edge
        // rounding. The cell is 4.5×9 points in the view; the middle of cell
        // (2,1) is x = 2.5, y = 1.5 cells.
        assert_eq!(scene((2.5 * 4.5, 1.5 * 9.0)), Some((2, 1)));
        // The cell and the half come out of the **same** translation, they are not asked separately.
        assert_eq!(
            scene_point((11.0, 13.5)),
            Some(SelectionPoint {
                col: 2,
                row: 1,
                half: CellHalf::Left,
            })
        );
    }

    #[test]
    fn halves_split_the_cell_at_its_middle() {
        // Cell (2,1) is x ∈ [9.0, 13.5), y ∈ [9.0, 18.0) points in the view;
        // its half is cell_w/2 = 4.5 pixels in physical x, i.e. 2.25 points in
        // the view. Left half 9.0-11.25, right half 11.25-13.5.
        assert_eq!(scene_half((9.0, 9.0)), Some(CellHalf::Left));
        assert_eq!(scene_half((11.0, 9.0)), Some(CellHalf::Left));
        assert_eq!(scene_half((11.5, 9.0)), Some(CellHalf::Right));
        assert_eq!(scene_half((13.4, 9.0)), Some(CellHalf::Right));
        // The half does not shift the cell: all four are in cell (2,1).
        for x in [9.0, 11.0, 11.5, 13.4] {
            assert_eq!(scene((x, 9.0)), Some((2, 1)), "x = {x}");
        }
    }

    #[test]
    fn the_exact_middle_belongs_to_the_right_half() {
        // The midpoint is a **written** decision: the halves partition as
        // `[0, w/2)` and `[w/2, w)`, so the exact boundary falls in the right
        // half (9.0 + 2.25 = 11.25 points in the view); a tick to its left is
        // still the left half. The right half leaves the cell outside at the
        // start end and inside at the end end.
        assert_eq!(scene_half((11.25, 9.0)), Some(CellHalf::Right));
        assert_eq!(scene_half((11.25 - 0.25, 9.0)), Some(CellHalf::Left));
    }

    #[test]
    fn reject_keeps_the_report_inside_the_grid() {
        // The scene is 100×33 cells, 9×18 pixels @2x → the view is 450×297 points.
        // `Clamp` sticks what is beyond the edge (the selection's rule),
        // `Reject` rejects it (the rule of the event that **starts** a report):
        // a coordinate coming from the title bar, the left padding or the dock
        // band would report the grid's edge cell to the application and the
        // pointer is not there.
        let reject =
            |view_px| point_to_cell(view_px, grid(0), 0.0, OutOfGrid::Reject, 2.0, 100, 33);
        // Inside: both gates give the same cell.
        assert_eq!(reject((5.0, 9.0)), scene_point((5.0, 9.0)));
        // The last cell's interior is still valid (449.5 points < 450).
        assert!(reject((449.0, 296.0)).is_some());
        // On the top (the title bar side) and left (padding) rejection; `Clamp` sticks.
        assert_eq!(reject((5.0, -1.0)), None);
        assert_eq!(reject((-1.0, 9.0)), None);
        assert_eq!(scene((5.0, -1.0)), Some((1, 0)));
        assert_eq!(scene((-1.0, 9.0)), Some((0, 1)));
        // At the bottom (the dock band) and right rejection; `Clamp` sticks to the last row/column.
        assert_eq!(reject((5.0, 297.0)), None);
        assert_eq!(reject((450.0, 9.0)), None);
        assert_eq!(scene((5.0, 297.0)), Some((1, 32)));
        assert_eq!(scene((450.0, 9.0)), Some((99, 1)));
    }

    #[test]
    fn reject_measures_from_the_origin_like_clamp_does() {
        // The offset pushes the grid down: the blank left above is **outside**
        // the grid, so the event that starts a report is rejected there too. The
        // gate reads the offset from the same place as `Clamp` (`origin_px`),
        // otherwise in a bottom-stuck window the whole upper half would count as valid.
        let origin_px = 100.0;
        let at =
            |view_px, outside| point_to_cell(view_px, grid(0), origin_px, outside, 2.0, 100, 33);
        // 49 points × 2 = 98 pixels < 100: above the origin.
        assert_eq!(at((5.0, 49.0), OutOfGrid::Reject), None);
        // Without fill `Clamp` keeps sticking that area to row 0.
        assert_eq!(at((5.0, 49.0), OutOfGrid::CLAMP).map(|p| p.row), Some(0));
        // Right below the origin is valid.
        assert_eq!(at((51.0, 51.0), OutOfGrid::Reject).map(|p| p.row), Some(0));
    }

    #[test]
    fn dragging_left_of_the_grid_clamps_to_the_left_half() {
        // An x left of the grid sticks to the **left** half of cell 0: `as u16`
        // saturates, `%` keeps the dividend's sign (negative remainder < w/2).
        // Had the remainder been turned positive (`rem_euclid`) it would land in
        // the right half and a drag starting at the left edge would leave cell 0
        // outside - the first letter would come out missing when the user
        // wanted to select from the line start.
        //
        // The point is **chosen**: -1 point in the view, -2 pixels @2x; `-2 % 9
        // = -2` (left), `(-2).rem_euclid(9) = 7` (right). The two rules diverge
        // on every `[-(k+½)w, -kw)` interval and give the same half in the
        // rest - -3 points (-6 pixels, remainder 3) falls to the left half in
        // both and would stop this test being a guard.
        assert_eq!(scene((-1.0, 9.0)), Some((0, 1)));
        assert_eq!(scene_half((-1.0, 9.0)), Some(CellHalf::Left));
    }

    #[test]
    fn points_past_the_grid_stick_to_its_edge() {
        // The right and bottom beyond-the-edge is **not swallowed**, it sticks
        // to the last column/row. Since the half now decides the selection,
        // swallowing produced a loss: if the window width is not an exact
        // multiple of the cell an unused strip remains at the grid's right
        // (`split_into_grid` rounds the column count down) and when the mouse
        // dragged toward the line end passed onto it the event would drop and the
        // selection would stay at the last event in the grid. If that event was
        // in the left half of the last column the last letter would be missing
        // from the copy. A point overflowing to the right is the **right** half
        // of the last column: it includes the cell.
        let last = |col, row| {
            Some(SelectionPoint {
                col,
                row,
                half: CellHalf::Right,
            })
        };
        assert_eq!(scene_point((900.0, 100.0)), last(99, 11));
        // The window can be larger than the grid (margin): the view is 500×400
        // but the grid 450×297.
        assert_eq!(scene_point((470.0, 100.0)), last(99, 11));
        // A bottom overflow only clips the row; the column and half come from x.
        assert_eq!(scene((100.0, 600.0)), Some((22, 32)));
        assert_eq!(scene((100.0, 350.0)), Some((22, 32)));
    }

    /// The scene's pointer: cell, half and pixel.
    fn scene_pointer(view_px: (f64, f64)) -> Option<Pointer> {
        point_to_pointer(view_px, grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33)
    }

    #[test]
    fn the_pixel_is_the_floor_of_the_physical_point_the_cell_comes_from() {
        // Cell (4, 2) at 9 × 18: its centre is the physical point (40.5, 45),
        // the view point (20.25, 22.5) at @2x.
        let pointer = scene_pointer((20.25, 22.5)).expect("inside");
        assert_eq!((pointer.cell.col, pointer.cell.row), (4, 2));
        assert_eq!(pointer.px, Some((40, 45)));
        // A click in the middle of any cell reports `(c·w + w/2, r·h + h/2)`
        // (integer halves), and the pixel divided by the cell size is the
        // cell: the two units say the same place.
        for (col, row) in [(0u16, 0u16), (1, 1), (37, 12), (99, 32)] {
            let view = (
                (f64::from(col) * 9.0 + 4.5) / 2.0,
                (f64::from(row) * 18.0 + 9.0) / 2.0,
            );
            let pointer = scene_pointer(view).expect("inside");
            let (x, y) = pointer.px.expect("a pixel");
            assert_eq!((x, y), (col * 9 + 4, row * 18 + 9));
            assert_eq!((x / 9, y / 18), (pointer.cell.col, pointer.cell.row));
        }
    }

    #[test]
    fn the_pixel_sticks_to_the_grids_edge_as_the_cell_does() {
        // Left and above: a negative saturates to 0. Right and below: the
        // grid's last pixel, 100 × 9 = 900 across and 33 × 18 = 594 down.
        assert_eq!(
            scene_pointer((-10.0, -10.0)).expect("sticks").px,
            Some((0, 0))
        );
        let far = scene_pointer((5000.0, 5000.0)).expect("sticks");
        assert_eq!(far.px, Some((899, 593)));
        assert_eq!((far.cell.col, far.cell.row), (99, 32));
    }

    #[test]
    fn the_pixel_counts_from_the_grids_left_edge_not_the_views() {
        // 8 physical pixels of padding at @2x: the view point x = 4.0 is the
        // grid's first pixel, 8.5 is physical 17 - 8 = 9, the next cell's first.
        let at = |x: f64| point_to_pointer((x, 9.0), grid(8), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33);
        assert_eq!(at(4.0).expect("inside").px.map(|px| px.0), Some(0));
        assert_eq!(at(8.5).expect("inside").px.map(|px| px.0), Some(9));
        assert_eq!(
            at(0.0).expect("inside").px.map(|px| px.0),
            Some(0),
            "the padding"
        );
    }

    #[test]
    fn the_gutter_shifts_the_grid_origin() {
        // The scene: 9×18 cell, @2x, **8 physical pixels** of padding. In the
        // view the padding is 4 points, the cell 4.5 points.
        let at = |x: f64| point_to_cell((x, 9.0), grid(8), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33);
        let cell = |point: Option<SelectionPoint>| point.map(|p| (p.col, p.half));

        // The **inside** of the padding is clamped to the first column and
        // stays in the left half: the selection does not start in the padding.
        // There is no separate clamping arm - after the subtraction x is
        // negative and `as u16` saturates it to zero, and `%` writes the
        // negative remainder to the left half (the same path as a point left of the grid).
        assert_eq!(
            cell(at(0.0)),
            Some((0, CellHalf::Left)),
            "padding's left end"
        );
        assert_eq!(cell(at(2.0)), Some((0, CellHalf::Left)), "padding's middle");

        // A point left of the padding sticks to the same place: a drag starting
        // at the grid's left must include the first letter in the selection.
        assert_eq!(
            cell(at(-1.0)),
            Some((0, CellHalf::Left)),
            "left of the padding"
        );

        // Where the padding ends is the **start** of column 0: clicking the
        // text's first character gives the first column.
        assert_eq!(cell(at(4.0)), Some((0, CellHalf::Left)), "padding's end");
        assert_eq!(cell(at(8.5)), Some((1, CellHalf::Left)), "one cell later");

        // **Two points that see the shift.** Since the padding is narrower than
        // a cell width most x values fall in the same column with or without
        // the padding and only the half changes; these are the places where the
        // column really moves. The paddingless scene asks the same question and
        // gives a different answer - that is what makes the test discriminating,
        // otherwise it would pass even if the padding were never applied.
        assert_eq!(cell(at(5.0)), Some((0, CellHalf::Left)), "with padding");
        assert_eq!(
            point_to_cell((5.0, 9.0), grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33)
                .map(|p| (p.col, p.half)),
            Some((1, CellHalf::Left)),
            "without padding the same point is the next column"
        );

        // Right edge: since the padding pushes the columns right, the grid's
        // right end finishes later by the padding too. In the paddingless scene
        // the same point **overflows** the grid and is clamped to the last
        // column's right half; in the padded scene it is still inside column 99.
        // This is also the proof that the padding comes from the same source as
        // the `cols` computation: had they diverged the last column would
        // either end early or overflow.
        assert_eq!(
            cell(at(451.5)),
            Some((99, CellHalf::Left)),
            "padded right end"
        );
        assert_eq!(
            point_to_cell((451.5, 9.0), grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33)
                .map(|p| (p.col, p.half)),
            Some((99, CellHalf::Right)),
            "without padding the same point overflows the grid"
        );
    }

    /// The scene's measure above the origin: 9×18 cell, @2x, **180 physical
    /// pixels** of origin - i.e. a ten-row area, then the content. In the view
    /// the origin is 90 points, the cell 9 points.
    ///
    /// Two tests ask the same scene with two `fill`s: at zero the area is
    /// **blank** and the click is clamped, above zero the area has
    /// **scrollback** and the click is rejected.
    const ORIGIN_PX: f64 = 180.0;

    #[test]
    fn the_origin_shifts_the_grid_down_and_the_blank_area_clamps() {
        // The padding's vertical twin and **the real home of the `u16` trap**:
        // with bottom-sticking the blank area is at the top, so on a click on
        // the window's upper half the difference goes negative. Done in `u16` it
        // would overflow and that click would select the last row - the drag's
        // start would leap to the screen's bottom. In `f64` it stays negative
        // and `as u16` saturates it to zero.
        let at =
            |y: f64| point_to_cell((0.0, y), grid(0), ORIGIN_PX, OutOfGrid::CLAMP, 2.0, 100, 33);
        let row = |point: Option<SelectionPoint>| point.map(|p| p.row);

        // The whole blank area sticks to row 0: the top edge, its middle and one
        // before where the origin ends. There is no separate clamping arm - and
        // the clamping **cannot be removed**: without fill that area is really
        // blank and a drag starting from above must include the first row in the selection.
        assert_eq!(row(at(0.0)), Some(0), "top edge");
        assert_eq!(row(at(45.0)), Some(0), "middle of the blank area");
        assert_eq!(row(at(89.0)), Some(0), "one before the content");

        // Where the origin ends is the **start** of row 0: clicking the
        // content's first row gives the first row, the next cell the next row.
        assert_eq!(row(at(90.0)), Some(0), "start of the content");
        assert_eq!(row(at(99.0)), Some(1), "one row later");

        // **The point that sees the shift:** the origin-less scene asks the same
        // question and gives a different answer. Without this line the test
        // would pass even if the origin were never applied - the very
        // distinction of the padding's own test.
        assert_eq!(
            row(point_to_cell(
                (0.0, 99.0),
                grid(0),
                0.0,
                OutOfGrid::CLAMP,
                2.0,
                100,
                33
            )),
            Some(11),
            "without the origin the same point is eleven rows lower"
        );

        // A bottom overflow is still clamped to the last row: the origin does
        // not change the bottom edge's rule, it only pushes the start.
        assert_eq!(row(at(600.0)), Some(32), "bottom overflow");

        // **The middle of a slide is a legitimate origin too**: the mouse
        // reads the drawn value and that value does not stop at a row boundary
        // during the slide. Here half a cell (9 physical pixels) is added: the
        // content's first row is now half a cell lower and the old boundary
        // falls one row up. The function has no whole-row assumption - had it
        // had one the symptom would be "a click is a row off while sliding".
        let mid = |y: f64| {
            point_to_cell(
                (0.0, y),
                grid(0),
                ORIGIN_PX + 9.0,
                OutOfGrid::CLAMP,
                2.0,
                100,
                33,
            )
        };
        assert_eq!(
            row(mid(99.0)),
            Some(0),
            "the content's first row in the middle of a slide"
        );
        assert_eq!(row(mid(103.5)), Some(1), "half a cell later, one row down");
    }

    #[test]
    fn a_click_over_the_filled_area_is_rejected_instead_of_clamped() {
        // When the fill arrives the area above the origin is **not blank**: the
        // user sees text there. Had the clamping continued the anchor would
        // land not on the row the eye sees but on the content's top and the
        // highlight would appear somewhere else entirely - what the selection
        // contract ("what the eye sees and what the pasteboard gives do not
        // diverge") forbids by name. Since the filled rows are **not
        // selectable** (they cannot be represented without opening the row
        // numbers to negative) the only right answer is to reject.
        let at = |y: f64| {
            point_to_cell(
                (0.0, y),
                grid(0),
                ORIGIN_PX,
                OutOfGrid::Clamp {
                    fill_rows: 10,
                    edge_px: 0.0,
                },
                2.0,
                100,
                33,
            )
        };
        let row = |point: Option<SelectionPoint>| point.map(|p| p.row);

        // The **same three points** at which the blank area was clamped, this
        // time `None`: the only input separating the two tests is `fill`.
        assert_eq!(at(0.0), None, "top edge");
        assert_eq!(at(45.0), None, "middle of the band");
        assert_eq!(at(89.0), None, "one before the content");

        // The drag stops exactly here: both call sites (`mouseDragged:` and
        // `follow_pointer`) enter with `if let Some`, so on an event that comes
        // as `None` the selection's end stays at its **last valid cell**.

        // The content itself passes untouched - the rejection only for above the origin.
        assert_eq!(row(at(90.0)), Some(0), "start of the content");
        assert_eq!(row(at(99.0)), Some(1), "one row later");
        assert_eq!(
            row(at(600.0)),
            Some(32),
            "bottom overflow is still the last row"
        );

        // **Even if the band does not cover the whole gap** the rejection is for
        // all of above the origin: `fill = min(gap, fresh rows)` and a gap may
        // still remain above. Separating the two regions would need the mouse to
        // turn `fill` into pixels too; the rejection's direction is safe, the
        // clamping's is not.
        let thin = |y: f64| {
            point_to_cell(
                (0.0, y),
                grid(0),
                ORIGIN_PX,
                OutOfGrid::Clamp {
                    fill_rows: 1,
                    edge_px: 0.0,
                },
                2.0,
                100,
                33,
            )
        };
        assert_eq!(thin(0.0), None, "the gap left above the band");
        assert_eq!(thin(89.0), None, "inside the band");
    }

    /// The fade at the top is the window's edge, not the band (`Clamp`'s
    /// `edge_px`): the twin of the test above with a fade. The scene: 9×18
    /// cell, @2x, a 20 px fade and the origin 92 px down — a full window at
    /// rest has its origin right under the fade; this one has a band row of
    /// history between the fade and the grid (a lowered grid, a fraction's top
    /// row), so the three regions can be told apart. In the view the fade is
    /// 10 points and the origin 46.
    #[test]
    fn the_top_fade_is_the_edge_and_the_band_under_it_is_refused() {
        const EDGE_PX: f64 = 20.0;
        let clamp = |fill_rows: u16, edge_px: f64| OutOfGrid::Clamp { fill_rows, edge_px };
        let at = |y: f64, outside: OutOfGrid| {
            point_to_cell((0.0, y), grid(0), 92.0, outside, 2.0, 100, 33).map(|p| p.row)
        };
        // **In the fade, row 0**: its top, its middle, its last point — and
        // above the window, where a drag past the top runs on.
        for y in [0.0, 5.0, 9.5, -40.0] {
            assert_eq!(at(y, clamp(4, EDGE_PX)), Some(0), "y = {y}: the fade");
        }
        // **Under the fade, the band row: refused**, as it is with no fade.
        for y in [10.0, 30.0, 45.5] {
            assert_eq!(at(y, clamp(4, EDGE_PX)), None, "y = {y}: the band");
        }
        // The grid itself is untouched.
        assert_eq!(at(46.0, clamp(4, EDGE_PX)), Some(0), "the grid's top row");
        assert_eq!(at(55.0, clamp(4, EDGE_PX)), Some(1), "one row lower");
        // **With no fade the rule is the one above, to the point**: the band
        // and the area above the window are refused.
        for y in [0.0, 5.0, -40.0, 30.0] {
            assert_eq!(at(y, clamp(4, 0.0)), None, "y = {y}: no fade");
        }
        // With no band the fade has nothing to change: everything above the
        // origin is blank and clamps.
        for y in [0.0, 30.0, -40.0] {
            assert_eq!(at(y, clamp(0, EDGE_PX)), Some(0), "y = {y}: no band");
        }
        // **A tall dock band lifts the grid into the fade** (a negative
        // origin): the row under the pointer there is a real grid row and
        // keeps its number — the fade clamps only what is above the origin.
        let lifted = |y: f64| {
            point_to_cell((0.0, y), grid(0), -16.0, clamp(4, EDGE_PX), 2.0, 100, 33).map(|p| p.row)
        };
        assert_eq!(lifted(0.0), Some(0), "the grid's row 0, partly clipped");
        assert_eq!(lifted(9.0), Some(1), "row 1 in the fade keeps its row");
        assert_eq!(lifted(-40.0), Some(0), "above the window");
    }

    /// **The full grid is a band higher up**: when the dock grows to
    /// three input rows the drawn origin goes negative (two rows, `-36` px) and
    /// the grid's top is outside the window. The first visible pixel is row 2
    /// and a click must select that - a mapping that ignored the origin would
    /// select row 0, i.e. a row that is not on screen. @1x, paddingless.
    #[test]
    fn a_negative_origin_maps_the_clipped_grid_to_the_visible_row() {
        let press = |y: f64| {
            point_to_cell((20.0, y), grid(0), -36.0, OutOfGrid::Reject, 1.0, 40, 29)
                .map(|point| point.row)
        };
        assert_eq!(press(0.0), Some(2));
        assert_eq!(press(17.0), Some(2));
        assert_eq!(press(18.0), Some(3));
        // The grid's last row is also two rows up: row 28 is 468..486.
        assert_eq!(press(470.0), Some(28));
    }

    /// The dock's input line is where `bt-gpu` draws it: below the bottom-stuck
    /// band's top by the breathing padding. A press yields a point only in that
    /// row - the hairline, the padding and the context line are rejected - while
    /// a drag is clamped into the row. @1x, 9×18 cell, padding 7: the band is
    /// `2·18 + 2·7 + 14 = 64` px, so in a 400 px view the input line is 343..361.
    #[test]
    fn the_dock_input_row_is_where_the_dock_draws_it() {
        let metrics = grid(7);
        let top = dock_input_top_px(400.0, metrics, 2);
        assert_eq!(top, 343.0);
        let press =
            |x: f64, y: f64| point_to_cell((x, y), metrics, top, OutOfGrid::Reject, 1.0, 40, 1);
        // Inside the row: the column by the grid's arithmetic (the left padding is subtracted).
        let point = press(7.0 + 3.0 * 9.0 + 6.0, 350.0).expect("no point on the line");
        assert_eq!((point.col, point.row, point.half), (3, 0, CellHalf::Right));
        // The band's padding, the context line and the grid's area are nothing.
        for y in [337.0, 342.0, 362.0, 390.0, 100.0] {
            assert_eq!(press(20.0, y), None, "y = {y}");
        }
        // The drag is clamped into the row.
        let drag = point_to_cell((1000.0, 390.0), metrics, top, OutOfGrid::CLAMP, 1.0, 40, 1)
            .expect("no clamp");
        assert_eq!((drag.col, drag.row, drag.half), (39, 0, CellHalf::Right));
    }

    #[test]
    fn empty_grid_has_no_cell() {
        // A minimised window can give zero columns/rows: there is no last cell to stick to.
        assert_eq!(
            point_to_cell((1.0, 1.0), grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 0, 33),
            None
        );
        assert_eq!(
            point_to_cell((1.0, 1.0), grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 0),
            None
        );
    }

    #[test]
    fn command_keys_never_reach_the_terminal() {
        let extras = [
            NSEventModifierFlags::empty(),
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Function,
            NSEventModifierFlags::CapsLock,
        ];
        // A Command letter with no counterpart in the menu (Cmd-T) does not
        // type "t" into the shell; whatever modifier is beside it. The list is
        // **closed**: the criterion became "is it in the allow list", not "is it
        // Command", and an open rule would one day let this key through too.
        for extra in extras {
            assert!(
                !reaches_terminal(NSEventModifierFlags::Command | extra, Some("t")),
                "Command + {extra:?}"
            );
        }
        // A pure modifier key: there is no `characters` and no key whose
        // identity could be asked - swallowed.
        assert!(!reaches_terminal(NSEventModifierFlags::Command, None));
        // **The exceptions**: ⌘⌫ (`\x15`), ⌘← (`\x01`) and ⌘→ (`\x05`); their
        // bytes are in `encode_key`. The modifier beside them is not asked -
        // with CapsLock on it must still delete the line, and ⌘⇧← must go to the line start too.
        for allowed in [BACKSPACE, ARROW_LEFT, ARROW_RIGHT] {
            for extra in extras {
                assert!(
                    reaches_terminal(
                        NSEventModifierFlags::Command | extra,
                        Some(&allowed.to_string())
                    ),
                    "Command + {allowed:?} + {extra:?}"
                );
            }
            // A single-character match: a multi-character `characters` that
            // starts with a key in the list does not enter the list.
            assert!(
                !reaches_terminal(NSEventModifierFlags::Command, Some(&format!("{allowed}x"))),
                "{allowed:?} + x"
            );
        }
        // The list is **closed**: ⌘↑/⌘↓, whose direction is the same, are not in the list, swallowed.
        for swallowed in ['\u{f700}', '\u{f701}'] {
            assert!(
                !reaches_terminal(NSEventModifierFlags::Command, Some(&swallowed.to_string())),
                "{swallowed:?}"
            );
        }
        // A key without Command is the terminal's: a Control letter is a byte,
        // an Option navigation key a Meta sequence, an Option letter a character.
        for flags in extras {
            assert!(reaches_terminal(flags, Some("t")), "{flags:?}");
        }
    }

    #[test]
    fn a_key_that_commits_a_syllable_and_names_a_command_still_goes_out() {
        // Korean 2-Set, "한" pending, Return: the stack commits the syllable
        // with `insertText:` (consumed) **and** names `insertNewline:` for the
        // same event (commanded). The text has already gone out inside
        // `interpretKeyEvents:`; the key must follow it through `encode_key`,
        // or the line is not submitted and a second Return is needed. The
        // arrows and Tab mid-syllable are the same shape, and so is a dead
        // key followed by Return (`insertText:"´"` + `insertNewline:`).
        assert!(!stack_kept_the_key(true, "한", true));
        assert!(!stack_kept_the_key(true, "´", true));
        // A letter, a completed dead key and Japanese/Chinese Return during
        // conversion (the IME commits and names no command): the stack kept
        // the key, nothing else goes out.
        assert!(stack_kept_the_key(true, "a", false));
        // A composition step (`setMarkedText:`, nothing committed), alone or
        // with a command named beside it: kept, so an Esc or an arrow that
        // only changed the marked text does not also reach the program.
        assert!(stack_kept_the_key(true, "", false));
        assert!(stack_kept_the_key(true, "", true));
        // A command alone (Return, an arrow, Option+arrow with nothing
        // pending): the key's bytes come from `encode_key`, as they always did.
        assert!(!stack_kept_the_key(false, "", true));
        // The stack never answered (an unrecognised text type, a pure
        // modifier): it falls to `encode_key` too.
        assert!(!stack_kept_the_key(false, "", false));
    }

    #[test]
    fn a_key_after_a_commit_sends_only_its_own_part_of_characters() {
        // ABC, Option+e then Return/Esc/Tab (measured in code review with an
        // `NSTextInputClient` probe): `insertText:"´"` + a command, and
        // `characters` repeats the accent in front of the key. Only the key
        // goes on - whole, the shell would receive `´´\r` and run it.
        assert_eq!(key_after_commit("´\r", "´"), "\r");
        assert_eq!(key_after_commit("´\x1b", "´"), "\x1b");
        assert_eq!(key_after_commit("´\t", "´"), "\t");
        // Korean 2-Set, "한" pending, Return: `characters` does not carry the
        // syllable, the key is left whole and goes out as CR.
        assert_eq!(key_after_commit("\r", "한"), "\r");
        // An arrow after a dead key is a single U+F702 already: whole.
        assert_eq!(key_after_commit("\u{f702}", "´"), "\u{f702}");
        // Nothing committed (a command alone): whole.
        assert_eq!(key_after_commit("\r", ""), "\r");
    }

    /// The smooth arm's step; the unit is 9 points (trackpad), remainder zero.
    fn smooth(delta: f64, phase: NSEventPhase, momentum: NSEventPhase) -> Option<SmoothWheel> {
        smooth_wheel(delta, 9.0, 0.0, phase, momentum).0
    }

    #[test]
    fn a_trackpad_gesture_is_classified_phase_by_phase() {
        // Began → Changed → Ended → momentum Began → Changed → momentum Ended.
        let none = NSEventPhase::None;
        let intent = |delta, phase, momentum| smooth(delta, phase, momentum).map(|s| s.intent);
        assert_eq!(
            intent(0.0, NSEventPhase::MayBegin, none),
            Some(ScrollIntent::GestureBegan),
            "a settling in flight must end when the finger touches"
        );
        assert_eq!(
            intent(2.0, NSEventPhase::Began, none),
            Some(ScrollIntent::GestureBegan)
        );
        assert_eq!(
            intent(3.0, NSEventPhase::Changed, none),
            Some(ScrollIntent::Direct)
        );
        assert_eq!(
            intent(0.0, NSEventPhase::Ended, none),
            Some(ScrollIntent::Settle)
        );
        assert_eq!(
            intent(8.0, none, NSEventPhase::Began),
            Some(ScrollIntent::GestureBegan),
            "the momentum start must end the settling"
        );
        assert_eq!(
            intent(5.0, none, NSEventPhase::Changed),
            Some(ScrollIntent::Direct)
        );
        assert_eq!(
            intent(0.0, none, NSEventPhase::Ended),
            Some(ScrollIntent::Settle)
        );
        // A cancelled gesture settles too: the window must not rest at half a line.
        assert_eq!(
            intent(0.0, NSEventPhase::Cancelled, none),
            Some(ScrollIntent::Settle)
        );
        // A motionless in-between event is not sent.
        assert_eq!(intent(0.0, NSEventPhase::Stationary, none), None);
        assert_eq!(intent(0.0, NSEventPhase::Changed, none), None);
    }

    #[test]
    fn a_trackpad_delta_is_sent_as_a_fraction_of_a_row() {
        // The source of tracking the finger pixel by pixel: the amount is the
        // delta divided by the cell height, not truncated. The whole line is separate, for the arrow/report arm.
        let step = smooth(4.5, NSEventPhase::Changed, NSEventPhase::None).expect("step");
        assert_eq!(step.rows, 0.5);
        assert_eq!(step.lines, 0);
        let (step, rest) = smooth_wheel(-12.0, 9.0, 0.0, NSEventPhase::Changed, NSEventPhase::None);
        let step = step.expect("step");
        assert_eq!((step.rows, step.lines), (-12.0 / 9.0, -1));
        assert_eq!(rest, -12.0 / 9.0 + 1.0);
        // A non-finite amount does not leak into the scroll arm.
        let step = smooth_wheel(9.0, 0.0, 0.0, NSEventPhase::Ended, NSEventPhase::None)
            .0
            .expect("step");
        assert_eq!((step.rows, step.lines), (0.0, 0));
    }

    #[test]
    fn a_notch_glides_in_whole_rows() {
        // A phaseless event is a notch: the amount is **whole lines**, i.e.
        // "off"'s distance, and the fractional part stays in the remainder.
        let none = NSEventPhase::None;
        let (step, rest) = smooth_wheel(2.5, 1.0, 0.0, none, none);
        assert_eq!(
            step,
            Some(SmoothWheel {
                rows: 2.0,
                lines: 2,
                intent: ScrollIntent::Glide
            })
        );
        assert_eq!(rest, 0.5);
        // A notch that does not reach a line sends nothing, the remainder accumulates.
        let (step, rest) = smooth_wheel(0.3, 1.0, 0.5, none, none);
        assert_eq!(step, None);
        assert_eq!(rest, 0.8);
        // A precise but phaseless event is a notch too: there is no phase to say its end.
        let (step, _) = smooth_wheel(18.0, 9.0, 0.0, none, none);
        assert_eq!(
            step.map(|s| (s.rows, s.intent)),
            Some((2.0, ScrollIntent::Glide))
        );
    }

    #[test]
    fn the_line_amount_is_the_off_arms_amount() {
        // The `"off"` arm is `wheel_lines` itself and the smooth arm's `lines`
        // (the arrow and report arms' amount) is from the same function, with
        // the same remainder - vim/less and the wheel in mouse mode send the
        // same line in both modes.
        let phases = [
            (NSEventPhase::None, NSEventPhase::None),
            (NSEventPhase::Began, NSEventPhase::None),
            (NSEventPhase::Changed, NSEventPhase::None),
            (NSEventPhase::Ended, NSEventPhase::None),
            (NSEventPhase::None, NSEventPhase::Changed),
        ];
        for (phase, momentum) in phases {
            for (delta, unit, carry) in [(4.0, 9.0, 6.0), (-27.0, 9.0, 0.0), (2.0, 1.0, 0.25)] {
                let (step, rest) = smooth_wheel(delta, unit, carry, phase, momentum);
                let (lines, off_rest) = wheel_lines(delta, unit, carry);
                assert_eq!(rest, off_rest, "{phase:?}/{momentum:?}");
                if let Some(step) = step {
                    assert_eq!(step.lines, lines, "{phase:?}/{momentum:?}");
                }
            }
        }
    }

    #[test]
    fn wheel_whole_lines_pass_through() {
        // Trackpad: the unit is the cell height (points). One whole cell = one
        // line, the sign is kept - positive is backward, the same direction as `Session::scroll_wheel`.
        assert_eq!(wheel_lines(9.0, 9.0, 0.0), (1, 0.0));
        assert_eq!(wheel_lines(-27.0, 9.0, 0.0), (-3, 0.0));
        // Classic wheel: `scrollingDeltaY` is already lines, the unit is 1.
        assert_eq!(wheel_lines(2.0, 1.0, 0.0), (2, 0.0));
    }

    #[test]
    fn wheel_sub_line_deltas_accumulate() {
        // A trackpad showers deltas smaller than a cell height. Had the
        // remainder not been carried a slow scroll would produce **no** line at
        // all: each event is truncated to zero by itself.
        let (lines, carry) = wheel_lines(4.0, 9.0, 0.0);
        assert_eq!(lines, 0);
        let (lines, carry) = wheel_lines(4.0, 9.0, carry);
        assert_eq!(lines, 0);
        let (lines, carry) = wheel_lines(4.0, 9.0, carry);
        assert_eq!(lines, 1);
        assert!((carry - 3.0 / 9.0).abs() < 1e-9, "{carry}");
        // When the direction reverses the remainder melts first: a third
        // accumulated backward, two thirds of a cell forward → a total of a
        // third forward, no line.
        let (lines, carry) = wheel_lines(-6.0, 9.0, carry);
        assert_eq!(lines, 0);
        assert!((carry + 3.0 / 9.0).abs() < 1e-9, "{carry}");
    }

    #[test]
    fn wheel_degenerate_inputs_do_not_poison_the_carry() {
        // A zero unit (an unmeasured cell) produces infinity, 0/0 NaN; if NaN
        // entered the remainder every later total would be NaN and the wheel would silently die.
        assert_eq!(wheel_lines(9.0, 0.0, 0.0), (0, 0.0));
        assert_eq!(wheel_lines(0.0, 0.0, 0.0), (0, 0.0));
        assert_eq!(wheel_lines(f64::NAN, 9.0, 0.5), (0, 0.0));
        // A giant delta saturates; the clamping is in `bt-core` (to the scrollback's length).
        assert_eq!(wheel_lines(1e300, 1.0, 0.0).0, i32::MAX);
    }

    #[test]
    fn scale_changes_the_cell() {
        // The same view point is two different cells at two scales: the measure
        // comes from physical pixels and if the scale factor is skipped the
        // selection is off by half on a retina machine.
        let at1x = point_to_cell((90.0, 150.0), grid(0), 0.0, OutOfGrid::CLAMP, 1.0, 100, 33);
        let at2x = point_to_cell((90.0, 150.0), grid(0), 0.0, OutOfGrid::CLAMP, 2.0, 100, 33);
        assert_eq!(
            (at1x.map(|p| (p.col, p.row)), at2x.map(|p| (p.col, p.row))),
            (Some((10, 8)), Some((20, 16)))
        );
    }

    /// The drop's filtering: **only a file URL** yields a path.
    ///
    /// The guard was added **after** the set's gate, because the fix of the
    /// doc↔code contradiction the gate found (the `isFileURL` step) had not
    /// been seen by the gate. What it pins is `NSURL`'s generosity: the class
    /// reads `http://` too and `NSURL.path` answers it with `/foo`, so without
    /// the step a link dragged from a browser would write a root-anchored path
    /// to the input line (the rule: only a file URL).
    ///
    /// The pasteboard is **unique and local**: had `generalPasteboard` been
    /// used the test would have erased what the user copied.
    #[test]
    fn only_file_urls_become_dropped_paths() {
        let _pasteboard = crate::clipboard::tests::pasteboard_lock();
        let board = NSPasteboard::pasteboardWithUniqueName();
        let file = NSURL::fileURLWithPath(ns_string!("/tmp/bir dosya.txt"));
        let web = NSURL::URLWithString(ns_string!("http://example.com/foo")).expect("valid URL");
        board.clearContents();
        let written = board.writeObjects(&NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(file),
            ProtocolObject::from_retained(web),
        ]));
        assert!(written, "the pasteboard accepted both URLs");

        // The web address is dropped, the file path arrives **percent-decoded**:
        // the observable half of the decision not to write percent-decoding a
        // second time (Foundation's own answer).
        assert_eq!(
            dropped_paths(&board),
            vec!["/tmp/bir dosya.txt".to_string()]
        );

        // The pasteboard is unique and process-local: it goes when the test
        // process ends, a manual release (`releaseGlobally`) does not exist in this binding.
        board.clearContents();
    }
}
