//! The system's drag of what a view of the kit hands over (`pencere_drive::Host::carry`): the
//! words or the path of something the person pulls out of a page (a file of textpen, an issue of
//! linearpen), to a terminal pane beside it or to another application. It is the person's own act,
//! as a copy is, and held to the rule a copy is held to.
//!
//! **The drag begins in the event that moved the pointer**: the drive says it in the `input` of the
//! `mouseDragged:` it was told, the pane drains the page in that same event, and the session is
//! begun with that event (`beginDraggingSessionWithItems:event:source:` takes no other). A press
//! that cannot begin one (the event being handled is not a left drag) is told to the page as a drag
//! that was not done, or the page would wait for an end that never comes.
//!
//! **A drag out of a window behind another application's leaves it behind**, as Finder's does: the
//! view takes the press of such a window and holds its ordering until the button comes up
//! (`view::first_press`), and the drag, once begun, keeps the window where it is
//! (`preventWindowOrdering`), so the window the person drags to stays in front. AppKit holds a
//! press only where the window server lets it; where the press made bateri the active
//! application all the same (the window server shows it as the drag ends), the drag's end hands
//! the front back to the application the person was in (`view::LeftInFront`). While it is held
//! over another window, the page is told the pointer is out of its room (`view`'s
//! `held_page_point`): the page cannot be seen there, and a row the page drags itself would
//! otherwise stay the page's drag under that window until it reached the pane's edge.
//!
//! **What a terminal pane is handed is the process's own, not the pasteboard's**: the pasteboard
//! type [`carry_type`] is a name anyone can write, so a pane takes a drop only where AppKit says
//! its source is a [`CarrySource`] of this process (AppKit gives the source object inside the
//! process alone: [`taken`], the pattern of `tab_drag::carried`), and takes the words from that
//! source, not from what the pasteboard holds under the type. The words are held to the rule once
//! more where they are taken ([`bytes_of`], `pencere_drive::carriable`).
//!
//! **What another application is handed is `offer`'s** (a rule of `bt-shell-common`, written once):
//! a carry that says files is handed a file promise for each of them (`NSFilePromiseProvider`,
//! kept by [`TerminalPane::deliver_dropped`]) and **never its words**, or the application would
//! make a snippet of them; one that says none is handed its words and, if the element said one,
//! its address (a path as much as a text: the host never reads a path); a carry whose files leave
//! nothing to promise is handed to no other application at all, only to a terminal pane. A
//! terminal pane takes the words of any of them from the source, so the
//! type [`carry_type`] is on the pasteboard whatever else is: [`CarryProvider`] writes it for the
//! promises, whose own provider has no other way to carry one.
//!
//! **The picture is the carry's own card** (a small card of the pane's card look, one line of what
//! is carried, the end of a long line faded): what the person sees is the words that will be
//! entered, or the names the files will be written under, not a label the page chose. It is drawn here and not by `pane_drag`'s card, which a
//! pane's module does not reach (`make audit`); the card's corner and edge are that card's.

use std::cell::RefCell;

use block2::RcBlock;
use bt_shell_common::native_view::{Carry, CarryOut, Offer, Payload, carriable, offer};
use bt_shell_common::quote::shell_quote;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSBezierPath, NSColor, NSDragOperation,
    NSDraggingContext, NSDraggingInfo, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEventType, NSFilePromiseProvider, NSFilePromiseProviderDelegate, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSPasteboard, NSPasteboardItem,
    NSPasteboardTypeString, NSPasteboardTypeURL, NSPasteboardWriting, NSStringDrawing, NSView,
    NSWindowOrderingMode,
};
use objc2_foundation::{
    NSArray, NSAttributedStringKey, NSDictionary, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString, ns_string,
};

use crate::pane::{PaneLookup, TerminalPane};
use crate::promise::FilePromise;
use crate::view::Front;

/// How far the card stands from the pointer, right and below it.
const CARD_OFFSET: f64 = 14.0;
/// The card's height, the room its words keep each side, its widest and its narrowest, and the
/// stretch at its end where a long line fades.
const CARD_HEIGHT: f64 = 30.0;
const CARD_PAD: f64 = 12.0;
const CARD_WIDEST: f64 = 320.0;
const CARD_NARROWEST: f64 = 96.0;
const CARD_FADE: f64 = 36.0;
/// The card's corner, as the pane's card has it.
const CARD_CORNER: f64 = 9.0;
/// How much of a long line the card measures and draws: it is faded away long before, and 64 KiB of
/// words is not laid out to show a few dozen characters.
const SHOWN_CHARS: usize = 200;

/// The pasteboard type a bateri's carry is written as: its content is the kind of what is carried
/// ([`kind_word`]), the cross-check of the source and not the proof ([`taken`]).
pub(crate) fn carry_type() -> &'static NSString {
    ns_string!("dev.bateri.carry")
}

/// The word the pasteboard's type holds for a carry: what it is (`text`, or `path`, which a terminal
/// escapes where it is entered).
fn kind_word(carry: &Carry) -> &'static str {
    match carry.payload {
        Payload::Text(_) => "text",
        Payload::Path(_) => "path",
    }
}

/// What a terminal pane enters for `carry`: the words as they are for text, escaped as a file
/// dropped from Finder is for a path ([`shell_quote`]), and nothing for what breaks the rule of a
/// carry (one line, no control character, at most 64 KiB), which was held to it twice already. One
/// line cannot be a second command.
pub(crate) fn bytes_of(carry: &Carry) -> Option<Vec<u8>> {
    if !carriable(carry) {
        return None;
    }
    Some(match &carry.payload {
        // The words of files another pane's view carried (their paths, as that view wrote them for a
        // terminal) are paths let go, and are followed by one space as a path is: two drops in a row are
        // two words. Any other words are entered as they are.
        Payload::Text(words) if !carry.files.is_empty() => {
            let mut line = words.clone().into_bytes();
            line.push(b' ');
            line
        }
        Payload::Text(words) => words.clone().into_bytes(),
        // One space after the path, as after each path let go from Finder: two drops in a row are
        // two words.
        Payload::Path(path) => {
            let mut line = shell_quote(std::slice::from_ref(path)).into_bytes();
            line.push(b' ');
            line
        }
    })
}

/// The part of `words` the card draws.
fn shown(words: &str) -> &str {
    words
        .char_indices()
        .nth(SHOWN_CHARS)
        .map_or(words, |(end, _)| &words[..end])
}

/// The card's width for words `measured` points wide.
fn card_width(measured: f64) -> f64 {
    (measured + 2.0 * CARD_PAD).clamp(CARD_NARROWEST, CARD_WIDEST)
}

/// The colours of the pane's card: its ground and its ink, the theme's own.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub ground: u32,
    pub ink: u32,
}

fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let byte = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(byte(16), byte(8), byte(0), alpha)
}

/// The card for `words`, and its size in points: a rounded card in the ground, with an edge of the
/// ink, the words on one line in the ink and the end of a line that does not fit faded into the
/// ground. A vector drawing, so it is sharp on every screen the pointer takes it to.
fn card(words: &str, look: Look) -> (Retained<NSImage>, NSSize) {
    let word = NSString::from_str(shown(words));
    let font = NSFont::systemFontOfSize(12.0);
    let ink = color(look.ink, 1.0);
    let values: [&AnyObject; 2] = [font.as_ref(), ink.as_ref()];
    // SAFETY: AppKit's font and colour attribute keys (extern statics) with the `NSFont` and
    // `NSColor` they document.
    let attributes = unsafe {
        NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &values,
        )
    };
    // SAFETY: the dictionary holds a font and a colour under their keys.
    let line = unsafe { word.sizeWithAttributes(Some(&attributes)) };
    let size = NSSize::new(card_width(line.width), CARD_HEIGHT);
    let fits = line.width <= size.width - 2.0 * CARD_PAD;
    let draw = RcBlock::new(move |_: NSRect| -> Bool {
        let bounds = NSRect::new(NSPoint::ZERO, size);
        let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            bounds,
            CARD_CORNER,
            CARD_CORNER,
        );
        color(look.ground, 0.97).setFill();
        shape.fill();
        // SAFETY: the same dictionary; drawing happens inside the image's handler.
        unsafe {
            word.drawAtPoint_withAttributes(
                NSPoint::new(CARD_PAD, ((size.height - line.height) / 2.0).floor()),
                Some(&attributes),
            );
        }
        if !fits {
            // The end of a line that does not fit goes into the ground, a strip at a time.
            const STRIPS: usize = 18;
            let strip = CARD_FADE / STRIPS as f64;
            let from = size.width - CARD_FADE;
            for at in 0..STRIPS {
                let alpha = 0.97 * (at as f64 + 1.0) / STRIPS as f64;
                color(look.ground, alpha).setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(from + at as f64 * strip, 1.0),
                    NSSize::new(strip + 0.5, size.height - 2.0),
                ));
            }
        }
        let edge = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(
                NSPoint::new(0.5, 0.5),
                NSSize::new(size.width - 1.0, size.height - 1.0),
            ),
            CARD_CORNER - 0.5,
            CARD_CORNER - 0.5,
        );
        edge.setLineWidth(1.0);
        color(look.ink, 0.2).setStroke();
        edge.stroke();
        Bool::YES
    });
    (
        NSImage::imageWithSize_flipped_drawingHandler(size, true, &draw),
        size,
    )
}

define_class!(
    // SAFETY: `NSFilePromiseProvider` is made to be subclassed to add pasteboard types (its
    // documentation says so); `CarryProvider` adds one and implements no `Drop`.
    #[unsafe(super(NSFilePromiseProvider))]
    #[name = "BateriCarryProvider"]
    pub(crate) struct CarryProvider;

    unsafe impl NSObjectProtocol for CarryProvider {}

    unsafe impl NSPasteboardWriting for CarryProvider {
        /// The provider's own types, and the carry's where this is the item that holds the kind
        /// (its `userInfo`): a terminal pane of this process takes the drop by it, and no other
        /// application has a use for it.
        #[unsafe(method_id(writableTypesForPasteboard:))]
        fn writable_types(&self, pasteboard: &NSPasteboard) -> Retained<NSArray<NSString>> {
            // SAFETY: the superclass's own method, with the pasteboard it was given.
            let own: Retained<NSArray<NSString>> =
                unsafe { msg_send![super(self), writableTypesForPasteboard: pasteboard] };
            if self.userInfo().is_some() {
                let mut types: Vec<Retained<NSString>> = own.iter().collect();
                types.push(carry_type().retain());
                NSArray::from_retained_slice(&types)
            } else {
                own
            }
        }

        /// The kind, the provider's `userInfo`, for the carry's type; the superclass's answer for
        /// every other.
        #[unsafe(method_id(pasteboardPropertyListForType:))]
        fn property_list(&self, kind: &NSString) -> Option<Retained<AnyObject>> {
            if kind.isEqualToString(carry_type()) {
                self.userInfo()
            } else {
                // SAFETY: the superclass's own method, with the type it was given.
                unsafe { msg_send![super(self), pasteboardPropertyListForType: kind] }
            }
        }
    }
);

impl CarryProvider {
    /// The promise of a file of the type `identifier` that `delegate` keeps. `kind`
    /// ([`kind_word`]) is given to one item of a drag only: the pasteboard's string of a type is the
    /// strings of all the items that have it, put together, and the kind is one word.
    fn new(identifier: &NSString, delegate: &FilePromise, kind: Option<&str>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        let delegate: &ProtocolObject<dyn NSFilePromiseProviderDelegate> =
            ProtocolObject::from_ref(delegate);
        // SAFETY: the superclass's designated initialiser with a type and a delegate.
        let provider: Retained<Self> =
            unsafe { msg_send![super(this), initWithFileType: identifier, delegate: delegate] };
        if let Some(kind) = kind {
            let kind = NSString::from_str(kind);
            // SAFETY: `userInfo` is any object; it is a string, and `property_list` reads it as one.
            unsafe { provider.setUserInfo(Some(&kind)) };
        }
        provider
    }
}

/// What a drag puts on the pasteboard, and what keeps its promises.
pub(crate) struct Writers {
    pub(crate) items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>>,
    /// The promises' delegates, which the providers hold weakly: the pane keeps them until the
    /// application asks for the files or the drag ends with no drop
    /// ([`TerminalPane::carry_promised`]).
    pub(crate) delegates: Vec<Retained<FilePromise>>,
}

/// The writers of `offer` for `carry`, whose drag is the pane's drag `drag`: a promise for each
/// file, or one item with the words and the address (or nothing but the kind, where only a terminal
/// pane takes it). The first of them has the kind under [`carry_type`].
pub(crate) fn writers(
    offer: &Offer,
    carry: &Carry,
    pane: u64,
    lookup: PaneLookup,
    drag: u64,
) -> Writers {
    let kind = kind_word(carry);
    let mut writers = Writers {
        items: Vec::new(),
        delegates: Vec::new(),
    };
    match offer {
        Offer::Files(promises) => {
            let queue = crate::promise::promise_queue();
            for (number, promise) in promises.iter().enumerate() {
                let delegate = FilePromise::carried(
                    pane,
                    lookup,
                    drag,
                    promise.index,
                    promise.name.clone(),
                    &queue,
                );
                let identifier = if promise.folder {
                    crate::promise::folder_type()
                } else {
                    crate::promise::content_type_of(promise.media_type.as_deref(), &promise.name)
                };
                let provider =
                    CarryProvider::new(&identifier, &delegate, (number == 0).then_some(kind));
                writers.items.push(ProtocolObject::from_retained(provider));
                writers.delegates.push(delegate);
            }
        }
        Offer::Words { .. } | Offer::Terminal => {
            let item = NSPasteboardItem::new();
            if let Offer::Words { words, url } = offer {
                // SAFETY: AppKit's pasteboard type constants (extern statics).
                unsafe {
                    item.setString_forType(&NSString::from_str(words), NSPasteboardTypeString);
                    if let Some(url) = url {
                        item.setString_forType(&NSString::from_str(url), NSPasteboardTypeURL);
                    }
                }
            }
            item.setString_forType(&NSString::from_str(kind), carry_type());
            writers.items.push(ProtocolObject::from_retained(item));
        }
    }
    writers
}

/// What the source says may be done with the drag: out of the application a copy, where something
/// other than a terminal pane can take it ([`Offer::goes_out`]); inside it a copy or a move, which
/// the pane the drag is let go on chooses between by what it knows of the two programs
/// ([`crate::pane_carry`]) and the system narrows to a copy while ⌥ is held. What leaves the
/// application is what it always was: a window behind another application's starts the drag by it.
fn operations(outside: bool, context: NSDraggingContext) -> NSDragOperation {
    match (context == NSDraggingContext::OutsideApplication, outside) {
        (true, false) => NSDragOperation::None,
        (true, true) => NSDragOperation::Copy,
        (false, _) => NSDragOperation::Copy | NSDragOperation::Move,
    }
}

pub(crate) struct SourceIvars {
    /// What is carried: the proof of a drop in a terminal pane (the pasteboard's is not).
    carry: Carry,
    /// The pane the drag began in, whose page is told it is over.
    pane: Weak<TerminalPane>,
    /// Whether an application other than a terminal pane may take it.
    outside: bool,
    /// The pane's record of the drag's files, kept until they are asked for; none for a drag that
    /// has none.
    drag: Option<u64>,
    /// Where the person was when the press that began the drag came to a window of bateri's behind
    /// another application's (`view::LeftInFront`): the front is handed back there at the drag's
    /// end where the press made bateri the active application all the same.
    left_in_front: Option<Front>,
}

define_class!(
    // SAFETY: NSObject subclassing has no requirements; `CarrySource` implements no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BateriCarrySource"]
    #[ivars = SourceIvars]
    pub(crate) struct CarrySource;

    unsafe impl NSObjectProtocol for CarrySource {}

    unsafe impl NSDraggingSource for CarrySource {
        /// A copy, inside the application and out of it where an application can take it: what is
        /// carried stays where it was.
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            context: NSDraggingContext,
        ) -> NSDragOperation {
            operations(self.ivars().outside, context)
        }

        /// The drag is over, taken where some operation was done and not where it was let go on
        /// nothing or taken back with Esc: the page of the pane is told, and hears the pointer
        /// again.
        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn session_ended(
            &self,
            session: &NSDraggingSession,
            _at: NSPoint,
            operation: NSDragOperation,
        ) {
            let done = operation != NSDragOperation::None;
            crate::drag_board::note_drag();
            // A drag out of a window behind another application's leaves that application in
            // front, dropped or not: where the press activated bateri anyway (the window server
            // shows it as the drag ends), the front goes back to where the person was — the
            // application, and bateri's window under the window that was in front of it (the
            // application's activation brings only its own key window forward).
            if let Some(front) = &self.ivars().left_in_front
                && NSApplication::sharedApplication(self.mtm()).isActive()
            {
                front
                    .app
                    .activateWithOptions(NSApplicationActivationOptions::empty());
                if let (Some(above), Some(window)) = (
                    front.above,
                    self.ivars().pane.load().and_then(|pane| pane.window()),
                ) {
                    window.orderWindow_relativeTo(NSWindowOrderingMode::Below, above);
                }
            }
            if let Some(pane) = self.ivars().pane.load() {
                // With no drop nobody will ask for a file: what was kept for it is let go. With
                // one the promises stay until they are asked for, which is after this.
                pane.finder_drag_ended(session, operation);
                if !done && let Some(drag) = self.ivars().drag {
                    pane.forget_drag(drag);
                }
                pane.carry_ended(done);
            }
        }
    }
);

impl CarrySource {
    fn new(
        mtm: MainThreadMarker,
        carry: Carry,
        pane: &TerminalPane,
        outside: bool,
        drag: Option<u64>,
        left_in_front: Option<Front>,
    ) -> Retained<Self> {
        let pane = Weak::from_retained(&pane.retain());
        let this = Self::alloc(mtm).set_ivars(SourceIvars {
            carry,
            pane,
            outside,
            drag,
            left_in_front,
        });
        // SAFETY: NSObject's init takes no arguments and the ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

thread_local! {
    /// The source of the drag that goes, kept until the next one replaces it: AppKit's hold on it is
    /// not something to lean on (`tab_drag::begin`), and a source let go of in its own callback
    /// would be gone before the callback returned. The system has one drag at a time.
    static SOURCE: RefCell<Option<Retained<CarrySource>>> = const { RefCell::new(None) };
}

/// What the drag `info` carries, `None` for anything that is not a carry of this process
/// ([the module header](self)): its source is a [`CarrySource`], and the type on the pasteboard
/// names the kind of what the source holds.
pub(crate) fn taken(info: &ProtocolObject<dyn NSDraggingInfo>) -> Option<Carry> {
    let source = info.draggingSource()?.downcast::<CarrySource>().ok()?;
    let word = info
        .draggingPasteboard()
        .stringForType(carry_type())?
        .to_string();
    let carry = &source.ivars().carry;
    (word == kind_word(carry)).then(|| carry.clone())
}

/// The pane the drag `info` was dragged out of and the number its record of the drag's files is
/// kept under ([`TerminalPane::keep_drag`]).
pub(crate) struct Origin {
    pub(crate) pane: Retained<TerminalPane>,
    pub(crate) drag: Option<u64>,
}

/// Where the carry of this process that the drag `info` is came from: `None` for a drag that is not
/// one, and for one whose pane is gone.
pub(crate) fn origin(info: &ProtocolObject<dyn NSDraggingInfo>) -> Option<Origin> {
    let source = info.draggingSource()?.downcast::<CarrySource>().ok()?;
    let ivars = source.ivars();
    Some(Origin {
        pane: ivars.pane.load()?,
        drag: ivars.drag,
    })
}

/// A terminal pane took (or turned away) the drag `info`: it has no use of the files the drag
/// promised, and nobody else will ask for them (a drop is taken by one destination), so the pane
/// lets go of what it kept for them. The drag's end does it for a drag nothing took; a drop in a
/// terminal pane is ended with an operation, and without this its promises would be kept as long
/// as the pane is.
pub(crate) fn release(info: &ProtocolObject<dyn NSDraggingInfo>) {
    let Some(source) = info
        .draggingSource()
        .and_then(|source| source.downcast::<CarrySource>().ok())
    else {
        return;
    };
    let ivars = source.ivars();
    if let (Some(drag), Some(pane)) = (ivars.drag, ivars.pane.load()) {
        pane.forget_drag(drag);
    }
}

/// Begins the system's drag of `out` from `view`, under the pointer the event being handled reports:
/// the drive said it in the `input` of a left drag, and a session is begun with that event alone.
/// `false` where it cannot be begun (the event is not the person's left drag, the pane has no
/// window): the page is to be told the drag is not done.
pub(crate) fn begin(pane: &TerminalPane, out: &CarryOut, look: Look) -> bool {
    let view: &NSView = pane.view();
    let mtm = view.mtm();
    let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
        return false;
    };
    if event.r#type() != NSEventType::LeftMouseDragged || view.window().is_none() {
        return false;
    }
    let carry = out.carry.clone();
    // What the drag says of its files is kept now, with the view that says it: an application asks
    // for them after the drop, and by then the page has ended its own state of the drag. Where it
    // cannot be kept (no view runs) the files are not promised, and a terminal pane is all that
    // takes the drag.
    let kept = pane.keep_drag(out.id, out.drag, &carry);
    let names = kept
        .as_ref()
        .map_or_else(|| vec![None; carry.files.len()], |(_, names)| names.clone());
    let offer = offer(&carry, &names);
    let drag = kept.map(|(drag, _)| drag);
    let made = writers(
        &offer,
        &carry,
        pane.id(),
        pane.lookup(),
        drag.unwrap_or_default(),
    );
    let (image, size) = card(&offer.shown(&carry), look);
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let y = if view.isFlipped() {
        at.y + CARD_OFFSET
    } else {
        at.y - CARD_OFFSET - size.height
    };
    let frame = NSRect::new(NSPoint::new(at.x + CARD_OFFSET, y), size);
    // The card is the first item's picture; the others stand in the same place with none, so that
    // the system counts them and shows the one card.
    let dragged: Vec<Retained<NSDraggingItem>> = made
        .items
        .iter()
        .enumerate()
        .map(|(number, writer)| {
            let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
            // SAFETY: an `NSImage` (or nothing) is a documented dragging frame content.
            unsafe {
                item.setDraggingFrame_contents(frame, (number == 0).then_some(image.as_ref()));
            }
            item
        })
        .collect();
    let source = CarrySource::new(
        mtm,
        carry,
        pane,
        offer.goes_out(),
        drag,
        pane.view().take_left_in_front(),
    );
    SOURCE.with_borrow_mut(|held| *held = Some(source.clone()));
    // The window the drag leaves stays where it is: a press in a window behind another
    // application's waited for the button to come up to bring it forward (the view's
    // `shouldDelayWindowOrderingForEvent:`), and the window the person drags to stays in front. A
    // window already in front is not moved by it.
    NSApplication::sharedApplication(mtm).preventWindowOrdering();
    let session = view.beginDraggingSessionWithItems_event_source(
        &NSArray::from_retained_slice(&dragged),
        &event,
        ProtocolObject::from_ref(&*source),
    );
    pane.carry_promised(&session, made.delegates);
    crate::drag_board::note_drag();
    session.setAnimatesToStartingPositionsOnCancelOrFail(false);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a terminal is handed for a carry: words as they are, a path as a dropped file's is
    /// (escaped, so that one word it stays), nothing for what breaks the rule, and never a line
    /// end, which would be a second command.
    #[test]
    fn a_carry_is_entered_as_words_or_as_an_escaped_path_and_never_as_two_lines() {
        let words = Carry::text("ACM-412 Fix the login redirect https://linear.app/acm/issue/412");
        assert_eq!(
            bytes_of(&words).as_deref(),
            Some(&b"ACM-412 Fix the login redirect https://linear.app/acm/issue/412"[..]),
            "text as it is"
        );
        let path = Carry::path("/Users/ayşe/Belgeler/iki kelime (1).txt");
        assert_eq!(
            bytes_of(&path).as_deref(),
            Some("/Users/ayşe/Belgeler/iki\\ kelime\\ \\(1\\).txt ".as_bytes()),
            "a path escaped as Finder's is, a non-ASCII letter untouched, and one space after it"
        );
        assert_eq!(
            bytes_of(&Carry::path("/tmp/a b")),
            Some(b"/tmp/a\\ b ".to_vec()),
            "the words that are already escaped have no space of their own after them"
        );
        assert_eq!(
            bytes_of(&Carry::text("/tmp/a\\ b")),
            Some(b"/tmp/a\\ b".to_vec())
        );
        // The line of the files another pane's view carries is paths, and one space follows it as
        // it follows any path let go, so that the next drop is another word.
        let files =
            Carry::text("/tmp/a\\ b /tmp/c").files(vec![bt_shell_common::native_view::CarryFile {
                name: "a b".to_owned(),
                size: 1,
                media_type: None,
                folder: false,
            }]);
        assert_eq!(
            bytes_of(&files),
            Some(b"/tmp/a\\ b /tmp/c ".to_vec()),
            "the line of files is followed by a space"
        );
        for broken in [
            "",
            "two\nlines",
            "carriage\rreturn",
            "tab\there",
            "escape\u{1b}[201~",
            "end\u{3}of text",
            "separator\u{2028}line",
            "bidi\u{202e}override",
        ] {
            assert_eq!(bytes_of(&Carry::text(broken)), None, "{broken:?}");
            assert_eq!(bytes_of(&Carry::path(broken)), None, "{broken:?}");
        }
        assert_eq!(
            bytes_of(&Carry::text("a".repeat(64 << 10))).map(|b| b.len()),
            Some(64 << 10)
        );
        assert_eq!(bytes_of(&Carry::text("a".repeat((64 << 10) + 1))), None);
        // An address that is no link's refuses the whole of it, whatever the words.
        assert_eq!(
            bytes_of(&Carry::text("words").url("javascript:alert(1)")),
            None
        );
        for bytes in [&words, &path].iter().filter_map(|carry| bytes_of(carry)) {
            assert!(!bytes.contains(&b'\n') && !bytes.contains(&b'\r'));
        }
    }

    #[test]
    fn the_pasteboards_type_says_the_kind_and_the_card_holds_to_a_line_of_its_own() {
        assert_eq!(kind_word(&Carry::text("a")), "text");
        assert_eq!(kind_word(&Carry::path("/a")), "path");
        assert_eq!(carry_type().to_string(), "dev.bateri.carry");
        // A long line is cut before it is measured, at a character and not a byte.
        let long = "é".repeat(SHOWN_CHARS + 50);
        assert_eq!(shown(&long).chars().count(), SHOWN_CHARS);
        assert_eq!(shown("short"), "short");
        // The card is as wide as its words with the room each side, within a range.
        assert_eq!(card_width(0.0), CARD_NARROWEST);
        assert_eq!(card_width(100.0), 100.0 + 2.0 * CARD_PAD);
        assert_eq!(card_width(10_000.0), CARD_WIDEST);
    }

    /// The picture is the words the terminal will be entered, on one line, within a range: narrow
    /// for a few, the widest for a line that does not fit (its end is faded, not wrapped).
    #[test]
    fn the_card_is_as_wide_as_its_line_within_a_range() {
        let look = Look {
            ground: 0x101010,
            ink: 0xeeeeee,
        };
        let (_, few) = card("a", look);
        let (_, many) = card(&"w".repeat(500), look);
        let (_, some) = card("ACM-412 Fix the login redirect", look);
        for size in [few, many, some] {
            assert_eq!(size.height, CARD_HEIGHT);
        }
        assert_eq!(few.width, CARD_NARROWEST, "{few:?}");
        assert_eq!(many.width, CARD_WIDEST, "{many:?}");
        assert!(
            some.width > few.width && some.width < many.width,
            "{some:?}"
        );
    }

    fn nobody(_: MainThreadMarker, _: u64) -> Option<Retained<TerminalPane>> {
        None
    }

    fn files_carry(names: &[(&str, Option<&str>)]) -> Carry {
        let mut carry = Carry::path("/tmp/a b");
        carry.files = names
            .iter()
            .map(
                |(name, media_type)| bt_shell_common::native_view::CarryFile {
                    name: (*name).to_owned(),
                    size: 3,
                    media_type: media_type.map(str::to_owned),
                    folder: false,
                },
            )
            .collect();
        carry
    }

    /// What a drag puts on a pasteboard the system's way (`writeObjects:`), and what another
    /// application would read of it.
    fn written(carry: &Carry) -> (Retained<NSPasteboard>, Offer) {
        let names = bt_shell_common::native_view::dropped_names(&carry.files);
        let offer = offer(carry, &names);
        let made = writers(&offer, carry, 1, nobody, 7);
        let board = NSPasteboard::pasteboardWithUniqueName();
        board.clearContents();
        assert!(board.writeObjects(&NSArray::from_retained_slice(&made.items)));
        // The delegates are the pane's to keep: they live as long as the test reads the board.
        std::mem::forget(made.delegates);
        (board, offer)
    }

    fn types_of(board: &NSPasteboard) -> Vec<String> {
        board
            .types()
            .map(|types| types.iter().map(|kind| kind.to_string()).collect())
            .unwrap_or_default()
    }

    /// Files are what another application is handed, one promise each, and never the words: an
    /// application handed both makes a snippet of the words (what a path dropped on Finder was).
    /// The kind is on the board once however many files there are, because the board's string of
    /// a type is every item's put together and the kind is one word.
    #[test]
    fn a_carry_that_says_files_is_handed_to_other_applications_as_promises_and_never_as_words() {
        let carry = files_carry(&[("a.txt", Some("text/plain")), ("b.png", Some("image/png"))]);
        let (board, offer) = written(&carry);
        assert!(offer.goes_out());
        let types = types_of(&board);
        for words in ["public.utf8-plain-text", "public.url", "public.file-url"] {
            assert!(
                !types.iter().any(|kind| kind == words),
                "{words}: {types:?}"
            );
        }
        assert!(
            types.iter().any(|kind| kind == "dev.bateri.carry"),
            "a terminal pane takes the drag by it: {types:?}"
        );
        assert!(
            types.iter().any(|kind| kind.contains("promise")),
            "the promises themselves: {types:?}"
        );
        assert_eq!(board.pasteboardItems().map(|items| items.len()), Some(2));
        assert_eq!(
            board
                .stringForType(carry_type())
                .map(|kind| kind.to_string()),
            Some("path".to_owned()),
            "one word, whatever the count"
        );
    }

    #[test]
    fn a_carry_that_says_no_files_is_handed_as_its_words_and_its_address() {
        let mut carry = Carry::text("ACM-412 Fix the login redirect");
        carry.url = Some("https://linear.app/acm/issue/412".to_owned());
        let (board, offer) = written(&carry);
        assert!(offer.goes_out());
        let types = types_of(&board);
        assert!(
            types.iter().any(|kind| kind == "public.utf8-plain-text"),
            "{types:?}"
        );
        assert!(types.iter().any(|kind| kind == "public.url"), "{types:?}");
        // SAFETY: AppKit's pasteboard type constant (an extern static).
        let words = board.stringForType(unsafe { NSPasteboardTypeString });
        assert_eq!(
            words.map(|words| words.to_string()),
            Some("ACM-412 Fix the login redirect".to_owned())
        );
        assert_eq!(
            board
                .stringForType(carry_type())
                .map(|kind| kind.to_string()),
            Some("text".to_owned())
        );
    }

    /// A path that says no files is words, as it always was: the host never reads a path, so it is
    /// not told a folder from a file.
    #[test]
    fn a_path_that_says_no_files_is_handed_as_words_as_it_always_was() {
        let carry = Carry::path("/Users/a/doc.txt");
        let (board, offer) = written(&carry);
        assert!(offer.goes_out());
        let types = types_of(&board);
        assert!(
            types.iter().any(|kind| kind == "public.utf8-plain-text"),
            "{types:?}"
        );
        assert_eq!(
            board
                .stringForType(carry_type())
                .map(|kind| kind.to_string()),
            Some("path".to_owned()),
            "a terminal pane still escapes it as a dropped file's"
        );
    }

    /// A carry that says files none of which can be written has no words to fall back on, and
    /// no other application is handed anything: a terminal pane takes it.
    #[test]
    fn a_carry_whose_files_cannot_be_named_is_for_a_terminal_pane_alone() {
        let carry = files_carry(&[("..", None)]);
        let (board, offer) = written(&carry);
        assert!(!offer.goes_out());
        assert_eq!(types_of(&board), vec!["dev.bateri.carry".to_owned()]);
        assert_eq!(
            operations(offer.goes_out(), NSDraggingContext::OutsideApplication),
            NSDragOperation::None,
            "no other application takes it"
        );
        assert_eq!(
            operations(offer.goes_out(), NSDraggingContext::WithinApplication),
            NSDragOperation::Copy | NSDragOperation::Move,
            "a pane of the application does, as a copy or as a move"
        );
        assert_eq!(
            operations(true, NSDraggingContext::OutsideApplication),
            NSDragOperation::Copy
        );
    }

    /// The card shows the names the files will be written under, the same the delegates promise.
    #[test]
    fn the_card_shows_the_names_the_files_are_promised_under() {
        let carry = files_carry(&[("a/b/report.pdf", None), ("REPORT.PDF", None)]);
        let (_, offer) = written(&carry);
        assert_eq!(offer.shown(&carry), "report.pdf, REPORT 2.PDF");
    }
}
