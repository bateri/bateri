//! The window of a test that needs one on screen: macOS gives no frame to a window that nobody can
//! see, and a page's fields, its tree and the completion list come with a frame.
//!
//! It is on screen for macOS and not for the person: one part in a hundred opaque, which no eye
//! tells from nothing. (At nothing at all its frames are made and never shown: macOS 26, measured
//! 2026-12-23.) The person's clicks go to what is under it, it takes no key and no focus, and it is
//! there over a full-screen application too.

use objc2_app_kit::{NSFloatingWindowLevel, NSWindow, NSWindowCollectionBehavior};
use objc2_foundation::NSPoint;

/// Whatever puts `window` on screen, the person sees nothing of it and clicks through it.
pub fn unseen(window: &NSWindow) {
    window.setAlphaValue(0.01);
    window.setIgnoresMouseEvents(true);
}

/// Puts `window` on screen, unseen.
pub fn show(window: &NSWindow) {
    unseen(window);
    window.setLevel(NSFloatingWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.setFrameOrigin(NSPoint::new(40.0, 120.0));
    window.orderFrontRegardless();
}
