//! The **completion list**: what Tab finds, in a card by the line being typed — the shell hands
//! its matches over ([`bt_core::Session::completion`]) and the card lets one filter and choose.
//!
//! The card's list, its order, its keys and its place are [`bt_shell_common::complete`]'s; here is
//! what draws them and what ties them to a pane. It is the command palette's family: its colours
//! ([`crate::drawing::Look`]), its lit row, its shadow, its marked letters. The filter stands on
//! the line's side of the card, at the foot over the line and at the top under it, and the card
//! grows from the other end: the filter does not move while one types in it.
//!
//! **The keyboard is in the filter while the card is open**, and what was typed there is never
//! lost: however the card goes, the shell puts the chosen match or the filter's own letters on
//! the line ([`rules::Close`]). A shell waits for the card without a limit once it is told that it
//! is up ([`CompletionAnswer::Shown`]), so every way out of the pane answers it
//! ([`TerminalPane::end_completion`]).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::Arc;

use block2::RcBlock;
use bt_core::{Completion, CompletionAnswer, CompletionKind, Completions, Session, Theme};
use bt_shell_common::complete::{self as rules, Act, Close, Ground, Key, List, What};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBezierPath, NSBorderType,
    NSColor, NSCompositingOperation, NSControlTextEditingDelegate, NSEvent, NSEventModifierFlags,
    NSFocusRingType, NSFont, NSFontDescriptorSymbolicTraits, NSFontWeightMedium,
    NSFontWeightRegular, NSGradient, NSImage, NSImageSymbolConfiguration, NSLineBreakMode,
    NSScrollElasticity, NSScrollView, NSScrollerStyle, NSShadow, NSTextField, NSTextFieldDelegate,
    NSTextInputClient, NSTextView, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSViewBoundsDidChangeNotification, NSWindowOrderingMode,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSMutableAttributedString, NSNotification, NSNotificationCenter,
    NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{
    CAMediaTimingFunction, kCAMediaTimingFunctionEaseIn, kCAMediaTimingFunctionEaseOut,
};

use crate::drawing::{
    Attributes, Look, attributes, draw_text, draw_text_right, inner_line, rounded, styled,
    text_width,
};
use crate::pane::TerminalPane;
use crate::tint::Tint;

// ─── Measures ─────────────────────────────────────────────────────────────

/// How long the card takes to come and to go: it answers a key, and the next key is already on
/// its way.
const APPEAR_SECS: f64 = 0.12;
const LEAVE_SECS: f64 = 0.09;
/// How far it moves as it comes: away from the line.
const SLIDE: f64 = 5.0;
/// The fade at an end of the list with more behind it.
const FADE: f64 = 16.0;
const COUNT_SIZE: f64 = 12.0;
const HEAD_SIZE: f64 = 11.0;
/// The search sign, a little smaller than a row's mark, in the column of the marks.
const SIGN: f64 = 14.0;
/// A mark's point size: the symbol stands in a square of [`rules::ICON`].
const MARK_SIZE: f64 = 12.5;
/// What `NSTextFieldCell` keeps free left of its text.
const FIELD_CELL_PAD: f64 = 2.0;
/// How many descriptions are measured for the card's width.
const MEASURED: usize = 400;

/// The symbol of a kind.
fn symbol(kind: CompletionKind) -> &'static str {
    match kind {
        CompletionKind::Folder => "folder",
        CompletionKind::File => "doc",
        CompletionKind::Link => "link",
        CompletionKind::Program => "terminal",
        CompletionKind::Option => "slider.horizontal.3",
        CompletionKind::Branch => "arrow.triangle.branch",
        CompletionKind::Tag => "tag",
        CompletionKind::Host => "server.rack",
        CompletionKind::User => "person",
        CompletionKind::Process => "gearshape",
        CompletionKind::Variable => "dollarsign",
        CompletionKind::Page => "book",
        CompletionKind::Other => "circle",
    }
}

/// `name` at `size` points, in `color`.
fn sign(name: &str, size: f64, color: &NSColor) -> Option<Retained<NSImage>> {
    // SAFETY: a constant AppKit exposes, it lives for the whole process.
    let weight = unsafe { NSFontWeightRegular };
    let shape = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight);
    let ink =
        NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[color]));
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?
        .imageWithSymbolConfiguration(&shape.configurationByApplyingConfiguration(&ink))
}

/// Draws `image` at its own size in the middle of the `side` square at `at`; a larger one is
/// made as small as the square.
fn draw_sign(image: &NSImage, at: NSPoint, side: f64) {
    let size = image.size();
    let scale = (side / size.width.max(size.height).max(1.0)).min(1.0);
    let (width, height) = (size.width * scale, size.height * scale);
    // SAFETY: no hints.
    unsafe {
        image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            NSRect::new(
                NSPoint::new(at.x + (side - width) / 2.0, at.y + (side - height) / 2.0),
                NSSize::new(width, height),
            ),
            NSRect::ZERO,
            NSCompositingOperation::SourceOver,
            1.0,
            true,
            None,
        );
    }
}

/// `font`'s own bold face; `font` where its family has none.
fn bold(font: Retained<NSFont>) -> Retained<NSFont> {
    let descriptor = font.fontDescriptor();
    let descriptor = descriptor.fontDescriptorWithSymbolicTraits(
        descriptor.symbolicTraits() | NSFontDescriptorSymbolicTraits::TraitBold,
    );
    NSFont::fontWithDescriptor_size(&descriptor, font.pointSize()).unwrap_or(font)
}

// ─── The faces and the columns ────────────────────────────────────────────

/// The faces of the rows and what the card's width and columns come to in them. The words are in
/// the terminal's face: they are what goes on its line.
struct Faces {
    word: Retained<NSFont>,
    marked: Retained<NSFont>,
    /// A cell of the words' face, points.
    cell: f64,
    /// Where the descriptions begin, from the words' left edge, for a word that leaves them room.
    column: f64,
    /// The width all of the rows want.
    width: f64,
}

impl Faces {
    fn new(family: Option<&str>, all: &Completions) -> Self {
        let word = crate::wait_line::resolve(family, rules::WORD_SIZE);
        let plain = attributes(&word, Tint::of(0, 1.0));
        let cell = text_width("0", &plain).max(1.0);
        let mut faces = Self {
            marked: bold(word.clone()),
            word,
            cell,
            column: 0.0,
            width: 0.0,
        };
        let widths: Vec<f64> = all
            .items
            .iter()
            .map(|item| faces.across(&item.word, &plain))
            .collect();
        let widest = widths.iter().copied().fold(0.0, f64::max);
        faces.column = widest.min(rules::WORD_COLUMN as f64 * cell);
        let said = attributes(
            &NSFont::systemFontOfSize(rules::DESCRIPTION_SIZE),
            Tint::of(0, 1.0),
        );
        let described = all
            .items
            .iter()
            .zip(&widths)
            .filter(|(item, _)| !item.description.is_empty())
            .take(MEASURED)
            .map(|(item, &width)| {
                width.max(faces.column)
                    + rules::DESCRIPTION_GAP
                    + text_width(&item.description, &said)
            })
            .fold(0.0, f64::max);
        faces.width = rules::TEXT_X + widest.max(described).ceil() + rules::INSET + rules::END;
        faces
    }

    /// How wide `word` is. Plain letters are a cell each and need no measuring: a list can hold
    /// two thousand words.
    fn across(&self, word: &str, plain: &Attributes) -> f64 {
        if word.is_ascii() {
            word.len() as f64 * self.cell
        } else {
            text_width(word, plain)
        }
    }
}

// ─── The rows ─────────────────────────────────────────────────────────────

struct RowsIvars {
    /// Where the press that is going on went down, as the row it was on.
    pressed: Cell<Option<usize>>,
}

define_class!(
    // SAFETY: NSView is designed for subclassing; the rows implement no `Drop` and are born with
    // `initWithFrame:`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriCompletionRows"]
    #[ivars = RowsIvars]
    struct CompletionRows;

    unsafe impl NSObjectProtocol for CompletionRows {}

    impl CompletionRows {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            if let Some(card) = self.card() {
                card.draw_rows(self.bounds().size.width, dirty);
            }
        }

        /// The highlight follows the pointer when it moves, never because the list changed or
        /// slid under it at rest (the palette's rule).
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if let Some(card) = self.card()
                && let Some(row) = self.row_under(&card, event)
            {
                card.pointer_over(row);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let row = self.card().and_then(|card| self.row_under(&card, event));
            self.ivars().pressed.set(row);
        }

        /// A press and a release on the same row choose it.
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let pressed = self.ivars().pressed.take();
            if let Some(card) = self.card()
                && let Some(row) = self.row_under(&card, event)
                && pressed == Some(row)
            {
                card.pointer_over(row);
                card.press(Key::Accept);
            }
        }
    }
);

impl CompletionRows {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RowsIvars {
            pressed: Cell::new(None),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer and the ivars are set.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        let options = NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveInKeyWindow
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: `owner` is the view, which owns the area and outlives it; no user info.
        // `InVisibleRect` follows the visible part of a scrolled list, so the rect is ignored.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(&this),
                None,
            )
        };
        this.addTrackingArea(&area);
        this
    }

    /// The card the rows stand in: rows ▸ clip view ▸ scroll view ▸ card.
    fn card(&self) -> Option<Retained<CompletionCard>> {
        // SAFETY: reading superviews; we are on the main thread.
        let clip = unsafe { self.superview() }?;
        let scroll = unsafe { clip.superview() }?;
        let card = unsafe { scroll.superview() }?;
        card.downcast::<CompletionCard>().ok()
    }

    fn row_under(&self, card: &CompletionCard, event: &NSEvent) -> Option<usize> {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        card.ivars().list.borrow().row_at(at.y)
    }
}

// ─── The fade ─────────────────────────────────────────────────────────────

define_class!(
    // SAFETY: NSView is designed for subclassing; the fade implements no `Drop`, has no ivar and
    // is born with `initWithFrame:`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriCompletionFade"]
    struct CompletionFade;

    unsafe impl NSObjectProtocol for CompletionFade {}

    impl CompletionFade {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// A picture over the rows: presses are theirs.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            // SAFETY: reading the superview; we are on the main thread.
            if let Some(card) = unsafe { self.superview() }
                .and_then(|card| card.downcast::<CompletionCard>().ok())
            {
                card.draw_fade(self.bounds());
            }
        }
    }
);

// ─── The card ─────────────────────────────────────────────────────────────

/// Drawn marks by kind and by whether the row is lit; `None` where the system has no symbol.
type Marks = HashMap<(CompletionKind, bool), Option<Retained<NSImage>>>;

pub(crate) struct CardIvars {
    list: RefCell<List>,
    faces: Faces,
    look: Cell<Look>,
    /// The marks drawn so far, plain and on the lit row, in the look's colours.
    marks: RefCell<Marks>,
    /// What the card's place was worked out from, and the side of the line it opened on.
    ground: Cell<Ground>,
    over: Cell<Option<bool>>,
    field: Retained<NSTextField>,
    scroll: Retained<NSScrollView>,
    rows: Retained<CompletionRows>,
    fade: OnceCell<Retained<CompletionFade>>,
    /// Set when the card is on its way out: late news from the field is ignored and a press goes
    /// through it.
    closing: Cell<bool>,
}

define_class!(
    // SAFETY: NSView is designed for subclassing; the card implements no `Drop` and is born with
    // `initWithFrame:`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriCompletionCard"]
    #[ivars = CardIvars]
    pub(crate) struct CompletionCard;

    unsafe impl NSObjectProtocol for CompletionCard {}
    unsafe impl NSControlTextEditingDelegate for CompletionCard {}
    unsafe impl NSTextFieldDelegate for CompletionCard {}

    impl CompletionCard {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            if self.ivars().closing.get() {
                None
            } else {
                // SAFETY: NSView's own answer for a point in the superview's space.
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }

        /// A press on the card's own surface is the card's: the terminal under it does not
        /// take it, nor the keyboard with it.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw_surface();
        }

        /// The list moved under its fades.
        #[unsafe(method(rowsScrolled:))]
        fn rows_scrolled(&self, _notification: &NSNotification) {
            if let Some(fade) = self.ivars().fade.get() {
                fade.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(controlTextDidChange:))]
        fn control_text_changed(&self, _notification: &NSNotification) {
            if !self.ivars().closing.get() {
                self.typed();
            }
        }

        /// The keyboard went somewhere else (a click in the terminal, another field): the list
        /// is done, and it does not take the keyboard back.
        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_end_editing(&self, _notification: &NSNotification) {
            if !self.ivars().closing.get() {
                self.leave(false);
            }
        }

        /// The field's command hook: the keys the list owns. The rest — the caret's moves inside
        /// the filter, selection, undo, input methods — are the field's own.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn control_do_command(
            &self,
            _control: &AnyObject,
            _text_view: &AnyObject,
            command: Sel,
        ) -> bool {
            self.command(command)
        }
    }
);

/// The list's key for the ⌃ chord being handled: one AppKit binds to no command reaches the hook
/// as `noop:`.
fn control_chord(mtm: MainThreadMarker) -> Option<Key> {
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    let flags = event.modifierFlags();
    if !flags.contains(NSEventModifierFlags::Control)
        || flags.intersects(
            NSEventModifierFlags::Command
                | NSEventModifierFlags::Option
                // Its Enter types ⌃C's character.
                | NSEventModifierFlags::NumericPad,
        )
    {
        return None;
    }
    key_of_control(&event.characters()?.to_string())
}

/// The list's key for the character a ⌃ chord types. **Not for its letter**: a keyboard whose
/// letters are not Latin has another one on the key and types the same character with ⌃.
fn key_of_control(typed: &str) -> Option<Key> {
    match typed {
        "\u{3}" => Some(Key::Interrupt),
        "\u{7}" => Some(Key::Close),
        "\u{e}" => Some(Key::Down),
        "\u{10}" => Some(Key::Up),
        "\u{15}" | "\u{17}" => Some(Key::EraseWord),
        _ => None,
    }
}

impl CompletionCard {
    fn new(
        mtm: MainThreadMarker,
        asked: Arc<Completions>,
        ground: Ground,
        family: Option<&str>,
        theme: &Theme,
    ) -> Retained<Self> {
        let faces = Faces::new(family, &asked);
        let field = NSTextField::new(mtm);
        field.setBordered(false);
        field.setBezeled(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setFont(Some(&faces.word));
        field.setUsesSingleLineMode(true);
        if let Some(cell) = field.cell() {
            cell.setScrollable(true);
            cell.setLineBreakMode(NSLineBreakMode::ByClipping);
        }
        let rows = CompletionRows::new(mtm);
        let scroll = NSScrollView::new(mtm);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setHorizontalScrollElasticity(NSScrollElasticity::None);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDocumentView(Some(&rows));
        let this = Self::alloc(mtm).set_ivars(CardIvars {
            list: RefCell::new(List::new(asked)),
            faces,
            look: Cell::new(Look::of(theme)),
            marks: RefCell::new(Marks::new()),
            ground: Cell::new(ground),
            over: Cell::new(None),
            field: field.clone(),
            scroll: scroll.clone(),
            rows,
            fade: OnceCell::new(),
            closing: Cell::new(false),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer and the ivars are set.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        // Its own layer, which carries the shadow, as the palette's card.
        this.setWantsLayer(true);
        // The pane resizes it for a moment before it is placed again: by the line, which stands
        // at the pane's bottom left.
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMaxXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        this.addSubview(&scroll);
        // SAFETY: `initWithFrame:` is NSView's designated initializer; the subclass has no ivar.
        let fade: Retained<CompletionFade> = unsafe {
            msg_send![super(CompletionFade::alloc(mtm).set_ivars(())), initWithFrame: NSRect::ZERO]
        };
        this.addSubview(&fade);
        let _ = this.ivars().fade.set(fade);
        this.addSubview(&field);
        // SAFETY: the card implements the field's delegate protocols (the three methods it uses
        // are defined above); the field holds its delegate weakly and the card owns the field.
        unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*this))) };
        let clip = scroll.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        // SAFETY: the observer is the card, whose registration AppKit drops with it (a
        // selector-based observer is held weakly), and the selector is its own `rowsScrolled:`,
        // taking the notification.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &this,
                sel!(rowsScrolled:),
                Some(NSViewBoundsDidChangeNotification),
                Some(&clip),
            );
        }
        this.paint(theme);
        this
    }

    /// The theme's colours: the rows', the field's and the shadow's.
    fn paint(&self, theme: &Theme) {
        let iv = self.ivars();
        let look = Look::of(theme);
        iv.look.set(look);
        iv.marks.borrow_mut().clear();
        iv.field.setTextColor(Some(&look.text.color()));
        let hint = attributes(&iv.faces.word, look.dim);
        // SAFETY: the attributes are `NSColor`/`NSFont` under AppKit's two keys.
        let hint = unsafe { NSAttributedString::new_with_attributes(ns_string!("Filter"), &hint) };
        iv.field.setPlaceholderAttributedString(Some(&hint));
        let shadow = NSShadow::new();
        shadow.setShadowOffset(NSSize::new(0.0, -6.0));
        shadow.setShadowBlurRadius(24.0);
        shadow.setShadowColor(Some(&look.shadow.color()));
        self.setShadow(Some(&shadow));
        self.redraw();
    }

    fn redraw(&self) {
        self.setNeedsDisplay(true);
        self.ivars().rows.setNeedsDisplay(true);
        if let Some(fade) = self.ivars().fade.get() {
            fade.setNeedsDisplay(true);
        }
    }

    /// The card and its parts stand where the list and the ground put them; `false` when the
    /// pane has no room for it. The highlighted row is brought into sight if `reveal`.
    fn stand(&self, reveal: bool) -> bool {
        let iv = self.ivars();
        let ground = iv.ground.get();
        let (all, count, sight) = {
            let list = iv.list.borrow();
            (list.height(), list.count(), list.sight())
        };
        let Some(card) = rules::place(&ground, iv.faces.width, all, iv.over.get()) else {
            return false;
        };
        iv.over.set(Some(card.over));
        // SAFETY: reading the superview on the main thread.
        let tall = unsafe { self.superview() }.map_or(0.0, |pane| pane.bounds().size.height);
        // The pane is not flipped.
        self.setFrame(NSRect::new(
            NSPoint::new(card.x, tall - card.y - card.height),
            NSSize::new(card.width, card.height),
        ));
        let shown = card.height - rules::FIELD;
        let (band, top) = if card.over {
            (shown, 0.0)
        } else {
            (0.0, rules::FIELD)
        };
        let count = text_width(&count, &self.count_attributes());
        let line = iv.field.fittingSize().height.max(1.0);
        iv.field.setFrame(NSRect::new(
            NSPoint::new(
                rules::TEXT_X - FIELD_CELL_PAD,
                band + ((rules::FIELD - line) / 2.0).round(),
            ),
            NSSize::new(
                (card.width - rules::TEXT_X - count - 2.0 * rules::LEAD - rules::INSET
                    + FIELD_CELL_PAD)
                    .max(0.0),
                line,
            ),
        ));
        let view = NSRect::new(NSPoint::new(0.0, top), NSSize::new(card.width, shown));
        iv.scroll.setFrame(view);
        if let Some(fade) = iv.fade.get() {
            fade.setFrame(view);
        }
        iv.rows.setFrame(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(card.width, all.max(shown)),
        ));
        if reveal && let Some((from, height)) = sight {
            iv.rows.scrollRectToVisible(NSRect::new(
                NSPoint::new(0.0, from),
                NSSize::new(card.width, height),
            ));
        }
        self.redraw();
        true
    }

    /// The letters in the filter changed.
    fn typed(&self) {
        let iv = self.ivars();
        // A dead key or an input method's word is no letter yet.
        let composing = iv
            .field
            .currentEditor()
            .and_then(|editor| editor.downcast::<NSTextView>().ok())
            .is_some_and(|editor| editor.hasMarkedText());
        if composing {
            return;
        }
        let text = iv.field.stringValue().to_string();
        // A space ends the word: the filter goes on the line, the space with it.
        if text.contains(char::is_whitespace) {
            self.close(&Close::Keep(text), true);
            return;
        }
        iv.list.borrow_mut().filter(&text);
        self.ask();
        self.stand(true);
    }

    /// Has the shell look for the filter among the matches it did not send.
    fn ask(&self) {
        let (id, wants) = {
            let mut list = self.ivars().list.borrow_mut();
            (list.id(), list.wants())
        };
        if let Some(wants) = wants
            && let Some(session) = self.pane().and_then(|pane| pane.session().cloned())
        {
            session.answer_completion(id, CompletionAnswer::Find(&wants));
        }
    }

    /// What the shell found for a filter.
    fn take(&self, found: &Completions) {
        self.ivars().list.borrow_mut().take(found);
        self.ask();
        self.stand(true);
    }

    /// The field's command `command`: `true` when the list took it.
    fn command(&self, command: Sel) -> bool {
        let Some(key) = self.key(command) else {
            return false;
        };
        self.press(key);
        true
    }

    /// The list's key for a command of the field; `None` leaves the command to the field.
    fn key(&self, command: Sel) -> Option<Key> {
        let field = &self.ivars().field;
        let empty = field.stringValue().length() == 0;
        let at_end = || {
            field.currentEditor().is_some_and(|editor| {
                let range = editor.selectedRange();
                range.length == 0 && range.location == editor.string().length()
            })
        };
        Some(if command == sel!(moveDown:) {
            Key::Down
        } else if command == sel!(moveUp:) || command == sel!(insertBacktab:) {
            Key::Up
        } else if command == sel!(pageDown:) || command == sel!(scrollPageDown:) {
            Key::PageDown
        } else if command == sel!(pageUp:) || command == sel!(scrollPageUp:) {
            Key::PageUp
        } else if command == sel!(insertTab:)
            || command == sel!(insertNewline:)
            || command == sel!(insertNewlineIgnoringFieldEditor:)
            || command == sel!(insertLineBreak:)
            || (command == sel!(moveRight:) && at_end())
        {
            Key::Accept
        } else if command == sel!(cancelOperation:) {
            Key::Close
        } else if command == sel!(deleteBackward:) && empty {
            Key::EraseNothing
        } else if command == sel!(noop:) {
            return control_chord(self.mtm());
        } else {
            return None;
        })
    }

    /// The list's answer to `key`.
    fn press(&self, key: Key) {
        let iv = self.ivars();
        let act = iv.list.borrow_mut().press(key);
        match act {
            Act::Moved => {
                self.stand(true);
            }
            Act::Clear => {
                iv.field.setStringValue(ns_string!(""));
                iv.list.borrow_mut().filter("");
                self.stand(true);
            }
            Act::Close(close) => self.close(&close, true),
        }
    }

    /// The pointer moved over `row`: it is where one points already, so nothing scrolls.
    fn pointer_over(&self, row: usize) {
        if self.ivars().list.borrow_mut().point(row) {
            self.ivars().rows.setNeedsDisplay(true);
        }
    }

    /// Closes the list with what is in the filter on the line; `keyboard`: the terminal takes
    /// the keyboard back.
    fn leave(&self, keyboard: bool) {
        let close = Close::Keep(self.ivars().list.borrow().query().to_owned());
        self.close(&close, keyboard);
    }

    fn close(&self, close: &Close, keyboard: bool) {
        if let Some(pane) = self.pane() {
            pane.end_completion(close, keyboard);
        }
    }

    fn pane(&self) -> Option<Retained<TerminalPane>> {
        // SAFETY: reading the superview on the main thread.
        unsafe { self.superview() }?.downcast::<TerminalPane>().ok()
    }

    // ── Drawing ──

    fn count_attributes(&self) -> Attributes {
        // SAFETY: a constant AppKit exposes, it lives for the whole process.
        let weight = unsafe { NSFontWeightRegular };
        attributes(
            &NSFont::monospacedDigitSystemFontOfSize_weight(COUNT_SIZE, weight),
            self.ivars().look.get().dim,
        )
    }

    /// The surface, the filter's sign and count, and the line between the filter and the list.
    fn draw_surface(&self) {
        let look = self.ivars().look.get();
        let bounds = self.bounds();
        rounded(bounds, rules::RADIUS, look.ground, None);
        let shown = bounds.size.height - rules::FIELD;
        let over = self.ivars().over.get().unwrap_or(false);
        let (band, line) = if over {
            (shown, shown)
        } else {
            (0.0, rules::FIELD - 1.0)
        };
        look.line.color().setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(0.0, line),
            NSSize::new(bounds.size.width, 1.0),
        ));
        if let Some(image) = sign("magnifyingglass", MARK_SIZE, &look.dim.color()) {
            draw_sign(
                &image,
                NSPoint::new(
                    rules::INSET + rules::LEAD + (rules::ICON - SIGN) / 2.0,
                    band + (rules::FIELD - SIGN) / 2.0,
                ),
                SIGN,
            );
        }
        draw_text_right(
            &self.ivars().list.borrow().count(),
            bounds.size.width - rules::INSET - rules::LEAD,
            band,
            rules::FIELD,
            &self.count_attributes(),
        );
        inner_line(bounds, rules::RADIUS, look.line);
    }

    /// The ends of the list fade where there is more of it.
    fn draw_fade(&self, bounds: NSRect) {
        let iv = self.ivars();
        let ground = iv.look.get().ground;
        let seen = iv.scroll.documentVisibleRect();
        let all = iv.rows.frame().size.height;
        let (solid, clear) = (
            ground.color(),
            Tint {
                alpha: 0.0,
                ..ground
            }
            .color(),
        );
        // Inside the card's edge line.
        let band = |y: f64| {
            NSRect::new(
                NSPoint::new(1.0, y),
                NSSize::new((bounds.size.width - 2.0).max(0.0), FADE),
            )
        };
        let over = iv.over.get().unwrap_or(false);
        let draw = |from: &NSColor, to: &NSColor, rect: NSRect| {
            if let Some(gradient) =
                NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), from, to)
            {
                gradient.drawInRect_angle(rect, 90.0);
            }
        };
        objc2_app_kit::NSGraphicsContext::saveGraphicsState_class();
        // The card's own corners are at the list's far end.
        let mut card = bounds;
        card.size.height += rules::FIELD;
        if !over {
            card.origin.y -= rules::FIELD;
        }
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            crate::card::grown(card, -1.0),
            rules::RADIUS - 1.0,
            rules::RADIUS - 1.0,
        )
        .addClip();
        if seen.origin.y > 1.0 {
            draw(&solid, &clear, band(0.0));
        }
        if seen.origin.y + seen.size.height < all - 1.0 {
            draw(&clear, &solid, band(bounds.size.height - FADE));
        }
        objc2_app_kit::NSGraphicsContext::restoreGraphicsState_class();
    }

    fn draw_rows(&self, width: f64, dirty: NSRect) {
        let iv = self.ivars();
        let list = iv.list.borrow();
        let look = iv.look.get();
        if list.hits().is_empty() {
            let message = attributes(&NSFont::systemFontOfSize(12.5), look.dim);
            draw_text(list.empty(), rules::TEXT_X, 0.0, list.height(), &message);
            return;
        }
        // SAFETY: a constant AppKit exposes, it lives for the whole process.
        let medium = unsafe { NSFontWeightMedium };
        let head = attributes(
            &NSFont::systemFontOfSize_weight(HEAD_SIZE, medium),
            look.dim,
        );
        let ink = RowInk {
            plain: attributes(&iv.faces.word, look.text),
            marked: attributes(&iv.faces.marked, look.accent),
            dim: attributes(&iv.faces.word, look.dim),
            said: attributes(&NSFont::systemFontOfSize(rules::DESCRIPTION_SIZE), look.dim),
        };
        let items = list.items();
        for line in list.lines() {
            if line.top + line.height < dirty.origin.y
                || line.top > dirty.origin.y + dirty.size.height
            {
                continue;
            }
            match line.what {
                What::Head(at) => {
                    draw_text(
                        &items.groups[at].title,
                        rules::INSET + rules::LEAD,
                        line.top + 1.0,
                        line.height,
                        &head,
                    );
                }
                What::Row(row) => {
                    let hit = &list.hits()[row];
                    let lit = row == list.cursor();
                    if lit {
                        rounded(
                            NSRect::new(
                                NSPoint::new(rules::INSET, line.top),
                                NSSize::new(width - 2.0 * rules::INSET, line.height),
                            ),
                            rules::ROW_RADIUS,
                            look.lit,
                            None,
                        );
                    }
                    let item = &items.items[hit.item];
                    if let Some(mark) = self.mark(item.kind, lit) {
                        draw_sign(
                            &mark,
                            NSPoint::new(
                                rules::INSET + rules::LEAD,
                                line.top + (line.height - rules::ICON) / 2.0,
                            ),
                            rules::ICON,
                        );
                    }
                    let room = width - rules::TEXT_X - rules::INSET - rules::END;
                    draw_match(item, &hit.marks, line.top, room, &iv.faces, &ink);
                }
            }
        }
    }

    /// The mark of `kind`, brighter on the lit row.
    fn mark(&self, kind: CompletionKind, lit: bool) -> Option<Retained<NSImage>> {
        let look = self.ivars().look.get();
        self.ivars()
            .marks
            .borrow_mut()
            .entry((kind, lit))
            .or_insert_with(|| {
                let ink = if lit { look.text } else { look.dim };
                sign(symbol(kind), MARK_SIZE, &ink.color())
            })
            .clone()
    }

    // ── Coming and going ──

    /// The card comes, away from the line; at once with Reduce Motion.
    fn appear(&self, reduce: bool) {
        if reduce {
            return;
        }
        let place = self.frame().origin;
        // The pane is not flipped: from under its place when it stands over the line.
        let from = if self.ivars().over.get().unwrap_or(false) {
            -SLIDE
        } else {
            SLIDE
        };
        self.setAlphaValue(0.0);
        self.setFrameOrigin(NSPoint::new(place.x, place.y + from));
        let moving = self.retain();
        let changes = RcBlock::new(move |context: NonNull<NSAnimationContext>| {
            // SAFETY: AppKit gives the block a live context, for the block's duration.
            let context = unsafe { context.as_ref() };
            context.setDuration(APPEAR_SECS);
            // SAFETY: a constant name QuartzCore exposes, it lives for the whole process.
            let curve = unsafe { kCAMediaTimingFunctionEaseOut };
            context.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(curve)));
            let animator = moving.animator();
            animator.setAlphaValue(1.0);
            animator.setFrameOrigin(place);
        });
        NSAnimationContext::runAnimationGroup(&changes);
    }

    /// The card goes: from here on nothing it hears counts.
    fn vanish(&self, reduce: bool) {
        if reduce {
            self.removeFromSuperview();
            return;
        }
        let (moving, gone) = (self.retain(), self.retain());
        let changes = RcBlock::new(move |context: NonNull<NSAnimationContext>| {
            // SAFETY: AppKit gives the block a live context, for the block's duration.
            let context = unsafe { context.as_ref() };
            context.setDuration(LEAVE_SECS);
            // SAFETY: a constant name QuartzCore exposes, it lives for the whole process.
            let curve = unsafe { kCAMediaTimingFunctionEaseIn };
            context.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(curve)));
            moving.animator().setAlphaValue(0.0);
        });
        let done = RcBlock::new(move || gone.removeFromSuperview());
        NSAnimationContext::runAnimationGroup_completionHandler(&changes, Some(&done));
    }
}

/// The attributes a row's texts are drawn with.
struct RowInk {
    plain: Attributes,
    marked: Attributes,
    dim: Attributes,
    said: Attributes,
}

/// A match's word and, beside it in one column, what it does. A word too long for the row is cut
/// in its middle ([`rules::cut`]).
fn draw_match(
    item: &Completion,
    marks: &[usize],
    top: f64,
    room: f64,
    faces: &Faces,
    ink: &RowInk,
) {
    let word = cut_word(&item.word, marks, room, faces.cell, ink);
    let size = word.size();
    word.drawAtPoint(NSPoint::new(
        rules::TEXT_X,
        top + (rules::ROW - size.height) / 2.0,
    ));
    let at = size.width.max(faces.column) + rules::DESCRIPTION_GAP;
    if item.description.is_empty() || room - at <= rules::DESCRIPTION_LEAST {
        return;
    }
    let letters: Vec<char> = item.description.chars().collect();
    let mut keep = letters.len();
    let mut said = styled(&letters, &[], keep, &ink.said, &ink.said);
    while said.size().width > room - at && keep > 1 {
        // A guess that lands close, then single steps.
        let guess = (keep as f64 * (room - at) / said.size().width) as usize;
        keep = guess.clamp(1, keep - 1);
        said = styled(&letters, &[], keep, &ink.said, &ink.said);
    }
    said.drawAtPoint(NSPoint::new(
        rules::TEXT_X + at,
        top + (rules::ROW - said.size().height) / 2.0,
    ));
}

/// `word` with its `marks`, in at most `room` points.
fn cut_word(
    word: &str,
    marks: &[usize],
    room: f64,
    cell: f64,
    ink: &RowInk,
) -> Retained<NSMutableAttributedString> {
    let letters: Vec<char> = word.chars().collect();
    let draw = |fits: usize| {
        let Some((lead, tail)) = rules::cut(letters.len(), fits) else {
            return styled(&letters, marks, letters.len(), &ink.plain, &ink.marked);
        };
        let out = styled(&letters[..lead], marks, lead, &ink.plain, &ink.marked);
        // The filter's letters are in the part cut out: the ellipsis carries their color, or
        // nothing would say why the row is here.
        let sign = if marks.iter().any(|mark| (lead..tail).contains(mark)) {
            &ink.marked
        } else {
            &ink.dim
        };
        // SAFETY: the attributes are `NSColor`/`NSFont` under AppKit's two keys.
        let gap = unsafe { NSAttributedString::new_with_attributes(ns_string!("…"), sign) };
        out.appendAttributedString(&gap);
        let rest: Vec<usize> = marks
            .iter()
            .filter_map(|&mark| mark.checked_sub(tail))
            .collect();
        out.appendAttributedString(&styled(
            &letters[tail..],
            &rest,
            letters.len() - tail,
            &ink.plain,
            &ink.marked,
        ));
        out
    };
    let mut fits = (room / cell).floor().max(2.0) as usize;
    let mut out = draw(fits);
    // Letters wider than a cell: as many fewer as it takes.
    while out.size().width > room + 0.5 && fits > 2 {
        fits = fits.min(letters.len()) - 1;
        out = draw(fits);
    }
    out
}

// ─── The pane ─────────────────────────────────────────────────────────────

/// A pane's completion list: the card that is up, and whether the setting asks for one.
pub(crate) struct CompletionSeat {
    card: RefCell<Option<Retained<CompletionCard>>>,
    on: Cell<bool>,
    /// The request being opened has had the frame a shell that draws late is given.
    settled: Cell<bool>,
}

impl CompletionSeat {
    pub(crate) fn new(on: bool) -> Self {
        Self {
            card: RefCell::new(None),
            on: Cell::new(on),
            settled: Cell::new(false),
        }
    }
}

impl TerminalPane {
    fn completion_card(&self) -> Option<Retained<CompletionCard>> {
        self.completion_seat().card.borrow().clone()
    }

    /// The shell has something to say about a completion: it asks, it found a filter, or it does
    /// not wait any more.
    pub(crate) fn completion_changed(&self) {
        let Some(session) = self.session().cloned() else {
            return;
        };
        let request = session.completion();
        if let Some(card) = self.completion_card() {
            let same = request
                .as_ref()
                .filter(|request| request.asked.id == card.ivars().list.borrow().id());
            if let Some(request) = same {
                if let Some(found) = &request.found {
                    card.take(found);
                }
                return;
            }
            // Nobody waits for this card any more: there is nothing to answer. What was typed in
            // it was typed to whoever reads the terminal, and goes there.
            self.take_completion_down(true);
            let left = card.ivars().list.borrow().query().to_owned();
            if !left.is_empty() {
                match &request {
                    // The shell asks again already: a text follows a list that is up.
                    Some(request) => {
                        session.answer_completion(request.asked.id, CompletionAnswer::Shown);
                        Self::tell(&session, request.asked.id, &Close::Keep(left));
                    }
                    None if CompletionAnswer::carries(&left) => session.type_text(&left),
                    None => session.paste(left.into_bytes()),
                }
                return;
            }
        }
        let Some(request) = request else {
            return;
        };
        // Where the line stands is read from the frame that shows what the shell printed with
        // the request: the start all matches share, the prompt a newer line moved.
        self.completion_seat().settled.set(false);
        if self.can_list_completions() && self.after_completion_frame() {
            return;
        }
        session.answer_completion(request.asked.id, CompletionAnswer::Declined);
    }

    /// Whether a list opened now would be the person's: they are typing in this terminal. A
    /// shell that asks from anywhere else lists the matches itself.
    fn can_list_completions(&self) -> bool {
        self.completion_seat().on.get()
            && self.is_active()
            && !self.shows_view()
            && self.view().is_first_responder()
            && !self.connection().is_passive()
    }

    /// Asks for a frame and comes to [`Self::completion_frame_drawn`] when it is drawn; `false`
    /// when nothing draws.
    fn after_completion_frame(&self) -> bool {
        let Some(link) = self.link() else {
            return false;
        };
        let (id, lookup) = (self.id(), self.lookup());
        link.after_frame(Box::new(move || {
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is on the main thread by definition.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.completion_frame_drawn();
                }
            });
        }));
        true
    }

    /// The frame [`Self::after_completion_frame`] asked for is on the screen: the card that is up
    /// stands by the line again, or the one that is asked for opens.
    fn completion_frame_drawn(&self) {
        let ground = self.completion_ground();
        if let Some(card) = self.completion_card() {
            let stands = ground.is_some_and(|ground| {
                card.ivars().ground.set(ground);
                card.stand(false)
            });
            if !stands {
                card.leave(true);
            }
            return;
        }
        let Some(session) = self.session().cloned() else {
            return;
        };
        let Some(request) = session.completion() else {
            return;
        };
        // fish draws its line when the function that asks is over, a moment behind the request:
        // the first frame may show the line without what Tab put on it.
        if request.asked.keyed
            && !self.completion_seat().settled.replace(true)
            && self.after_completion_frame()
        {
            return;
        }
        let id = request.asked.id;
        if let Some(ground) = ground
            && self.can_list_completions()
            && self.open_completion_card(request.asked, ground, &session.theme())
        {
            session.answer_completion(id, CompletionAnswer::Shown);
        } else {
            session.answer_completion(id, CompletionAnswer::Declined);
        }
    }

    /// Opens the card, the keyboard in its filter; `false` when the pane has no room for it.
    fn open_completion_card(&self, asked: Arc<Completions>, ground: Ground, theme: &Theme) -> bool {
        let family = self.font_family();
        let card = CompletionCard::new(self.mtm(), asked, ground, family.as_deref(), theme);
        self.addSubview_positioned_relativeTo(
            &card,
            NSWindowOrderingMode::Below,
            Some(self.dim_veil()),
        );
        if !card.stand(true) {
            card.removeFromSuperview();
            return false;
        }
        self.completion_seat().card.replace(Some(card.clone()));
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&card.ivars().field));
        }
        card.appear(self.reduces_motion());
        true
    }

    /// Where the line stands in the pane, from the drawn frame; `None` without a caret in it.
    fn completion_ground(&self) -> Option<Ground> {
        let view = self.view();
        let (caret, plate) = view.line_place()?;
        let caret = self.convertRect_fromView(caret, Some(view));
        let size = self.bounds().size;
        // From the pane's top-left corner; the pane is not flipped, the view is, and they are
        // one size.
        let top = size.height - caret.origin.y - caret.size.height;
        let typed = self.session()?.completion()?.asked.typed_columns();
        // A caret over the dock is a line in the grid: the dock is the card's floor there.
        let dock = plate.filter(|&plate| top >= plate);
        let floor = plate.filter(|_| dock.is_none()).unwrap_or(size.height);
        Some(Ground {
            pane: (size.width, floor),
            caret: (caret.origin.x, top),
            cell: (caret.size.width, caret.size.height),
            typed,
            dock,
        })
    }

    /// The list goes the way `close` says: the shell is answered and what belongs on the line
    /// goes there. `keyboard`: the terminal takes the keyboard back.
    pub(crate) fn end_completion(&self, close: &Close, keyboard: bool) {
        let Some(card) = self.take_completion_down(keyboard) else {
            return;
        };
        let Some(session) = self.session() else {
            return;
        };
        let id = card.ivars().list.borrow().id();
        Self::tell(session, id, close);
        self.note_interaction();
    }

    /// The request `id` ends as `close` says.
    fn tell(session: &Session, id: u32, close: &Close) {
        if let Some(answer) = close.answer() {
            session.answer_completion(id, answer);
        }
        if let Some(text) = close.paste() {
            session.paste(text.as_bytes().to_vec());
        }
        if !close.bytes().is_empty() {
            session.write(close.bytes());
        }
    }

    /// The pane is left or closed, or its lists are turned off: a list that is open goes, with
    /// what was typed in it on the line.
    pub(crate) fn drop_completion(&self) {
        if let Some(card) = self.completion_card() {
            card.leave(false);
        }
    }

    /// Takes the card off the pane, and nothing else: the shell is not told.
    fn take_completion_down(&self, keyboard: bool) -> Option<Retained<CompletionCard>> {
        let card = self.completion_seat().card.take()?;
        card.ivars().closing.set(true);
        if keyboard {
            self.focus();
        }
        card.vanish(self.reduces_motion());
        Some(card)
    }

    /// The pane's measures changed: an open list stands by the line again when the line is drawn
    /// in its new place.
    pub(crate) fn completion_moved(&self) {
        if self.completion_card().is_some() {
            self.after_completion_frame();
        }
    }

    pub(crate) fn paint_completion(&self, theme: &Theme) {
        if let Some(card) = self.completion_card() {
            card.paint(theme);
        }
    }

    /// `[shell] completion_list` changed. A shell that is already open goes on asking; it is
    /// told no.
    pub(crate) fn set_completion_list(&self, on: bool) {
        self.completion_seat().on.set(on);
        if !on && let Some(card) = self.completion_card() {
            card.leave(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use objc2_app_kit::NSForegroundColorAttributeName;

    const KINDS: [CompletionKind; 13] = [
        CompletionKind::Folder,
        CompletionKind::File,
        CompletionKind::Link,
        CompletionKind::Program,
        CompletionKind::Option,
        CompletionKind::Branch,
        CompletionKind::Tag,
        CompletionKind::Host,
        CompletionKind::User,
        CompletionKind::Process,
        CompletionKind::Variable,
        CompletionKind::Page,
        CompletionKind::Other,
    ];

    #[test]
    fn a_control_chord_is_known_by_the_character_it_types() {
        assert_eq!(key_of_control("\u{3}"), Some(Key::Interrupt));
        assert_eq!(key_of_control("\u{7}"), Some(Key::Close));
        assert_eq!(key_of_control("\u{17}"), Some(Key::EraseWord));
        for other in ["c", "с", "\u{1}", ""] {
            assert_eq!(key_of_control(other), None, "{other:?}");
        }
    }

    #[test]
    fn every_kind_has_a_symbol_the_system_draws() {
        let ink = NSColor::blackColor();
        for kind in KINDS {
            assert!(
                sign(symbol(kind), MARK_SIZE, &ink).is_some(),
                "{kind:?}: {}",
                symbol(kind)
            );
        }
        assert!(sign("magnifyingglass", MARK_SIZE, &ink).is_some());
    }

    fn ink(font: &NSFont) -> RowInk {
        let plain = || attributes(font, Tint::of(0, 1.0));
        RowInk {
            plain: plain(),
            marked: plain(),
            dim: plain(),
            said: plain(),
        }
    }

    #[test]
    fn a_word_too_long_for_its_row_loses_its_middle_and_fits() {
        let font = NSFont::monospacedSystemFontOfSize_weight(rules::WORD_SIZE, 0.0);
        let ink = ink(&font);
        let cell = text_width("0", &ink.plain);
        let long = "feat/checkout-address-autocomplete-for-guests";
        let room = 20.0 * cell;
        let cut = cut_word(long, &[0, 40], room, cell, &ink);
        assert!(cut.size().width <= room + 0.5);
        let said = cut.string().to_string();
        assert!(
            said.starts_with("feat/checkou") && said.ends_with("-guests"),
            "{said}"
        );
        assert_eq!(said.chars().count(), 20);
        // Letters two cells wide take as many fewer.
        let wide = cut_word(
            "写真の資料とメモをまとめたフォルダー",
            &[],
            room,
            cell,
            &ink,
        );
        assert!(wide.size().width <= room + 0.5);
        assert!(wide.string().to_string().contains('…'));
        let whole = cut_word("README.md", &[], room, cell, &ink);
        assert_eq!(whole.string().to_string(), "README.md");
    }

    #[test]
    fn letters_found_in_the_part_cut_out_color_the_ellipsis() {
        let font = NSFont::monospacedSystemFontOfSize_weight(rules::WORD_SIZE, 0.0);
        let ink = RowInk {
            marked: attributes(&font, Tint::of(0xff_0000, 1.0)),
            ..ink(&font)
        };
        let cell = text_width("0", &ink.plain);
        let long = "feat/checkout-address-autocomplete-for-guests";
        // SAFETY: AppKit's constant key.
        let color = unsafe { NSForegroundColorAttributeName };
        let marked = ink.marked.objectForKey(color).unwrap();
        let ellipsis_is_marked = |marks: &[usize]| {
            let cut = cut_word(long, marks, 20.0 * cell, cell, &ink);
            let said = cut.string().to_string();
            let at = said.chars().position(|letter| letter == '…').unwrap();
            // SAFETY: `at` is inside the text, and no range is asked for.
            let drawn =
                unsafe { cut.attribute_atIndex_effectiveRange(color, at, std::ptr::null_mut()) };
            drawn.is_some_and(|drawn| std::ptr::eq(&*drawn, &*marked))
        };
        assert!(ellipsis_is_marked(&[14, 15, 16]), "`add` is cut out");
        assert!(!ellipsis_is_marked(&[0, 1]), "found in the part that shows");
        assert!(!ellipsis_is_marked(&[]));
    }

    #[test]
    fn the_descriptions_stand_in_one_column_past_the_words() {
        let item = |word: &str, description: &str| Completion {
            number: 1,
            word: word.to_owned(),
            description: description.to_owned(),
            kind: CompletionKind::Program,
            group: None,
        };
        let all = Completions {
            items: vec![
                item("add", "Add file contents to the index"),
                item("commit", ""),
            ],
            ..Completions::default()
        };
        let faces = Faces::new(None, &all);
        assert!(
            (faces.column - 6.0 * faces.cell).abs() < 0.01,
            "the longest word"
        );
        assert!(faces.width > rules::TEXT_X + faces.column + rules::DESCRIPTION_GAP);
        // One long name does not push every description away.
        let long = "x".repeat(80);
        let all = Completions {
            items: vec![item("add", "Add file contents"), item(&long, "")],
            ..Completions::default()
        };
        let faces = Faces::new(None, &all);
        assert!((faces.column - rules::WORD_COLUMN as f64 * faces.cell).abs() < 0.01);
    }
}
