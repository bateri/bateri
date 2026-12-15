//! **⌘-dragging a remote link to Finder**: the drag is a
//! file promise (`NSFilePromiseProvider`), and the promise is kept by a
//! download into the transfer queue's **Finder lane**, which never waits.
//!
//! The flow, one hop per thread:
//!
//! 1. **Main** ([`begin_drag`], from the view's `Drag::Link`): the provider (the
//!    remote name's content type, `public.folder` for a folder), a drag image
//!    (the system icon of that type and the name) and the drag session; the view
//!    is the source (`NSDraggingSource`, Copy only). The delegate
//!    ([`FilePromise`]) is weak in the provider, so the pane keeps it
//!    ([`FinderDrops::promises`]) until Finder asks for the file or the drag
//!    ends with no drop.
//! 2. **The delegate's own operation queue** (`writePromiseToURL:`): the
//!    completion handler is copied into a [`Promised`] — called **exactly
//!    once**, by construction: [`Promised::finish`] or, if it is dropped
//!    unfinished on any path (the pane closed, the session ended, the queue
//!    refused), its `Drop` with `NSUserCancelledError`. The callback returns at
//!    once and hops to the main queue. A background queue and not the main one:
//!    AppKit may wait on the delivering thread for the handler, and the work
//!    behind it needs the main thread.
//! 3. **Main** ([`TerminalPane::finder_write`]) → **the helper's worker** (a fresh
//!    `Query::Count`: a folder's files and bytes are the bar's and the
//!    `NSProgress`'s total) → **main** ([`TerminalPane::finder_counted`]): the
//!    download enters the Finder lane under `Conflict::Replace` — Finder chose
//!    the destination and its name, so no conflict rule applies — and its
//!    progress is published on the destination URL (`NSProgress`, kind file,
//!    downloading; Finder's cancel button stops the item).
//! 4. **The stream thread** (`uploader`'s `spawn_transfer`) writes into a hidden
//!    temporary folder next to the destination and renames at the end
//!    (`download::transfer`): a cancel or an error deletes it, so nothing half
//!    written is left where Finder looks. The item's end finishes the promise
//!    ([`TerminalPane::finder_finished`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use bt_core::HostMark;
use bt_shell_common::kablo::served::Served;
use bt_shell_common::native_view::{
    Carry, Drags, Ending, Id, Settle, Tree, Watch, give_up_place, place_dropped,
    place_dropped_folder, place_relayed_folder,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::Message as _;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ProtocolObject};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_app_kit::{
    NSDragOperation, NSDraggingItem, NSDraggingSession, NSEvent, NSFilePromiseProvider,
    NSFilePromiseProviderDelegate, NSFont, NSImage, NSImageView, NSLineBreakMode, NSTextAlignment,
    NSTextField, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSCocoaErrorDomain, NSDictionary, NSError, NSErrorUserInfoKey,
    NSLocalizedDescriptionKey, NSObject, NSObjectProtocol, NSOperationQueue, NSPoint, NSProgress,
    NSProgressFileOperationKindDownloading, NSProgressKindFile, NSRect, NSSize, NSString, NSURL,
    NSUserCancelledError,
};

use crate::download::Conflict;
use crate::pane::{PaneLookup, TerminalPane};
use crate::password_sheet::Job as SheetJob;
use crate::remote_files::{self, RemoteEntry};
use crate::remote_helper::{Answer, Dial, Query, Request};
use crate::upload::{Job, Lane, Outcome, Shared};
use crate::uploader::Confirmed;
use crate::view::BateriView;

/// `NSFileWriteUnknownError`: a failed download's error code — the text says why.
const WRITE_FAILED: isize = 512;

/// The drag image's icon edge (points): Finder's own list-drag size. A design
/// constant.
const ICON: f64 = 48.0;

/// The drag image's widest label (points); a longer name is shortened in the
/// middle, like Finder's.
const LABEL_MAX: f64 = 220.0;

/// A file promise's completion handler, called **exactly once**: by
/// [`Promised::finish`], or — on every path that drops it unfinished — by its
/// `Drop` with `NSUserCancelledError`, so a promise can never be left hanging
/// in Finder.
pub(crate) struct Promised(Option<RcBlock<dyn Fn(*mut NSError)>>);

// SAFETY: the block is AppKit's completion handler copied to the heap: Apple's
// file promise handlers may be called from any thread (the delegate's operation
// queue is a background one by design), and only ownership moves across threads
// — the block is called once, from one thread, and released after.
unsafe impl Send for Promised {}

impl Promised {
    /// Fulfils the promise (`Ok`) or fails it with the reason Finder shows
    /// (`Err`). A cancel goes through [`Promised::cancel`].
    pub(crate) fn finish(mut self, result: Result<(), String>) {
        if let Some(handler) = self.0.take() {
            match result {
                Ok(()) => handler.call((std::ptr::null_mut(),)),
                Err(reason) => call_with(&handler, &failure(&reason)),
            }
        }
    }

    /// Fails the promise as cancelled by the user (Finder removes its placeholder
    /// quietly). The same as dropping it; named for the call sites that mean it.
    pub(crate) fn cancel(self) {
        drop(self);
    }
}

impl Drop for Promised {
    fn drop(&mut self) {
        if let Some(handler) = self.0.take() {
            call_with(&handler, &cancelled());
        }
    }
}

fn call_with(handler: &RcBlock<dyn Fn(*mut NSError)>, error: &NSError) {
    // The handler takes a nullable `NSError *` it does not consume; `error`
    // outlives the call.
    handler.call((std::ptr::from_ref(error).cast_mut(),));
}

/// `NSUserCancelledError` in the Cocoa domain.
fn cancelled() -> Retained<NSError> {
    // SAFETY: a Foundation domain constant, a Foundation code, no user info.
    unsafe {
        NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, NSUserCancelledError, None)
    }
}

/// A write failure whose localized description is `reason`.
fn failure(reason: &str) -> Retained<NSError> {
    let text = NSString::from_str(reason);
    // SAFETY: a Foundation key constant.
    let key: &NSErrorUserInfoKey = unsafe { NSLocalizedDescriptionKey };
    let info =
        NSDictionary::<NSErrorUserInfoKey, AnyObject>::from_slices(&[key], &[&*text as &AnyObject]);
    // SAFETY: `NSLocalizedDescriptionKey`'s documented value is a string.
    unsafe { NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, WRITE_FAILED, Some(&info)) }
}

/// Where the promised file comes from.
#[derive(Clone)]
enum Source {
    /// A remote item, downloaded by the helper.
    Remote {
        /// The remote session's generation at the drag (a later session's helper
        /// must not be asked about this one's path).
        command: u64,
        /// The remote absolute path.
        remote: String,
    },
    /// A file of a program's view that a drag out of it carries ([`crate::carry`]): the drag the
    /// pane kept ([`TerminalPane::keep_drag`]) and which of its files it is. The program writes
    /// it.
    Carried { drag: u64, index: usize },
}

/// What a promise delegate knows: the pane that owns the drag, where the file comes
/// from and what it is called.
pub(crate) struct PromiseIvars {
    pane: u64,
    lookup: PaneLookup,
    source: Source,
    /// The promised file's name.
    name: String,
    /// The background queue the write callback arrives on.
    queue: Retained<NSOperationQueue>,
    /// Whether Finder asked for the file: the pane stops keeping the delegate.
    asked: AtomicBool,
    /// Whether the pane has let the promise go ([`Kept`]): what is asked of it from then on is
    /// cancelled.
    retired: AtomicBool,
}

define_class!(
    // SAFETY: NSObject subclassing has no requirements; `FilePromise` does not
    // implement `Drop`. Not `MainThreadOnly`: the write callback arrives on the
    // delegate's own background queue and touches only `Send` data and the
    // atomic flag there.
    #[unsafe(super(NSObject))]
    #[name = "BateriFilePromise"]
    #[ivars = PromiseIvars]
    pub(crate) struct FilePromise;

    unsafe impl NSObjectProtocol for FilePromise {}

    unsafe impl NSFilePromiseProviderDelegate for FilePromise {
        /// The promised item's name: the remote name (Finder may still pick
        /// another one next to an existing item; the write takes its URL).
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn file_name(
            &self,
            _provider: &NSFilePromiseProvider,
            _file_type: &NSString,
        ) -> Retained<NSString> {
            NSString::from_str(&self.ivars().name)
        }

        /// Finder wants the item at `url`: the handler is kept (exactly once,
        /// [`Promised`]) and the work hops to the main queue. Returns at once.
        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write_promise(
            &self,
            _provider: &NSFilePromiseProvider,
            url: &NSURL,
            completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let promised = Promised(Some(completion_handler.copy()));
            let ivars = self.ivars();
            if ivars.retired.load(Ordering::Acquire) {
                // The pane has let the promise go (nobody was to ask any more): an application that
                // asks now is told it was cancelled, as it is where the pane itself is gone.
                promised.cancel();
                return;
            }
            ivars.asked.store(true, Ordering::Release);
            let Some(landing) = url.to_file_path() else {
                promised.finish(Err("The destination is not a folder on this Mac.".into()));
                return;
            };
            let (id, lookup, source) = (ivars.pane, ivars.lookup, ivars.source.clone());
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                match (lookup(mtm, id), source) {
                    (Some(pane), Source::Remote { command, remote }) => {
                        pane.finder_write(command, remote, landing, promised);
                    }
                    (Some(pane), Source::Carried { drag, index }) => {
                        pane.deliver_dropped(drag, index, landing, promised);
                    }
                    // The pane closed: the promise is cancelled (`Promised`'s drop).
                    (None, _) => promised.cancel(),
                }
            });
        }

        /// The write's queue: a background one ([`FilePromise`]'s module doc).
        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn operation_queue(&self, _provider: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            self.ivars().queue.clone()
        }
    }
);

impl FilePromise {
    fn new(
        pane: u64,
        lookup: PaneLookup,
        command: u64,
        remote: String,
        name: String,
    ) -> Retained<Self> {
        Self::with(
            pane,
            lookup,
            Source::Remote { command, remote },
            name,
            promise_queue(),
        )
    }

    /// The promise of the file `index` of the drag `drag` the pane kept, under `name`. The drag's
    /// files share `queue` ([`promise_queue`]): one queue a drag, not one a file.
    pub(crate) fn carried(
        pane: u64,
        lookup: PaneLookup,
        drag: u64,
        index: usize,
        name: String,
        queue: &Retained<NSOperationQueue>,
    ) -> Retained<Self> {
        Self::with(
            pane,
            lookup,
            Source::Carried { drag, index },
            name,
            queue.clone(),
        )
    }

    /// The drag of a program's view this promise is a file of, if it is one.
    fn drag(&self) -> Option<u64> {
        match self.ivars().source {
            Source::Carried { drag, .. } => Some(drag),
            Source::Remote { .. } => None,
        }
    }

    fn with(
        pane: u64,
        lookup: PaneLookup,
        source: Source,
        name: String,
        queue: Retained<NSOperationQueue>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(PromiseIvars {
            pane,
            lookup,
            source,
            name,
            queue,
            asked: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        });
        // SAFETY: NSObject's `init` takes no arguments and the ivars are set.
        unsafe { msg_send![super(this), init] }
    }

    fn asked(&self) -> bool {
        self.ivars().asked.load(Ordering::Acquire)
    }

    /// The pane lets the promise go: what is asked of it after is cancelled ([`Kept`]).
    fn retire(&self) {
        self.ivars().retired.store(true, Ordering::Release);
    }
}

thread_local! {
    /// The delegates the panes have let go of that the drag pasteboard may still hold the providers
    /// of: kept until the next drag of ours is begun, which writes the pasteboard over ([`Kept`]).
    static LEFT: RefCell<Vec<Retained<FilePromise>>> = const { RefCell::new(Vec::new()) };
}

/// A promise's delegate as a pane keeps it. The provider holds its delegate **weakly** and stays on
/// the drag pasteboard after the drag, which a finished drag does not clear: where the pane lets the
/// delegate go (the drag ended with no drop, a terminal took it, Finder has asked, the pane closed)
/// the provider is left without one. AppKit resolves the promises of every pasteboard the process
/// owns when it quits, before `applicationWillTerminate:`, and a provider without a delegate has no
/// file name to give: `-[NSPasteboardItem setString:forType:]` is handed nothing and raises out of
/// `terminate:`, which ends the quit with `AppDelegate::shutdown` never run (the session not saved,
/// the quit not marked clean). So a delegate the pane lets go of is **retired** (an application that
/// asks for the file after is told it was cancelled) and kept, small as it is, until the next drag of
/// ours writes the pasteboard over ([`next_drag`]): the provider is never without one. The pasteboard
/// is not touched, and not the person's to be cleared at a quit.
pub(crate) struct Kept(Option<Retained<FilePromise>>);

impl Kept {
    pub(crate) fn new(delegate: Retained<FilePromise>) -> Self {
        Self(Some(delegate))
    }
}

impl Deref for Kept {
    type Target = FilePromise;

    fn deref(&self) -> &FilePromise {
        self.0.as_deref().expect("kept until it is dropped")
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(delegate) = self.0.take() {
            delegate.retire();
            // Not a thread whose locals are gone: the delegate is let go with them then, and that
            // is at the end of the process.
            let _ = LEFT.try_with(|left| left.borrow_mut().push(delegate));
        }
    }
}

/// A drag of ours has begun and written the drag pasteboard over: the providers of the drags before
/// are gone from it, and the delegates [`Kept`] held for them are let go.
pub(crate) fn next_drag() {
    let before = LEFT.take();
    drop(before);
}

/// A promise on `board` whose pane has let go of it, as a drag that ended with no drop leaves it on
/// the drag pasteboard. Only for `tests/terminate.rs`.
pub(crate) fn let_go_on(board: &objc2_app_kit::NSPasteboard) {
    use objc2_app_kit::NSPasteboardWriting;
    use objc2_foundation::NSArray;

    let delegate = FilePromise::carried(
        0,
        |_, _| None,
        0,
        0,
        "promised.txt".to_owned(),
        &promise_queue(),
    );
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &NSString::from_str("public.plain-text"),
        ProtocolObject::from_ref(&*delegate),
    );
    let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
        ProtocolObject::from_retained(provider);
    board.clearContents();
    assert!(board.writeObjects(&NSArray::from_retained_slice(&[writer])));
    drop(Kept::new(delegate));
}

/// The background queue a drag's promises are written on ([`FilePromise`]'s module doc).
pub(crate) fn promise_queue() -> Retained<NSOperationQueue> {
    let queue = NSOperationQueue::new();
    queue.setName(Some(&NSString::from_str("bateri file promise")));
    queue
}

/// A Finder download in flight: the promise to fulfil and its published
/// progress.
struct FinderDrop {
    promised: Option<Promised>,
    progress: Retained<NSProgress>,
    /// The queue item, once it started (`spawn_transfer`).
    item: Option<u64>,
    shared: Option<Arc<Shared>>,
    /// The place of a folder a program builds for the application that asked for it, if that is
    /// what this is: Finder's cancel gives it up. Its promise is [`Settle`]'s, not `promised`.
    place: Option<String>,
}

impl Drop for FinderDrop {
    fn drop(&mut self) {
        self.progress.unpublish();
        // An unfinished promise is cancelled by `Promised`'s own drop.
    }
}

/// The pane's file promises: the delegates it keeps alive (the provider holds
/// them weakly) and the downloads that will fulfil them.
#[derive(Default)]
pub(crate) struct FinderDrops {
    /// One per drag session until Finder asks for the item or the drag ends with
    /// no drop. A list, not one slot: two quick drags must both survive until
    /// asked.
    promises: Vec<(Retained<NSDraggingSession>, Kept)>,
    /// By destination path (the item's `job.landing()`).
    drops: HashMap<PathBuf, FinderDrop>,
    /// The files of the drags out of a program's view, kept until the applications they were let
    /// go on have asked for them ([`TerminalPane::keep_drag`]).
    drags: Drags,
}

impl FinderDrops {
    /// The drags of the program's views that were begun in the pane ([`Drags`]).
    pub(crate) fn drags(&self) -> &Drags {
        &self.drags
    }

    /// The same, to be changed.
    pub(crate) fn drags_mut(&mut self) -> &mut Drags {
        &mut self.drags
    }
}

/// How long the program is given to send a file an application is waiting for: while it sends
/// nothing for this long (it has not begun, or it has stopped), the place is given up and the
/// application is told the file could not be written. A program that sends is not cut off, however
/// long the file is.
const SILENCE: Duration = Duration::from_secs(30);

/// The remote name's content type identifier: `public.folder` for a folder,
/// the extension's type for a file (`public.data` when it has none known).
/// Read through the runtime (`AnyClass::get`) — no `UTType` flag.
fn content_type(name: &str, dir: bool) -> Retained<NSString> {
    let fallback = || NSString::from_str(if dir { "public.folder" } else { "public.data" });
    if dir {
        return fallback();
    }
    let (Some(ext), Some(class)) = (
        Path::new(name).extension().and_then(|ext| ext.to_str()),
        AnyClass::get(c"UTType"),
    ) else {
        return fallback();
    };
    // SAFETY: `+[UTType typeWithFilenameExtension:]` takes an `NSString` and
    // returns a nullable `UTType`; `-identifier` returns an `NSString`.
    unsafe {
        let ty: Option<Retained<AnyObject>> =
            msg_send![class, typeWithFilenameExtension: &*NSString::from_str(ext)];
        match ty {
            Some(ty) => msg_send![&*ty, identifier],
            None => fallback(),
        }
    }
}

/// The content type identifier of a folder a view carries: `public.folder`, whatever the name.
pub(crate) fn folder_type() -> Retained<NSString> {
    content_type("", true)
}

/// The content type identifier of a file a view carries: the type the view said (a MIME type), and
/// else what the name's extension says ([`content_type`]). A type the system does not know, or one
/// that is not a file's (a folder, a type with no data), is the name's: the view's word is not
/// trusted to choose what Finder does with the file.
pub(crate) fn content_type_of(media_type: Option<&str>, name: &str) -> Retained<NSString> {
    let by_name = || content_type(name, false);
    let (Some(media), Some(class)) = (media_type, AnyClass::get(c"UTType")) else {
        return by_name();
    };
    // SAFETY: `+[UTType typeWithMIMEType:]` takes an `NSString` and returns a nullable `UTType`;
    // `-identifier` returns an `NSString`; `-conformsToType:` takes a `UTType` and answers a
    // `BOOL`, `-isDynamic` answers a `BOOL`, and `+[UTType typeWithIdentifier:]` returns a
    // nullable `UTType`.
    unsafe {
        let ty: Option<Retained<AnyObject>> =
            msg_send![class, typeWithMIMEType: &*NSString::from_str(media)];
        let Some(ty) = ty else {
            return by_name();
        };
        let data: Option<Retained<AnyObject>> =
            msg_send![class, typeWithIdentifier: &*NSString::from_str("public.data")];
        let is_data = data.is_some_and(|data| {
            let conforms: Bool = msg_send![&*ty, conformsToType: &*data];
            conforms.as_bool()
        });
        // The system makes a dynamic type of a MIME type it does not know: that is not a type.
        let dynamic: Bool = msg_send![&*ty, isDynamic];
        if is_data && !dynamic.as_bool() {
            msg_send![&*ty, identifier]
        } else {
            by_name()
        }
    }
}

/// The system icon of the content type `identifier`.
fn icon(identifier: &NSString) -> Option<Retained<NSImage>> {
    let class = AnyClass::get(c"UTType")?;
    // SAFETY: `+[UTType typeWithIdentifier:]` takes an `NSString` and returns a
    // nullable `UTType`; `-[NSWorkspace iconForContentType:]` takes a `UTType`
    // and returns an `NSImage`.
    unsafe {
        let ty: Option<Retained<AnyObject>> = msg_send![class, typeWithIdentifier: identifier];
        let ty = ty?;
        msg_send![&*NSWorkspace::sharedWorkspace(), iconForContentType: &*ty]
    }
}

/// The drag image: the type's icon with the name below it (Finder's look). A
/// throwaway view rendered to PDF — only headers already on.
fn drag_image(
    mtm: MainThreadMarker,
    identifier: &NSString,
    name: &str,
) -> Option<Retained<NSImage>> {
    let icon = icon(identifier)?;
    let label = NSTextField::labelWithString(&NSString::from_str(name), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize(12.0)));
    label.setAlignment(NSTextAlignment::Center);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    let fit = label.fittingSize();
    let width = fit.width.clamp(ICON, LABEL_MAX).ceil();
    let label_h = fit.height.ceil();
    let gap = 2.0;
    let size = NSSize::new(width, ICON + gap + label_h);
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), size);
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
    let picture = NSImageView::imageViewWithImage(&icon, mtm);
    picture.setFrame(NSRect::new(
        NSPoint::new((width - ICON) / 2.0, label_h + gap),
        NSSize::new(ICON, ICON),
    ));
    label.setFrame(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(width, label_h),
    ));
    view.addSubview(&picture);
    view.addSubview(&label);
    let data = view.dataWithPDFInsideRect(frame);
    NSImage::initWithData(NSImage::alloc(), &data).or(Some(icon))
}

/// `Drag::Link` on the remote path `remote` (`entry`: what the hover found): the
/// file promise drag from `view`. A beep-free no-op if the pane or the
/// remote session is gone — the gesture simply does nothing.
pub(crate) fn begin_drag(view: &BateriView, event: &NSEvent, remote: String, entry: &RemoteEntry) {
    let Some(pane) = view.pane() else {
        return;
    };
    let Some((command, ..)) = pane.server_target() else {
        return;
    };
    let Some(name) = remote_files::split_remote(&remote).map(|(_, name)| name.to_owned()) else {
        return;
    };
    let dir = matches!(entry, RemoteEntry::Dir(_));
    let identifier = content_type(&name, dir);
    let delegate = FilePromise::new(pane.id(), pane.lookup(), command, remote, name.clone());
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &identifier,
        ProtocolObject::from_ref(&*delegate),
    );
    let item = NSDraggingItem::initWithPasteboardWriter(
        NSDraggingItem::alloc(),
        ProtocolObject::from_ref(&*provider),
    );
    let mtm = view.mtm();
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let image = drag_image(mtm, &identifier, &name);
    let size = image
        .as_ref()
        .map_or(NSSize::new(ICON, ICON), |image| image.size());
    // Centred on the pointer, the icon's middle under it. The frame is set even
    // without an image: an item with no dragging frame has no place to start.
    let frame = NSRect::new(
        NSPoint::new(at.x - size.width / 2.0, at.y - ICON / 2.0),
        size,
    );
    // SAFETY: an `NSImage` (or nothing) is a documented dragging frame content.
    unsafe { item.setDraggingFrame_contents(frame, image.as_deref().map(|image| image.as_ref())) };
    let session = view.beginDraggingSessionWithItems_event_source(
        &NSArray::from_retained_slice(&[item]),
        event,
        ProtocolObject::from_ref(view),
    );
    // The pasteboard is written over: the providers of the drags before are gone from it.
    next_drag();
    pane.finder_drops()
        .borrow_mut()
        .promises
        .push((session, Kept::new(delegate)));
}

impl TerminalPane {
    /// A drag out of a program's view with files begins: the terminal keeps what it says of them
    /// (which view carried them, from which element, and under what names), and answers with the
    /// number the drag is kept under and the names ([`Drags::begin`]). `None` where there is
    /// nothing to keep: the drag has no files, or no view runs.
    pub(crate) fn keep_drag(
        &self,
        element: Id,
        page_drag: u64,
        carry: &Carry,
    ) -> Option<(u64, Vec<Option<String>>)> {
        if carry.files.is_empty() {
            return None;
        }
        let view = self.session()?.view_id()?;
        let (kept, evicted) = {
            let mut drops = self.finder_drops().borrow_mut();
            let kept = drops.drags.begin(view, element, page_drag, carry);
            (kept, drops.drags.take_evicted())
        };
        // The drags that were let go of for want of room are asked of no more: nor are their delegates kept.
        for drag in evicted {
            self.forget_drag(drag);
        }
        Some(kept)
    }

    /// Nobody will ask for the files of the drag `drag`: it ended with nothing taking it, or a
    /// terminal pane took it (which has no use of them). What was kept of it, and its delegates,
    /// are let go.
    pub(crate) fn forget_drag(&self, drag: u64) {
        let gone: Vec<_> = {
            let mut drops = self.finder_drops().borrow_mut();
            drops.drags.forget(drag);
            let (gone, kept) = std::mem::take(&mut drops.promises)
                .into_iter()
                .partition(|(_, promise)| promise.drag() == Some(drag));
            drops.promises = kept;
            gone
        };
        drop(gone);
    }

    /// The promises of a drag out of a program's view, which the system's session `session` is
    /// carrying: kept until the applications ask for the files or the drag ends with no drop.
    pub(crate) fn carry_promised(&self, session: &NSDraggingSession, delegates: Vec<Kept>) {
        let mut drops = self.finder_drops().borrow_mut();
        drops.promises.extend(
            delegates
                .into_iter()
                .map(|delegate| (session.retain(), delegate)),
        );
        // The pasteboard is written over: the providers of the drags before are gone from it.
        next_drag();
    }

    /// An application asks for the file `index` of the drag `drag`, to be written at `landing`
    /// (main thread): a place is made for it in the view that carried it ([`place_dropped`]) and
    /// the page is told, which passes it to its program. The program writes the bytes; the promise
    /// is kept when the file has its name, and fails or is cancelled where it cannot be
    /// (`promised` is ended exactly once, by [`Settle`]). Where it is a **folder** the place is
    /// the folder's ([`place_dropped_folder`]): the program builds the tree beside `landing` and the
    /// promise is kept when the tree has its name, and Finder is shown a bar that does not know how
    /// long it is, with the cancel that gives the place up.
    pub(crate) fn deliver_dropped(
        &self,
        drag: u64,
        index: usize,
        landing: PathBuf,
        promised: Promised,
    ) {
        self.release_asked();
        // Whether it is a folder, said once the drag has been asked: a folder's bar is taken down
        // when its promise ends, on whichever thread that is.
        let folder = Arc::new(AtomicBool::new(false));
        let (id, lookup, at) = (self.id(), self.lookup(), landing.clone());
        let settle = Settle::new({
            let folder = Arc::clone(&folder);
            move |ending| {
                match ending {
                    Ending::Done => promised.finish(Ok(())),
                    Ending::Failed(reason) => promised.finish(Err(reason)),
                    Ending::Cancelled => promised.cancel(),
                }
                if folder.load(Ordering::Acquire) {
                    DispatchQueue::main().exec_async(move || {
                        // audit: a block running on the main queue is by definition on the main thread.
                        let mtm =
                            MainThreadMarker::new().expect("the main queue is the main thread");
                        if let Some(pane) = lookup(mtm, id) {
                            pane.finder_folder_ended(&at);
                        }
                    });
                }
            }
        });
        let asked = self.finder_drops().borrow_mut().drags.ask(drag, index);
        let wanted = match asked {
            Ok(wanted) => wanted,
            Err(refusal) => {
                settle.end(Ending::Failed(refusal.reason().to_owned()));
                return;
            }
        };
        let (Some(session), Some(files)) = (self.session(), self.view_files()) else {
            settle.end(Ending::Failed(
                "The view that carried the file has ended.".to_owned(),
            ));
            return;
        };
        // The name the file is written under is the one the page is told: Finder may have landed it
        // under another than the one it was promised under.
        let written = landing
            .file_name()
            .and_then(|name| name.to_str())
            .map_or_else(|| wanted.name.clone(), str::to_owned);
        folder.store(wanted.folder, Ordering::Release);
        let shown_at = landing.clone();
        let saving = if wanted.folder {
            place_dropped_folder(session, &files, wanted.view, &written, landing, settle)
        } else {
            place_dropped(
                session,
                &files,
                wanted.view,
                &written,
                landing,
                wanted.size,
                settle,
            )
        };
        let handle = saving.as_ref().map(|saving| saving.handle.clone());
        // Finder shows the folder coming, and may cancel it: the bar is the pane's, kept until the
        // promise ends ([`Self::finder_folder_ended`]).
        if wanted.folder
            && let Some(handle) = &handle
        {
            let progress = self.finder_progress_for(&shown_at, None);
            let stale = self.finder_drops().borrow_mut().drops.insert(
                shown_at,
                FinderDrop {
                    promised: None,
                    progress,
                    item: None,
                    shared: None,
                    place: Some(handle.clone()),
                },
            );
            drop(stale);
        }
        // The page is told only where the view that carried the file is the one that runs: a
        // view that was begun in its place is not the page that asked for the drag.
        let same = session.view_id() == Some(wanted.view);
        // Told is told: a page that is up but has no handle to be told by (it is being made) has heard nothing.
        let heard = std::cell::Cell::new(false);
        let told = same && {
            let (element, page_drag, index) = (wanted.element, wanted.page_drag, wanted.index);
            self.page_touch(|page| {
                page.page().delivering(element, page_drag, index, saving);
                heard.set(true);
            }) && heard.get()
        };
        let Some(handle) = handle else {
            return;
        };
        if told {
            self.watch_delivery(handle, 0);
        } else {
            // A place nobody was told of is nobody's to write.
            give_up_place(session, &files, &handle, Ending::Cancelled);
        }
    }

    /// A pane of the terminal that the drag `drag` was let go on reads the file `index` of it, which
    /// the program of this pane (the one that carried it) writes to `landing`: the same place an
    /// application's ask makes ([`Self::deliver_dropped`]), with the page told the asker is a pane
    /// of this application (it shows no transfer of its own), and `settle` ended exactly once, on
    /// whichever thread it comes, with how the place ended (a [`Settle::streamed`] promise tells
    /// the pane that reads what is written as it comes). A folder is a place its program builds
    /// the tree in (§8.12), as for an application. The handle of the place, where it was made:
    /// what [`give_up_place`] gives up.
    pub(crate) fn deliver_to_pane(
        &self,
        drag: u64,
        index: usize,
        landing: PathBuf,
        settle: Settle,
    ) -> Option<String> {
        self.deliver_to_pane_as(drag, index, landing, settle, None, true)
    }

    /// As [`Self::deliver_to_pane`] for a copy that is fetched for **Finder** to paste
    /// ([`crate::pane_offer`]): nobody of this application reads it as it is written, and the page
    /// shows the transfer as its own (its strip says it is got for Finder, and Stop gives it up).
    pub(crate) fn deliver_for_finder(
        &self,
        drag: u64,
        index: usize,
        landing: PathBuf,
        settle: Settle,
    ) -> Option<String> {
        self.deliver_to_pane_as(drag, index, landing, settle, None, false)
    }

    /// As [`Self::deliver_to_pane`] for a **folder** the pane that is given it lists and reads as it is
    /// built, by `tree` ([`bt_shell_common::native_view::Tree`]): nothing is named, and the files
    /// are in the tree's folder, `landing` being only where its hidden folder is made. The promise is
    /// ended when the program says the folder is whole, and the tree is then told of it.
    pub(crate) fn deliver_relayed_folder(
        &self,
        drag: u64,
        index: usize,
        landing: PathBuf,
        tree: Arc<Tree>,
        settle: Settle,
    ) -> Option<String> {
        self.deliver_to_pane_as(drag, index, landing, settle, Some(tree), true)
    }

    fn deliver_to_pane_as(
        &self,
        drag: u64,
        index: usize,
        landing: PathBuf,
        settle: Settle,
        tree: Option<Arc<Tree>>,
        for_pane: bool,
    ) -> Option<String> {
        // A pane of this terminal asks as often as it likes: a copy is pasted any number of times, as it is in
        // Finder, and each paste is a fetch of its own. What an application asks for is asked for once.
        let asked = self.finder_drops().borrow().drags().peek(drag, index);
        let wanted = match asked {
            Ok(wanted) => wanted,
            Err(refusal) => {
                settle.end(Ending::Failed(refusal.reason().to_owned()));
                return None;
            }
        };
        let (Some(session), Some(files)) = (self.session(), self.view_files()) else {
            settle.end(Ending::Failed(
                "The view that carried the file has ended.".to_owned(),
            ));
            return None;
        };
        let written = landing
            .file_name()
            .and_then(|name| name.to_str())
            .map_or_else(|| wanted.name.clone(), str::to_owned);
        // A folder is the place its program builds the tree in, as for an application.
        let saving = if wanted.folder {
            match tree {
                Some(tree) => place_relayed_folder(
                    session,
                    &files,
                    wanted.view,
                    &written,
                    landing,
                    settle,
                    tree,
                ),
                None => {
                    place_dropped_folder(session, &files, wanted.view, &written, landing, settle)
                }
            }
        } else {
            place_dropped(
                session,
                &files,
                wanted.view,
                &written,
                landing,
                wanted.size,
                settle,
            )
        };
        let handle = saving.as_ref().map(|saving| saving.handle.clone());
        let same = session.view_id() == Some(wanted.view);
        let heard = std::cell::Cell::new(false);
        let told = same && {
            let (element, page_drag, index) = (wanted.element, wanted.page_drag, wanted.index);
            self.page_touch(|page| {
                page.page()
                    .delivering_to(element, page_drag, index, saving, for_pane);
                heard.set(true);
            }) && heard.get()
        };
        let handle = handle?;
        if told {
            self.watch_delivery(handle.clone(), 0);
            Some(handle)
        } else {
            give_up_place(session, &files, &handle, Ending::Cancelled);
            None
        }
    }

    /// The place `handle` names, which a pane's read of a file asked this pane's program to write, is
    /// given up (the pane that reads let go of the file): the program is told it is no longer
    /// wanted and what it wrote is thrown away.
    pub(crate) fn give_up_delivery(&self, handle: &str) {
        if let (Some(session), Some(files)) = (self.session(), self.view_files()) {
            give_up_place(session, &files, handle, Ending::Cancelled);
        }
    }

    /// Looks at the place `handle` names again after [`SILENCE`], with the count of what the
    /// program had begun for it when the look before was taken.
    fn watch_delivery(&self, handle: String, seen: u64) {
        let (id, lookup) = (self.id(), self.lookup());
        let Ok(when) = DispatchTime::try_from(SILENCE) else {
            return;
        };
        // The error arm is not represented today (same rationale as the link's clock): the place
        // then waits for the view's end or the pane's.
        let _ = DispatchQueue::main().after(when, move || {
            // audit: a block running on the main queue is by definition on the main thread.
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
            if let Some(pane) = lookup(mtm, id) {
                pane.delivery_overdue(&handle, seen);
            }
        });
    }

    /// The program has sent nothing for the place `handle` names since the look before: it is given
    /// up and the application told; one that has sent something is looked at again.
    fn delivery_overdue(&self, handle: &str, seen: u64) {
        let (Some(session), Some(files)) = (self.session(), self.view_files()) else {
            return;
        };
        match files.watch(handle, seen) {
            Watch::Over => {}
            Watch::Moving(now) => self.watch_delivery(handle.to_owned(), now),
            Watch::Stalled => {
                give_up_place(
                    session,
                    &files,
                    handle,
                    Ending::Failed("The program did not send the file.".to_owned()),
                );
            }
        }
    }

    /// The places a program was to write files for the applications that asked are over: their
    /// promises are cancelled and what the program sends after is refused.
    pub(crate) fn end_places(&self) {
        if let Some(files) = self.view_files() {
            files.end_places();
        }
    }

    /// The delegates Finder (or another application) has asked for are let go: the handler is in
    /// the [`Promised`] now.
    pub(crate) fn release_asked(&self) {
        let asked: Vec<_> = {
            let mut drops = self.finder_drops().borrow_mut();
            let (asked, kept) = std::mem::take(&mut drops.promises)
                .into_iter()
                .partition(|(_, promise)| promise.asked());
            drops.promises = kept;
            asked
        };
        drop(asked);
    }

    /// The view's drag session ended (`draggingSession:endedAtPoint:operation:`):
    /// with no drop its delegate is let go — Finder will never ask.
    pub(crate) fn finder_drag_ended(
        &self,
        session: &NSDraggingSession,
        operation: NSDragOperation,
    ) {
        if operation != NSDragOperation::None {
            return;
        }
        let gone: Vec<_> = {
            let mut drops = self.finder_drops().borrow_mut();
            let (gone, kept) = std::mem::take(&mut drops.promises)
                .into_iter()
                .partition(|(owner, promise)| std::ptr::eq(&**owner, session) && !promise.asked());
            drops.promises = kept;
            gone
        };
        drop(gone);
    }

    /// Finder asked for the item at `landing` (main thread): the remote item is
    /// counted afresh, then [`TerminalPane::finder_counted`]. A session that
    /// ended (or changed) fails the promise.
    pub(crate) fn finder_write(
        &self,
        command: u64,
        remote: String,
        landing: PathBuf,
        promised: Promised,
    ) {
        // The asked delegates are no longer needed (the handler is in `promised`).
        self.release_asked();
        let Some((now, target, _)) = self.server_target() else {
            promised.finish(Err("The remote session ended.".into()));
            return;
        };
        if now != command {
            promised.finish(Err("The remote session ended.".into()));
            return;
        }
        let mark = self
            .session()
            .and_then(|session| session.remote_mark())
            .map_or(HostMark::None, |(_, mark)| mark);
        // What the user reads for the target (its host, and a port they named):
        // for the sheets, the failure texts and the transfer line only; the
        // connection comes from `target`.
        let host = target.label().into_owned();
        // The job does not hold the sheet gate: the password sheet takes it if free.
        let served = self.served(&target);
        let dial = Dial::new(
            served.clone(),
            self.login_ask(&host, Some((SheetJob::Finder, false))),
        );
        let (id, lookup) = (self.id(), self.lookup());
        let request = Request {
            command,
            dial,
            host: host.clone(),
            query: Query::Count(remote.clone()),
            reply: Box::new(move |answer| {
                let counted = match answer {
                    Ok(Answer::Counted(Some(entry))) => Ok(entry),
                    Ok(_) => Err(format!("{remote} no longer exists on {host}.")),
                    Err(text) => Err(text),
                };
                let finder = Finder {
                    command,
                    served,
                    host,
                    mark,
                    remote,
                    landing,
                };
                DispatchQueue::main().exec_async(move || {
                    // audit: a block running on the main queue is by definition on the main thread.
                    let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                    match lookup(mtm, id) {
                        Some(pane) => pane.finder_counted(finder, counted, promised),
                        None => promised.cancel(),
                    }
                });
            }),
        };
        self.remote_helper().borrow_mut().ask(request);
    }

    /// The count came back: the download enters the Finder lane (it starts at
    /// once, whatever the queue holds) with its progress published.
    fn finder_counted(
        &self,
        finder: Finder,
        counted: Result<RemoteEntry, String>,
        promised: Promised,
    ) {
        let entry = match counted {
            Ok(entry) => entry,
            // The password sheet was cancelled: the promise is withdrawn, not failed.
            Err(text) if text == crate::ssh_route::CANCELLED => {
                promised.cancel();
                return;
            }
            Err(text) => {
                promised.finish(Err(text));
                return;
            }
        };
        let Finder {
            command,
            served,
            host,
            mark,
            remote,
            landing,
        } = finder;
        let (dir, files, bytes) = match entry {
            RemoteEntry::File { size, .. } => (false, 1, size.unwrap_or(0)),
            RemoteEntry::Dir(size) => (
                true,
                size.map_or(0, |s| s.files),
                size.map_or(0, |s| s.bytes),
            ),
        };
        let Some(job) = Job::download(
            &remote,
            landing.clone(),
            dir,
            files,
            bytes,
            Lane::Finder,
            Conflict::Replace,
        ) else {
            promised.finish(Err(format!("{remote} can't be downloaded safely.")));
            return;
        };
        let progress = self.finder_progress_for(&landing, Some(bytes));
        let stale = self.finder_drops().borrow_mut().drops.insert(
            landing.clone(),
            FinderDrop {
                promised: Some(promised),
                progress,
                item: None,
                shared: None,
                place: None,
            },
        );
        drop(stale);
        let queued = self.upload_confirmed(Confirmed {
            command,
            served,
            host,
            mark,
            jobs: vec![job],
        });
        if !queued {
            let refused = self.finder_drops().borrow_mut().drops.remove(&landing);
            if let Some(mut refused) = refused
                && let Some(promised) = refused.promised.take()
            {
                promised.finish(Err(
                    "The transfer could not start: another one is still stopping.".into(),
                ));
            }
        }
    }

    /// The `NSProgress` Finder reads on `landing`: kind file,
    /// downloading, cancellable — its cancel stops the item. `None` for the total is a bar that
    /// does not know it (a folder a program builds: nobody has counted it).
    fn finder_progress_for(&self, landing: &Path, total: Option<u64>) -> Retained<NSProgress> {
        let progress = NSProgress::discreteProgressWithTotalUnitCount(
            total.map_or(-1, |bytes| i64::try_from(bytes).unwrap_or(i64::MAX)),
        );
        // SAFETY: Foundation's constants for a file progress.
        unsafe {
            progress.setKind(Some(NSProgressKindFile));
            progress.setFileOperationKind(Some(NSProgressFileOperationKindDownloading));
        }
        if let Some(url) = NSURL::from_file_path(landing) {
            progress.setFileURL(Some(&url));
        }
        progress.setCancellable(true);
        let (id, lookup, at) = (self.id(), self.lookup(), landing.to_owned());
        let cancel = RcBlock::new(move || {
            let at = at.clone();
            // Any thread: the stop is the main thread's.
            DispatchQueue::main().exec_async(move || {
                // audit: a block running on the main queue is by definition on the main thread.
                let mtm = MainThreadMarker::new().expect("the main queue is the main thread");
                if let Some(pane) = lookup(mtm, id) {
                    pane.finder_cancel(&at);
                }
            });
        });
        // SAFETY: the handler captures only `Send` data and touches the pane
        // only through the main queue.
        unsafe { progress.setCancellationHandler(Some(&cancel)) };
        progress.publish();
        progress
    }

    /// `spawn_transfer` started the Finder item `item` landing at `landing`.
    pub(crate) fn finder_started(&self, landing: &Path, item: u64, shared: &Arc<Shared>) {
        if let Some(found) = self.finder_drops().borrow_mut().drops.get_mut(landing) {
            found.item = Some(item);
            found.shared = Some(Arc::clone(shared));
        }
    }

    /// A progress tick: every published Finder progress follows its bytes.
    pub(crate) fn finder_tick(&self) {
        for found in self.finder_drops().borrow().drops.values() {
            if let Some(shared) = &found.shared {
                let (bytes, _) = shared.progress();
                found
                    .progress
                    .setCompletedUnitCount(i64::try_from(bytes).unwrap_or(i64::MAX));
            }
        }
    }

    /// The item `item` ended: if it is a Finder download, its promise is kept
    /// (`Done`) or failed, and its progress unpublished.
    pub(crate) fn finder_finished(&self, item: u64, outcome: &Outcome) {
        let ended = {
            let mut drops = self.finder_drops().borrow_mut();
            let key = drops
                .drops
                .iter()
                .find(|(_, found)| found.item == Some(item))
                .map(|(key, _)| key.clone());
            key.and_then(|key| drops.drops.remove(&key))
        };
        let Some(mut ended) = ended else {
            return;
        };
        if let Some(promised) = ended.promised.take() {
            match outcome {
                Outcome::Done => {
                    // The bar ends full before it is unpublished.
                    ended
                        .progress
                        .setCompletedUnitCount(ended.progress.totalUnitCount());
                    promised.finish(Ok(()));
                }
                Outcome::Cancelled => promised.cancel(),
                Outcome::DiskFull => promised.finish(Err("The disk is full on this Mac.".into())),
                Outcome::Failed(reason) => promised.finish(Err(reason.clone())),
            }
        }
    }

    /// Finder's cancel on the progress at `landing`: the item stops, without
    /// asking — the user pressed stop on that very item.
    fn finder_cancel(&self, landing: &Path) {
        let (item, place) = {
            let drops = self.finder_drops().borrow();
            let found = drops.drops.get(landing);
            (
                found.and_then(|found| found.item),
                found.and_then(|found| found.place.clone()),
            )
        };
        if let Some(item) = item {
            self.apply_stop(Some(item), false);
        }
        // A folder a program builds: the person's cancel is the person giving the place up, which
        // leaves nothing and tells the program.
        if let Some(handle) = place
            && let (Some(session), Some(files)) = (self.session(), self.view_files())
        {
            give_up_place(session, &files, &handle, Ending::Cancelled);
        }
    }

    /// The promise of the folder that was to land at `landing` is over, however it ended: its
    /// progress is unpublished (main thread).
    fn finder_folder_ended(&self, landing: &Path) {
        let ended = {
            let mut drops = self.finder_drops().borrow_mut();
            if drops
                .drops
                .get(landing)
                .is_some_and(|found| found.place.is_some())
            {
                drops.drops.remove(landing)
            } else {
                None
            }
        };
        drop(ended);
    }

    /// The pane closes: every pending promise is cancelled and every progress
    /// unpublished (`FinderDrop`'s and `Promised`'s drops).
    pub(crate) fn finder_abandon(&self) {
        let drops = std::mem::take(&mut *self.finder_drops().borrow_mut());
        drop(drops);
        // And the places a program was to write files to for the applications that asked: their
        // promises are cancelled, and what the program sends after is refused.
        self.end_places();
    }
}

/// A Finder write between the main thread and the helper's answer.
struct Finder {
    command: u64,
    served: Served,
    host: String,
    mark: HostMark,
    remote: String,
    landing: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file an application asks for of a drag out of a view: asked once, a place made in the
    /// view that began the drag (and no other), the page told only where that view still runs, and
    /// the promise ended by [`Settle`] and by nothing else. A source scan, because a drag needs a
    /// window server and another application.
    #[test]
    fn a_file_an_application_asks_for_is_placed_in_the_view_that_carried_it_and_told_to_its_page() {
        let source = include_str!("promise.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let deliver = body("    pub(crate) fn deliver_dropped(");
        let place = |word: &str| {
            deliver
                .find(word)
                .unwrap_or_else(|| panic!("{word}: {deliver}"))
        };
        assert!(
            place("Settle::new(") < place("drags.ask(drag, index)")
                && place("drags.ask(drag, index)") < place("place_dropped("),
            "the promise is in a `Settle` before anything can refuse it: {deliver}"
        );
        assert!(
            deliver.contains("wanted.view"),
            "the view as it was at the drag: {deliver}"
        );
        assert!(
            deliver.contains("session.view_id() == Some(wanted.view)"),
            "{deliver}"
        );
        assert!(
            deliver.contains(".delivering(element, page_drag, index, saving)")
                && deliver.contains("wanted.page_drag")
                && deliver.contains("heard.get()"),
            "a page that was not told is not counted as told: {deliver}"
        );
        assert!(
            deliver.contains("give_up_place(session, &files, &handle, Ending::Cancelled)"),
            "a place nobody was told of is given up: {deliver}"
        );
        assert!(body("    fn delivery_overdue(").contains("files.watch(handle, seen)"));
        assert!(body("    pub(crate) fn finder_abandon(").contains("self.end_places()"));
        // Another application's ask is the delegate's own, once it asks: the delegates of the
        // asked are let go before the work.
        assert!(deliver.contains("self.release_asked()"), "{deliver}");
    }

    /// A folder a view carries is typed as a folder whatever its name says (a name with an
    /// extension is not a file's type), and the pane keeps its place for the application that
    /// asked, which Finder can cancel, until the promise ends.
    #[test]
    fn a_folder_a_view_carries_is_typed_as_a_folder_and_has_its_bar_taken_down_with_its_promise() {
        assert_eq!(folder_type().to_string(), "public.folder");
        let source = include_str!("promise.rs");
        let body = |start: &str| {
            let at = source.find(start).expect("the function");
            let rest = &source[at..];
            let end = rest.find("\n    }\n").expect("its end");
            &rest[..end]
        };
        let deliver = body("    pub(crate) fn deliver_dropped(");
        assert!(
            deliver.contains("place_dropped_folder(")
                && deliver.contains("self.finder_progress_for(&shown_at, None)")
                && deliver.contains("finder_folder_ended"),
            "{deliver}"
        );
        let cancel = body("    fn finder_cancel(");
        assert!(
            cancel.contains("give_up_place(session, &files, &handle, Ending::Cancelled)"),
            "{cancel}"
        );
    }

    /// What a pane of the terminal asks of the pane that carried the files is asked as often as it
    /// likes: a copy that was pasted once can be pasted again, and each paste fetches the file anew
    /// (what an application asks for is asked for once, which is the promise's). A source scan,
    /// because a drag needs a window server.
    #[test]
    fn a_pane_may_fetch_the_files_of_a_copy_again_and_an_application_may_not() {
        let source = include_str!("promise.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let body = |name: &str| {
            let at = source.find(name).unwrap_or_else(|| panic!("{name}"));
            &source[at..at + source[at..].find("\n    }\n").expect("its end")]
        };
        let pane = body("    fn deliver_to_pane_as(");
        assert!(
            pane.contains(".peek(drag, index)") && !pane.contains(".ask(drag, index)"),
            "{pane}"
        );
        let application = body("    pub(crate) fn deliver_dropped(");
        assert!(
            application.contains(".ask(drag, index)") && !application.contains(".peek("),
            "{application}"
        );
    }

    /// What a file a view carries is typed as: by the type it says where the system knows it as a
    /// file's, and by its name otherwise — the view's word does not choose what Finder does with a
    /// file (a folder's type, or a type no file has, is not a file's).
    #[test]
    fn a_file_a_view_carries_is_typed_by_what_it_says_and_else_by_its_name() {
        let id = |media: Option<&str>, name: &str| content_type_of(media, name).to_string();
        assert_eq!(id(Some("image/png"), "x"), "public.png");
        assert_eq!(id(Some("application/pdf"), "x"), "com.adobe.pdf");
        assert_eq!(id(None, "notes.txt"), "public.plain-text");
        assert_eq!(id(None, "no-extension"), "public.data");
        assert_eq!(
            id(Some("application/x-no-such-thing"), "notes.txt"),
            "public.plain-text",
            "a type the system does not know"
        );
        assert_eq!(
            id(Some("inode/directory"), "notes.txt"),
            "public.plain-text",
            "a folder's type is not a file's"
        );
    }

    /// A delegate a pane lets go of stays for the provider, which holds it weakly and stays on
    /// the drag pasteboard: with none, AppKit's resolving of the promises at a quit raises and the
    /// quit's work never runs. It is kept, retired, until the next drag writes the pasteboard
    /// over (`tests/terminate.rs` quits with one on a pasteboard).
    #[test]
    fn a_delegate_a_pane_lets_go_of_stays_for_its_provider_until_the_next_drag() {
        let delegate =
            FilePromise::carried(0, |_, _| None, 0, 0, "a.txt".to_owned(), &promise_queue());
        let provider = NSFilePromiseProvider::initWithFileType_delegate(
            NSFilePromiseProvider::alloc(),
            &NSString::from_str("public.plain-text"),
            ProtocolObject::from_ref(&*delegate),
        );
        let kept = Kept::new(delegate);
        // The provider's `delegate` is a weak load that is autoreleased: a pool of its own, or the
        // delegate lives till the test's thread is done.
        let has = || objc2::rc::autoreleasepool(|_| provider.delegate().is_some());
        assert!(has(), "the pane keeps it");
        assert!(!kept.ivars().retired.load(Ordering::Acquire));
        drop(kept);
        assert!(has(), "let go of, it is kept for the provider");
        next_drag();
        assert!(
            !has(),
            "and gone with the drag that writes the pasteboard over"
        );
    }

    /// No path hands a pane, or keeps in the writers of a drag, a delegate that is not a [`Kept`]:
    /// a bare one let go of is the provider left without its delegate.
    #[test]
    fn every_delegate_a_pane_holds_is_a_kept_one() {
        let promise = include_str!("promise.rs");
        let promise = &promise[..promise.find("#[cfg(test)]").expect("its tests")];
        assert!(promise.contains("promises: Vec<(Retained<NSDraggingSession>, Kept)>"));
        assert!(promise.contains("delegates: Vec<Kept>"));
        assert!(
            !promise.contains("Vec<Retained<FilePromise>>") || promise.contains("static LEFT"),
            "the only list of bare ones is the one a Kept hands them to"
        );
        let carry = include_str!("carry.rs");
        assert!(carry.contains("pub(crate) delegates: Vec<crate::promise::Kept>"));
        assert!(!carry.contains("Vec<Retained<FilePromise>>"));
    }
}
