//! The drawing words the window's modules and the pane's share, over [`crate::tint`]'s colour: the
//! colours of a card one chooses from ([`Look`] — the command palette and the completion list), a
//! line of text with its matched letters marked ([`draw_text`], [`styled`]) and a rounded face
//! with its edge ([`rounded`], [`inner_line`]).

use bt_core::Theme;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSBezierPath, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSStringDrawing,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSMutableAttributedString, NSPoint,
    NSRect, NSString,
};

use crate::card::grown;
use crate::tint::Tint;

// ─── Colours ──────────────────────────────────────────────────────────────

/// The colours of a card that lists what the keyboard chooses from, all from the theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) ground: Tint,
    pub(crate) band: Tint,
    pub(crate) line: Tint,
    pub(crate) text: Tint,
    pub(crate) dim: Tint,
    pub(crate) accent: Tint,
    /// The theme's status roles, for a row's status text.
    pub(crate) success: Tint,
    pub(crate) warning: Tint,
    pub(crate) error: Tint,
    pub(crate) lit: Tint,
    pub(crate) shadow: Tint,
}

impl Look {
    pub(crate) fn of(theme: &Theme) -> Look {
        let hex = |[r, g, b]: [u8; 3]| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        let dark = theme.is_dark();
        Look {
            ground: Tint::of(hex(theme.dock_ground_srgb()), 1.0),
            band: Tint::of(hex(theme.band_srgb()), 1.0),
            line: Tint::of(theme.foreground, if dark { 0.14 } else { 0.12 }),
            text: Tint::of(theme.foreground, 1.0),
            dim: Tint::of(theme.dim, 1.0),
            accent: Tint::of(theme.accent, 1.0),
            success: Tint::of(theme.success, 1.0),
            warning: Tint::of(theme.warning, 1.0),
            error: Tint::of(theme.error, 1.0),
            lit: Tint::of(theme.accent, if dark { 0.22 } else { 0.15 }),
            shadow: Tint::of(0x000000, if dark { 0.5 } else { 0.18 }),
        }
    }
}

// ─── Text ─────────────────────────────────────────────────────────────────

pub(crate) type Attributes = Retained<NSDictionary<NSAttributedStringKey, AnyObject>>;

/// A font and a colour as the attributes AppKit draws a string with.
pub(crate) fn attributes(font: &NSFont, color: Tint) -> Attributes {
    let color = color.color();
    let values: [&AnyObject; 2] = [color.as_ref(), font.as_ref()];
    // SAFETY: AppKit's two attribute keys (extern statics), each with the value type it
    // documents — an `NSColor` and an `NSFont`.
    unsafe {
        NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
            &[NSForegroundColorAttributeName, NSFontAttributeName],
            &values,
        )
    }
}

pub(crate) fn text_width(text: &str, attributes: &Attributes) -> f64 {
    // SAFETY: `attributes` is a dictionary of the keys and value types `sizeWithAttributes:` reads.
    unsafe { NSString::from_str(text).sizeWithAttributes(Some(attributes)) }.width
}

/// Draws `text` with its left edge at `x`, centred in the slot `[top, top + height)`; returns
/// where it ended.
pub(crate) fn draw_text(text: &str, x: f64, top: f64, height: f64, attributes: &Attributes) -> f64 {
    let string = NSString::from_str(text);
    // SAFETY: as `text_width`.
    let size = unsafe { string.sizeWithAttributes(Some(attributes)) };
    // SAFETY: as `text_width`; drawing happens inside the view's `drawRect:`.
    unsafe {
        string.drawAtPoint_withAttributes(
            NSPoint::new(x, top + (height - size.height) / 2.0),
            Some(attributes),
        );
    }
    x + size.width
}

/// Draws `text` ending at `right`; returns where it began.
pub(crate) fn draw_text_right(
    text: &str,
    right: f64,
    top: f64,
    height: f64,
    attributes: &Attributes,
) -> f64 {
    let left = right - text_width(text, attributes);
    draw_text(text, left, top, height, attributes);
    left
}

/// `chars` as an attributed string with the `marks` in `marked`, cut to `keep` characters and
/// ended with an ellipsis when that is fewer than there are.
pub(crate) fn styled(
    chars: &[char],
    marks: &[usize],
    keep: usize,
    plain: &Attributes,
    marked: &Attributes,
) -> Retained<NSMutableAttributedString> {
    let out = NSMutableAttributedString::new();
    let mut run = String::new();
    let mut run_marked = false;
    let flush = |run: &mut String, run_marked: bool| {
        if run.is_empty() {
            return;
        }
        let attributes = if run_marked { marked } else { plain };
        // SAFETY: the attributes are `NSColor`/`NSFont` under AppKit's two keys.
        let piece = unsafe {
            NSAttributedString::new_with_attributes(&NSString::from_str(run), attributes)
        };
        out.appendAttributedString(&piece);
        run.clear();
    };
    for (index, c) in chars.iter().take(keep).enumerate() {
        let is_marked = marks.contains(&index);
        if is_marked != run_marked {
            flush(&mut run, run_marked);
            run_marked = is_marked;
        }
        run.push(*c);
    }
    flush(&mut run, run_marked);
    if keep < chars.len() {
        // The ellipsis is plain, whatever the last run was.
        // SAFETY: as above.
        let ellipsis =
            unsafe { NSAttributedString::new_with_attributes(&NSString::from_str("…"), plain) };
        out.appendAttributedString(&ellipsis);
    }
    out
}

// ─── Faces ────────────────────────────────────────────────────────────────

/// A rounded rect `rect` filled with `fill`, its inside edge stroked with
/// `line` if any.
pub(crate) fn rounded(rect: NSRect, radius: f64, fill: Tint, line: Option<Tint>) {
    face_of(round_corners, rect, radius, fill, line);
}

/// What draws a face's outline in a rect at a radius: [`round_corners`] or the tab bar's
/// `shaped`.
pub(crate) type Corners = fn(NSRect, f64) -> Retained<NSBezierPath>;

pub(crate) fn round_corners(rect: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius)
}

/// A face in `rect`, filled, with `line` along its inside edge if any.
pub(crate) fn face_of(corners: Corners, rect: NSRect, radius: f64, fill: Tint, line: Option<Tint>) {
    fill.color().setFill();
    corners(rect, radius).fill();
    if let Some(line) = line {
        edge_of(corners, rect, radius, line);
    }
}

/// The 1 pt `line` along the inside edge of a face in `rect`.
fn edge_of(corners: Corners, rect: NSRect, radius: f64, line: Tint) {
    let path = corners(grown(rect, -0.5), radius - 0.5);
    path.setLineWidth(1.0);
    line.color().setStroke();
    path.stroke();
}

/// The 1 pt `line` along the inside edge of a rounded `rect` — [`rounded`]'s line, alone, for what
/// is painted over something else.
pub(crate) fn inner_line(rect: NSRect, radius: f64, line: Tint) {
    edge_of(round_corners, rect, radius, line);
}
