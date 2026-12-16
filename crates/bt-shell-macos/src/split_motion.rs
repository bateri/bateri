//! The motion of a split and of a close: a pane that opens grows into its place and a pane that
//! closes shrinks out of its, while the panes beside them move their edges over.
//!
//! **What is a picture and what is live.** The panes whose frames change play on pictures, on
//! the stages of [`crate::zoom_motion`]: the layout changes once and a program is resized once,
//! and what the eye follows is the pane's picture seen through edges that move, its body held
//! to the bottom left corner (a program's view: the top left), its header to the top edge, its
//! tools to the top right corner ([`crate::zoom_motion::Hold`]). Nothing is stretched. A pane that shrinks shows what it
//! showed (a picture of the place it leaves), one that grows shows what it will (a picture of
//! the place it takes), and the live views wait unseen under the pictures. **The pane that
//! opens is live**: its views — the pane, its header and the focus frame — stay where they
//! will stand and play a scale and an opacity on their own layers, about one middle ([`come`]),
//! so the first prompt and the first letter typed show while it grows. The pane that closes is a
//! picture on a stage of its own, under the others, that shrinks and fades ([`go`]); the focus
//! frame walks from the place it had to the one it has ([`walk`]).
//!
//! **One clock.** Every part is on the same spring ([`SPRING`], the cursor's family: ω = 30,
//! critically damped, so it starts slowly and rests without passing its place) from the same
//! instant. The spring never says it has arrived: the motion is given [`SPLIT_SECS`] and its
//! pictures go then, which is how long a pane can look unlike its live self.

use objc2_app_kit::NSView;
use objc2_foundation::{NSNumber, NSValue, ns_string};
use objc2_quartz_core::{CALayer, NSValueCATransform3DAdditions};

use crate::card;
use crate::split::Rect;
use crate::zoom_motion::{self, Timing};

/// The most a split's or a close's motion lasts, in seconds: its pictures go then and the live
/// views show where the layout has them. The spring has all but settled by then (a critically
/// damped spring at ω = 30 is within a quarter of a percent of its end at 0.3 s), so a pane
/// never looks unlike its live self for longer than this.
pub(crate) const SPLIT_SECS: f64 = 0.30;

/// How big a pane that opens begins, as a share of its size, about its middle.
pub(crate) const BORN: f64 = 0.85;

/// How big a pane that closes ends, as a share of its size, about its middle.
pub(crate) const GONE: f64 = 0.9;

/// The spring's angular frequency, the cursor's.
const OMEGA: f64 = 30.0;

/// The spring: mass one, stiffness ω², damping 2ω — critically damped.
pub(crate) const SPRING: Timing = Timing::Spring {
    secs: SPLIT_SECS,
    mass: 1.0,
    stiffness: OMEGA * OMEGA,
    damping: 2.0 * OMEGA,
};

/// How far a critically damped spring at [`OMEGA`] is from its end `secs` in, as a share of the
/// way it goes: `(1 + ωt) e^(−ωt)`.
#[cfg(test)]
fn left_after(secs: f64) -> f64 {
    (1.0 + OMEGA * secs) * (-OMEGA * secs).exp()
}

/// Plays the live `view` of a pane that opens: it stands at its place and looks as if it stood
/// at `from_card`'s share of it — `card` is the whole of the pane's card (the pane and its
/// header) at its place and `from_card` the card at the start, so every view of the card is
/// scaled about the card's middle — and is clear, and goes to its own look over [`SPRING`] from
/// `begin` (`CACurrentMediaTime`). The model values are the end of it: the animations take
/// themselves away. A view with no transform that lands (`card::fitted`) only fades in.
pub(crate) fn come(view: &NSView, card: Rect, from_card: Rect, begin: f64) {
    let Some(layer) = view.layer() else {
        return;
    };
    let frame = view.frame();
    let own = Rect::new(
        frame.origin.x,
        frame.origin.y,
        frame.size.width,
        frame.size.height,
    );
    if let Some(start) = card::fitted(&layer, card::mapped(own, card, from_card), own) {
        // SAFETY: plain `NSValue`s around `CATransform3D` values, nothing retained or borrowed.
        let (from, to) = unsafe {
            (
                NSValue::valueWithCATransform3D(start),
                NSValue::valueWithCATransform3D(card::IDENTITY),
            )
        };
        play(
            &layer,
            ns_string!("transform"),
            &from,
            &to,
            ns_string!("bateri.split"),
            begin,
        );
    }
    play(
        &layer,
        ns_string!("opacity"),
        &NSNumber::numberWithDouble(0.0),
        &NSNumber::numberWithDouble(1.0),
        ns_string!("bateri.split.fade"),
        begin,
    );
}

/// Takes the animations of [`come`] and [`walk`] off `view`: the motion was cut before they were
/// over, and the view shows what it is.
pub(crate) fn cut(view: &NSView) {
    if let Some(layer) = view.layer() {
        layer.removeAnimationForKey(ns_string!("bateri.split"));
        layer.removeAnimationForKey(ns_string!("bateri.split.fade"));
    }
}

/// One explicit animation of `key_path` on `layer` over [`SPRING`] from `begin`.
fn play(
    layer: &CALayer,
    key_path: &objc2_foundation::NSString,
    from: &objc2::runtime::AnyObject,
    to: &objc2::runtime::AnyObject,
    key: &objc2_foundation::NSString,
    begin: f64,
) {
    let animation = zoom_motion::animation_of(key_path, SPRING);
    // SAFETY: both values are the objects the key path's property takes (an `NSValue` of a
    // `CATransform3D`, an `NSNumber`).
    unsafe {
        animation.setFromValue(Some(from));
        animation.setToValue(Some(to));
    }
    zoom_motion::timed_live(&animation, layer, begin, SPRING);
    layer.addAnimation_forKey(&animation, Some(key));
}

/// Plays the stage `ghost` — a picture of a pane that closes, that covers the container —: from
/// the pane's place `card` to [`GONE`] of its size about the same middle, and clear, over
/// [`SPRING`] from `begin`. The ends are held: the picture goes with its stage. `full` is what
/// the stage covers.
pub(crate) fn go(ghost: &NSView, card: Rect, full: Rect, begin: f64) {
    let Some(layer) = ghost.layer() else {
        return;
    };
    let small = card.shrunk(GONE);
    if let Some(end) = card::fitted(&layer, card::mapped(full, card, small), full) {
        // SAFETY: plain `NSValue`s around `CATransform3D` values, nothing retained or borrowed.
        let (from, to) = unsafe {
            (
                NSValue::valueWithCATransform3D(card::IDENTITY),
                NSValue::valueWithCATransform3D(end),
            )
        };
        held(
            &layer,
            ns_string!("transform"),
            &from,
            &to,
            ns_string!("bateri.split.go"),
            begin,
        );
    }
    held(
        &layer,
        ns_string!("opacity"),
        &NSNumber::numberWithDouble(1.0),
        &NSNumber::numberWithDouble(0.0),
        ns_string!("bateri.split.go.fade"),
        begin,
    );
}

/// Plays the live `view` from the frame `from` it had to the one it has now, over [`SPRING`]
/// from `begin`: the focus frame going with the panes whose edges move. A view that stands where
/// it stood, or that no transform lands on (`card::fitted`), plays nothing.
pub(crate) fn walk(view: &NSView, from: Rect, begin: f64) {
    let Some(layer) = view.layer() else {
        return;
    };
    let frame = view.frame();
    let to = Rect::new(
        frame.origin.x,
        frame.origin.y,
        frame.size.width,
        frame.size.height,
    );
    if from.is_near(to) {
        return;
    }
    if let Some(start) = card::fitted(&layer, from, to) {
        // SAFETY: plain `NSValue`s around `CATransform3D` values, nothing retained or borrowed.
        let (was, is) = unsafe {
            (
                NSValue::valueWithCATransform3D(start),
                NSValue::valueWithCATransform3D(card::IDENTITY),
            )
        };
        play(
            &layer,
            ns_string!("transform"),
            &was,
            &is,
            ns_string!("bateri.split"),
            begin,
        );
    }
}

/// [`play`] on a picture: both ends held, so it shows neither before it starts nor after it
/// ends what it is not.
fn held(
    layer: &CALayer,
    key_path: &objc2_foundation::NSString,
    from: &objc2::runtime::AnyObject,
    to: &objc2::runtime::AnyObject,
    key: &objc2_foundation::NSString,
    begin: f64,
) {
    let animation = zoom_motion::animation_of(key_path, SPRING);
    // SAFETY: as in [`play`].
    unsafe {
        animation.setFromValue(Some(from));
        animation.setToValue(Some(to));
    }
    zoom_motion::timed(&animation, layer, begin, SPRING);
    layer.addAnimation_forKey(&animation, Some(key));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spring_is_critically_damped_and_has_all_but_settled_by_its_ceiling() {
        let Timing::Spring {
            secs,
            mass,
            stiffness,
            damping,
        } = SPRING
        else {
            panic!("a spring");
        };
        // Damping ratio one: the spring never passes its end.
        assert!((damping / (2.0 * (stiffness * mass).sqrt()) - 1.0).abs() < 1e-12);
        assert_eq!(secs, SPLIT_SECS);
        // Cut at the ceiling, what is left of the way is under a quarter of a percent of it:
        // a pane that goes four hundred points moves a pixel at the end, not a jump.
        assert!(
            left_after(SPLIT_SECS) < 0.0025,
            "{}",
            left_after(SPLIT_SECS)
        );
        // And it starts slowly: nothing of it moves at the first instant.
        assert!(left_after(0.0) > 0.999);
    }

    /// Core Animation's own account of the spring: it rests (within its threshold) a little after
    /// the ceiling the motion is cut at, never before the spring has begun and not long after
    /// it: a spring that rested at the first instant would play nothing, one that took long
    /// would be cut while visibly on its way.
    #[test]
    fn the_spring_settles_by_core_animations_own_reckoning_close_to_the_ceiling() {
        use objc2_quartz_core::CASpringAnimation;
        let Timing::Spring {
            mass,
            stiffness,
            damping,
            ..
        } = SPRING
        else {
            panic!("a spring");
        };
        let spring = CASpringAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
        spring.setMass(mass);
        spring.setStiffness(stiffness);
        spring.setDamping(damping);
        let settles = spring.settlingDuration();
        assert!(
            settles > 0.1 && settles < 3.0 * SPLIT_SECS,
            "settles in {settles} s, the ceiling is {SPLIT_SECS}"
        );
    }

    /// A pane that opens begins smaller than it ends and one that closes ends smaller than it
    /// begins.
    const _: () = {
        assert!(0.0 < BORN && BORN < 1.0);
        assert!(0.0 < GONE && GONE < 1.0);
    };
}
