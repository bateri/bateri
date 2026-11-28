//! The UI kit's offscreen guards: the boxes' corners, border, shadow and clip
//! on the GPU, and the proportional text's place and colour.
//!
//! Colours are **mid-tones** wherever the claim is about the colour space
//! (`0.0` and `1.0` are the sRGB transfer function's fixed points and cannot
//! tell a missing linearisation from a present one): the box tests clear to
//! [`MIDTONE`], and the translucent fill is checked against the value the
//! blend must produce in linear space.

use bt_atlas::{Family, TextStyle};
use bt_core::LinearRgba;

use super::tests::{BACKGROUND, MIDTONE, WHITE, pixel_at, renderer};
use super::ui::{UiBitmap, UiClip, UiFade, UiImage, UiList, UiQuad, UiRect, UiRound, tint};
use crate::Renderer;

const EDGE: usize = 64;

/// sRGB bytes of a colour, for comparing a read-back pixel with.
fn bytes(color: LinearRgba) -> (u8, u8, u8) {
    let [r, g, b, _] = color.to_array();
    let encode = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        let s = if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0).round() as u8
    };
    (encode(r), encode(g), encode(b))
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), by: u8) -> bool {
    a.0.abs_diff(b.0) <= by && a.1.abs_diff(b.1) <= by && a.2.abs_diff(b.2) <= by
}

fn paint(clear: LinearRgba, list: &UiList) -> Vec<u8> {
    renderer().render_ui_offscreen(EDGE as u32, clear, list)
}

fn at(pixels: &[u8], x: usize, y: usize) -> (u8, u8, u8) {
    pixel_at(pixels, EDGE, x, y)
}

#[test]
fn a_box_paints_its_fill_in_linear_space_and_leaves_the_rest() {
    // The fill is a mid-tone on a different mid-tone: the sRGB round trip of
    // both must come back as written.
    let fill = LinearRgba::from_srgb(0x5a, 0x5d, 0x65);
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(8.0, 8.0, 16.0, 16.0)).fill(tint(fill, 1.0)));
    let pixels = paint(MIDTONE, &list);
    assert!(near(at(&pixels, 16, 16), (0x5a, 0x5d, 0x65), 1));
    // The edge pixels belong to the box, the ones beside them do not.
    assert!(near(at(&pixels, 8, 8), (0x5a, 0x5d, 0x65), 1));
    assert!(near(at(&pixels, 23, 23), (0x5a, 0x5d, 0x65), 1));
    assert!(near(at(&pixels, 7, 16), (0x1a, 0x1c, 0x21), 1));
    assert!(near(at(&pixels, 24, 16), (0x1a, 0x1c, 0x21), 1));
    assert!(near(at(&pixels, 40, 40), (0x1a, 0x1c, 0x21), 1));
}

#[test]
fn a_translucent_fill_blends_in_linear_space() {
    // White at half alpha over black: the blend is 0.5 in LINEAR light, which
    // the target encodes to sRGB 0xbc — not the 0x80 a blend in encoded space
    // would give.
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(8.0, 8.0, 16.0, 16.0)).fill(tint(WHITE, 0.5)));
    let pixels = paint(BACKGROUND, &list);
    let expected = bytes(LinearRgba::from_srgb(0xff, 0xff, 0xff));
    assert_eq!(expected, (255, 255, 255));
    let got = at(&pixels, 16, 16);
    assert!(near(got, (0xbc, 0xbc, 0xbc), 2), "got {got:?}");
}

#[test]
fn a_fill_from_one_colour_to_another_runs_along_its_angle_and_mixes_in_srgb() {
    // Black to white from the left to the right (90 degrees), over a red fill it covers.
    let black = LinearRgba::from_srgb(0, 0, 0);
    let red = LinearRgba::from_srgb(0xff, 0, 0);
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 16.0))
            .fill(tint(red, 1.0))
            .gradient(90.0, tint(black, 1.0), tint(WHITE, 1.0)),
    );
    let pixels = paint(MIDTONE, &list);
    let left = at(&pixels, 0, 8);
    let middle = at(&pixels, 32, 8);
    let right = at(&pixels, 63, 8);
    assert!(near(left, (2, 2, 2), 3), "left {left:?}");
    assert!(near(right, (253, 253, 253), 3), "right {right:?}");
    // Half way is half of sRGB's white, as a style sheet mixes: 0x80, not the 0xbc a mix in
    // linear light would come to.
    assert!(near(middle, (0x80, 0x80, 0x80), 3), "middle {middle:?}");
    // From the top down (180), the same at every point of a row.
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0)).gradient(
        180.0,
        tint(black, 1.0),
        tint(WHITE, 1.0),
    ));
    let pixels = paint(MIDTONE, &list);
    assert_eq!(at(&pixels, 4, 32), at(&pixels, 60, 32));
    assert!(at(&pixels, 4, 4).0 < at(&pixels, 4, 60).0);
}

#[test]
fn a_rounded_corner_cuts_the_corner_and_keeps_the_edges() {
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(8.0, 8.0, 32.0, 32.0))
            .fill(tint(WHITE, 1.0))
            .radius(12.0),
    );
    let pixels = paint(MIDTONE, &list);
    let clear = (0x1a, 0x1c, 0x21);
    // The square corner's pixel is outside the rounded shape ...
    assert!(near(at(&pixels, 8, 8), clear, 1), "{:?}", at(&pixels, 8, 8));
    assert!(near(at(&pixels, 39, 8), clear, 1));
    assert!(near(at(&pixels, 8, 39), clear, 1));
    assert!(near(at(&pixels, 39, 39), clear, 1));
    // ... the middle of every side and the centre are in it.
    assert_eq!(at(&pixels, 8, 24), (255, 255, 255));
    assert_eq!(at(&pixels, 39, 24), (255, 255, 255));
    assert_eq!(at(&pixels, 24, 8), (255, 255, 255));
    assert_eq!(at(&pixels, 24, 39), (255, 255, 255));
    assert_eq!(at(&pixels, 24, 24), (255, 255, 255));
}

#[test]
fn each_corner_has_its_own_radius() {
    let mut list = UiList::new();
    // Only the bottom-right corner is round.
    list.quad(
        UiQuad::new(UiRect::new(8.0, 8.0, 32.0, 32.0))
            .fill(tint(WHITE, 1.0))
            .radii([0.0, 0.0, 14.0, 0.0]),
    );
    let pixels = paint(MIDTONE, &list);
    let clear = (0x1a, 0x1c, 0x21);
    assert_eq!(at(&pixels, 8, 8), (255, 255, 255));
    assert_eq!(at(&pixels, 39, 8), (255, 255, 255));
    assert_eq!(at(&pixels, 8, 39), (255, 255, 255));
    assert!(near(at(&pixels, 39, 39), clear, 1));
}

#[test]
fn a_border_is_drawn_inside_the_box_over_the_fill() {
    let fill = LinearRgba::from_srgb(0x5a, 0x5d, 0x65);
    let border = LinearRgba::from_srgb(0xc8, 0x40, 0x40);
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(8.0, 8.0, 32.0, 32.0))
            .fill(tint(fill, 1.0))
            .border(2.0, tint(border, 1.0)),
    );
    let pixels = paint(MIDTONE, &list);
    // The two outermost pixel columns are the border, the third is the fill.
    assert!(near(at(&pixels, 8, 24), (0xc8, 0x40, 0x40), 1));
    assert!(near(at(&pixels, 9, 24), (0xc8, 0x40, 0x40), 1));
    assert!(near(at(&pixels, 10, 24), (0x5a, 0x5d, 0x65), 1));
    assert!(near(at(&pixels, 24, 24), (0x5a, 0x5d, 0x65), 1));
    assert!(near(at(&pixels, 24, 39), (0xc8, 0x40, 0x40), 1));
    // Nothing outside the box.
    assert!(near(at(&pixels, 7, 24), (0x1a, 0x1c, 0x21), 1));
}

#[test]
fn a_shadow_falls_off_with_distance_and_is_never_under_the_box() {
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(16.0, 12.0, 32.0, 20.0))
            .fill(tint(WHITE, 1.0))
            .shadow(0.0, 4.0, 10.0, tint(BACKGROUND, 0.9)),
    );
    let pixels = paint(MIDTONE, &list);
    let clear = at(&pixels, 2, 2);
    assert!(
        near(clear, (0x1a, 0x1c, 0x21), 1),
        "the corner is untouched"
    );
    // Below the box the shadow darkens the clear, and less the further it is.
    let below = |y: usize| usize::from(at(&pixels, 32, y).0);
    assert!(
        below(33) < usize::from(clear.0),
        "darker right below the box"
    );
    assert!(below(33) <= below(38));
    assert!(below(38) <= below(44));
    assert!(below(44) <= usize::from(clear.0));
    assert!(
        below(33) < below(44),
        "the falloff is real, not a flat tone"
    );
    // The offset moves it: the shadow is heavier below than above.
    let above = usize::from(at(&pixels, 32, 10).0);
    assert!(below(33) < above, "below {} above {}", below(33), above);
    // Inside the box the box is what shows.
    assert_eq!(at(&pixels, 32, 22), (255, 255, 255));
}

#[test]
fn a_transparent_box_does_not_show_its_own_shadow_through_itself() {
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(16.0, 16.0, 32.0, 32.0)).shadow(
        0.0,
        0.0,
        12.0,
        tint(BACKGROUND, 1.0),
    ));
    let pixels = paint(MIDTONE, &list);
    assert!(
        near(at(&pixels, 32, 32), (0x1a, 0x1c, 0x21), 1),
        "the box's own area is clear: {:?}",
        at(&pixels, 32, 32)
    );
    assert!(
        at(&pixels, 12, 32).0 < 0x1a,
        "the shadow shows outside the box"
    );
}

#[test]
fn a_clip_stops_the_box_at_its_edge() {
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(8.0, 8.0, 48.0, 48.0))
            .fill(tint(WHITE, 1.0))
            .clip(UiRect::new(0.0, 0.0, 30.0, 64.0)),
    );
    let pixels = paint(MIDTONE, &list);
    assert_eq!(at(&pixels, 29, 30), (255, 255, 255));
    assert!(near(at(&pixels, 31, 30), (0x1a, 0x1c, 0x21), 1));
}

/// A clip that is the rectangle (8, 8, 32, 32) with its four corners rounded by 12.
fn round_clip() -> UiClip {
    let rect = UiRect::new(8.0, 8.0, 32.0, 32.0);
    UiClip {
        rect,
        round: Some(UiRound {
            rect,
            radii: [12.0; 4],
        }),
        fade: None,
    }
}

#[test]
fn a_clip_with_round_corners_cuts_a_box_at_the_corners_and_leaves_the_rest() {
    let clear = (0x1a, 0x1c, 0x21);
    // A box that covers the whole sheet, so that what shows of it is the clip's shape.
    let draw = |clip: UiClip| {
        let mut list = UiList::new();
        list.quad(
            UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0))
                .fill(tint(WHITE, 1.0))
                .clipped(clip),
        );
        paint(MIDTONE, &list)
    };
    let pixels = draw(round_clip());
    for corner in [(8, 8), (39, 8), (8, 39), (39, 39)] {
        let seen = at(&pixels, corner.0, corner.1);
        assert!(
            near(seen, clear, 1),
            "the corner {corner:?} is cut: {seen:?}"
        );
    }
    // The middle of every side and the centre are in the shape, and nothing is past the rectangle.
    for inside in [(8, 24), (39, 24), (24, 8), (24, 39), (24, 24)] {
        assert_eq!(
            at(&pixels, inside.0, inside.1),
            (255, 255, 255),
            "{inside:?}"
        );
    }
    assert!(near(at(&pixels, 7, 24), clear, 1));
    assert!(near(at(&pixels, 40, 24), clear, 1));
    // The edge of the curve is soft: a pixel on it is neither the box nor what is behind it.
    let edge = at(&pixels, 11, 11);
    assert!(!near(edge, clear, 8) && edge != (255, 255, 255), "{edge:?}");
    // The same rectangle with no corners is only the rectangle: the corner pixel is the box's.
    let square = draw(UiClip::new(UiRect::new(8.0, 8.0, 32.0, 32.0)));
    assert_eq!(at(&square, 8, 8), (255, 255, 255));
}

#[test]
fn a_clip_with_round_corners_leaves_the_corners_of_a_box_inside_it_as_they_are() {
    // A box with a radius of its own, inside the clip's shape: nothing is cut that the clip does not.
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(16.0, 16.0, 16.0, 16.0))
            .fill(tint(WHITE, 1.0))
            .radius(4.0)
            .clipped(round_clip()),
    );
    let pixels = paint(MIDTONE, &list);
    assert_eq!(at(&pixels, 24, 24), (255, 255, 255));
    assert_eq!(at(&pixels, 17, 24), (255, 255, 255));
}

/// A clip that is the rectangle (8, 8, 32, 32) whose edges fade by `widths` (left, top, right,
/// bottom) from that same rectangle.
fn fading_clip(widths: [f32; 4]) -> UiClip {
    let rect = UiRect::new(8.0, 8.0, 32.0, 32.0);
    UiClip {
        fade: Some(UiFade { rect, widths }),
        ..UiClip::new(rect)
    }
}

/// A byte of sRGB as the light it stands for.
fn light(byte: u8) -> f32 {
    let s = f32::from(byte) / 255.0;
    if s <= 0.040_45 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// How much of a white thing over `GROUND` shows at the pixel, as light: `0.0` is the ground, `1.0`
/// white. A clip's cover is what a thing is multiplied by, and the blend is in linear light.
fn shown(pixels: &[u8], x: usize, y: usize) -> f32 {
    let ground = light(GROUND.0);
    (light(at(pixels, x, y).0) - ground) / (1.0 - ground)
}

#[test]
fn a_clip_with_a_soft_edge_thins_a_box_out_towards_that_edge_and_leaves_the_others() {
    let draw = |clip: UiClip| {
        let mut list = UiList::new();
        list.quad(
            UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0))
                .fill(tint(WHITE, 1.0))
                .clipped(clip),
        );
        paint(MIDTONE, &list)
    };
    // Only the right edge fades, over 16 pixels: whole up to there, then a straight line to nothing
    // at the edge. The pixel's middle is what is measured: the edge is at 40.
    let pixels = draw(fading_clip([0.0, 0.0, 16.0, 0.0]));
    for x in [8, 12, 23] {
        assert!((shown(&pixels, x, 24) - 1.0).abs() < 0.02, "whole at {x}");
    }
    for x in [24, 28, 31, 35, 39] {
        let want = (40.0 - (x as f32 + 0.5)) / 16.0;
        let seen = shown(&pixels, x, 24);
        assert!((seen - want).abs() < 0.03, "at {x}: {seen} for {want}");
    }
    // The other three edges stay as they were: the top row and the left column are whole.
    assert!((shown(&pixels, 12, 8) - 1.0).abs() < 0.02);
    assert!((shown(&pixels, 8, 24) - 1.0).abs() < 0.02);
    assert!((shown(&pixels, 12, 39) - 1.0).abs() < 0.02);
    // And the rectangle still cuts: nothing is past it.
    assert!(shown(&pixels, 40, 24).abs() < 0.02);
}

#[test]
fn where_two_edges_fade_the_two_are_multiplied_and_the_box_is_not_the_clips_rectangle() {
    let draw = |clip: UiClip| {
        let mut list = UiList::new();
        list.quad(
            UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0))
                .fill(tint(WHITE, 1.0))
                .clipped(clip),
        );
        paint(MIDTONE, &list)
    };
    // The clip's rectangle is the whole sheet, the box that fades is (8, 8, 32, 32), eight pixels
    // in from every edge: inside it, whole; at a corner, the two edges' shares multiplied; past it,
    // nothing, though the rectangle would let it be drawn.
    let sheet = UiRect::new(0.0, 0.0, 64.0, 64.0);
    let pixels = draw(UiClip {
        fade: Some(UiFade {
            rect: UiRect::new(8.0, 8.0, 32.0, 32.0),
            widths: [8.0; 4],
        }),
        ..UiClip::new(sheet)
    });
    assert!((shown(&pixels, 24, 24) - 1.0).abs() < 0.02, "the middle");
    let side = (12.5 - 8.0) / 8.0;
    assert!((shown(&pixels, 12, 24) - side).abs() < 0.03, "a side");
    assert!(
        (shown(&pixels, 12, 12) - side * side).abs() < 0.03,
        "a corner is the product of two"
    );
    assert!(shown(&pixels, 4, 24).abs() < 0.02, "left of the box");
    assert!(shown(&pixels, 24, 44).abs() < 0.02, "below the box");
}

#[test]
fn a_soft_edge_and_round_corners_both_cut_what_a_clip_holds() {
    let rect = UiRect::new(8.0, 8.0, 32.0, 32.0);
    let clip = UiClip {
        rect,
        round: Some(UiRound {
            rect,
            radii: [12.0; 4],
        }),
        fade: Some(UiFade {
            rect,
            widths: [0.0, 0.0, 16.0, 0.0],
        }),
    };
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0))
            .fill(tint(WHITE, 1.0))
            .clipped(clip),
    );
    let pixels = paint(MIDTONE, &list);
    // The corner is the curve's, and the side that fades fades.
    assert!(shown(&pixels, 8, 8).abs() < 0.02, "a corner is cut");
    assert!((shown(&pixels, 12, 24) - 1.0).abs() < 0.02, "the left side");
    let want = (40.0 - 35.5) / 16.0;
    assert!(
        (shown(&pixels, 35, 24) - want).abs() < 0.03,
        "the right side"
    );
}

/// A clip that is a strip of a box whose corners are rounded: the rectangle is the strip (10 wide, at
/// the left of the box, as the gutter of a rounded editor is), the corners are those of the box (8, 8,
/// 32, 32) by 12.
fn strip_of_a_round_box() -> UiClip {
    UiClip {
        rect: UiRect::new(8.0, 8.0, 10.0, 32.0),
        round: Some(UiRound {
            rect: UiRect::new(8.0, 8.0, 32.0, 32.0),
            radii: [12.0; 4],
        }),
        fade: None,
    }
}

#[test]
fn a_clip_that_is_a_strip_of_a_rounded_box_is_cut_by_the_curve_of_the_box_and_by_the_strip() {
    let clear = (0x1a, 0x1c, 0x21);
    let mut list = UiList::new();
    list.quad(
        UiQuad::new(UiRect::new(0.0, 0.0, 64.0, 64.0))
            .fill(tint(WHITE, 1.0))
            .clipped(strip_of_a_round_box()),
    );
    let pixels = paint(MIDTONE, &list);
    // The corners at the strip's left are the box's: cut, though the strip's own are square.
    for corner in [(8, 8), (8, 39)] {
        let seen = at(&pixels, corner.0, corner.1);
        assert!(
            near(seen, clear, 1),
            "the corner {corner:?} is cut: {seen:?}"
        );
    }
    // The strip is filled along the box's edge and in the middle, and ends where the strip does,
    // inside the box and not at the box's edge.
    for inside in [(8, 24), (12, 24), (17, 24), (17, 12), (17, 36)] {
        assert_eq!(
            at(&pixels, inside.0, inside.1),
            (255, 255, 255),
            "{inside:?}"
        );
    }
    for past in [(18, 24), (24, 24), (30, 12)] {
        let seen = at(&pixels, past.0, past.1);
        assert!(near(seen, clear, 1), "{past:?} is past the strip: {seen:?}");
    }
    assert!(near(at(&pixels, 7, 24), clear, 1));
}

#[test]
fn text_is_cut_by_the_curve_of_a_rounded_box_and_by_the_strip_of_it_that_is_the_clip() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHHHH").expect("shapes");
    let whole = UiRect::new(0.0, 0.0, SHEET as f32, SHEET as f32);
    let ink = |clip: UiClip, region: (usize, usize, usize, usize)| {
        let mut list = UiList::new();
        r.ui_text_clipped(&mut list, &line, [4.0, 4.0], tint(WHITE, 1.0), clip);
        let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
        ink_box(&pixels, (0, 0, 0), region)
    };
    // A circle in the sheet leaves its corners out, and the strip of it that clips is the left 40
    // pixels: the first letter's top left is in a corner of the circle, and nothing is past the strip.
    let strip = UiClip {
        rect: UiRect::new(0.0, 0.0, 40.0, SHEET as f32),
        round: Some(UiRound {
            rect: whole,
            radii: [64.0; 4],
        }),
        fade: None,
    };
    assert_eq!(
        ink(strip, (0, 0, 16, 16)),
        None,
        "the corner is the circle's"
    );
    let (_, _, right, _) = ink(strip, (0, 0, SHEET, SHEET)).expect("the strip has ink");
    assert!(right < 40, "nothing past the strip: {right}");
}

#[test]
fn an_image_thins_out_at_the_soft_edge_of_its_clip() {
    let r = renderer();
    let white = bitmap(7, 1, &[opaque((255, 255, 255))]);
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &white,
        UiImage::new(UiRect::new(0.0, 0.0, 64.0, 64.0)).clipped(fading_clip([0.0, 0.0, 16.0, 0.0])),
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!((shown(&pixels, 12, 24) - 1.0).abs() < 0.02, "whole inside");
    for x in [28, 35, 39] {
        let want = (40.0 - (x as f32 + 0.5)) / 16.0;
        let seen = shown(&pixels, x, 24);
        assert!((seen - want).abs() < 0.03, "at {x}: {seen} for {want}");
    }
}

#[test]
fn later_items_cover_earlier_ones() {
    let red = LinearRgba::from_srgb(0xc8, 0x40, 0x40);
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(8.0, 8.0, 24.0, 24.0)).fill(tint(WHITE, 1.0)));
    list.quad(UiQuad::new(UiRect::new(16.0, 16.0, 24.0, 24.0)).fill(tint(red, 1.0)));
    let pixels = paint(MIDTONE, &list);
    assert_eq!(at(&pixels, 10, 10), (255, 255, 255));
    assert!(near(at(&pixels, 24, 24), (0xc8, 0x40, 0x40), 1));
    assert!(near(at(&pixels, 38, 38), (0xc8, 0x40, 0x40), 1));
}

/// The proportional text tests need a backend that has proportional text; on
/// one that does not they say so and stop (the box tests above run on both).
fn proportional() -> bool {
    if !Renderer::ui_text_supported() {
        eprintln!("skipped: this backend has no proportional text");
    }
    Renderer::ui_text_supported()
}

const SHEET: usize = 128;

/// The rectangle of pixels that differ from `clear` inside `within` (left,
/// top, right, bottom; the right and bottom exclusive): left, top, right,
/// bottom of the ink (inclusive), or `None` for a blank area.
fn ink_box(
    pixels: &[u8],
    clear: (u8, u8, u8),
    within: (usize, usize, usize, usize),
) -> Option<(usize, usize, usize, usize)> {
    let mut found: Option<(usize, usize, usize, usize)> = None;
    for y in within.1..within.3 {
        for x in within.0..within.2 {
            if pixel_at(pixels, SHEET, x, y) != clear {
                found = Some(match found {
                    None => (x, y, x, y),
                    Some((l, t, r, b)) => (l.min(x), t.min(y), r.max(x), b.max(y)),
                });
            }
        }
    }
    found
}

fn style(family: Family, size_px: f64, weight: u16) -> TextStyle {
    TextStyle {
        family,
        size_px,
        weight,
        italic: false,
    }
}

#[test]
fn the_font_smoothing_reaches_the_pages_text_and_the_lists_are_built_again() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHH").expect("shapes");
    let ink = |r: &Renderer| -> u64 {
        let mut list = UiList::new();
        r.ui_text(
            &mut list,
            &line,
            [10.0, 12.0],
            tint(WHITE, 1.0),
            UiRect::UNBOUNDED,
        );
        r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list)
            .iter()
            .map(|&b| u64::from(b))
            .sum()
    };
    let thin = ink(&r);
    assert!(!r.ui_flushed(), "nothing was emptied yet");
    let on = bt_core::FontOptions {
        smoothing: true,
        ..bt_core::FontOptions::default()
    };
    assert!(r.set_font(&on));
    assert!(r.ui_flushed(), "a list built before holds thin glyphs");
    assert!(ink(&r) > thin, "the page's text is drawn heavier");
}

#[test]
fn text_lands_inside_the_line_it_was_measured_as_and_in_its_colour() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHH").expect("shapes");
    let origin = [10.0_f32, 12.0];
    let mut list = UiList::new();
    let width = r.ui_text(
        &mut list,
        &line,
        origin,
        tint(WHITE, 1.0),
        UiRect::UNBOUNDED,
    );
    assert!((f64::from(width) - line.width).abs() < 0.01);
    let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
    let (left, top, right, bottom) =
        ink_box(&pixels, (0, 0, 0), (0, 0, SHEET, SHEET)).expect("the text painted something");
    // The ink stays inside the line box ...
    assert!(left as f64 >= f64::from(origin[0]) - 2.0, "left {left}");
    assert!(
        right as f64 <= f64::from(origin[0]) + line.width + 2.0,
        "right {right} for width {}",
        line.width
    );
    assert!(top as f64 >= f64::from(origin[1]) - 1.0, "top {top}");
    assert!(
        bottom as f64 <= f64::from(origin[1]) + line.height() + 1.0,
        "bottom {bottom} for height {}",
        line.height()
    );
    // ... and fills the width it was measured at (a cap letter has little
    // side bearing), so measuring and drawing are one font.
    assert!(
        (right - left) as f64 >= line.width * 0.8,
        "ink {} wide for a line measured {}",
        right - left,
        line.width
    );
    // A stem is solid: some pixel is exactly the text colour.
    let solid = (0..SHEET)
        .flat_map(|y| (0..SHEET).map(move |x| (x, y)))
        .any(|(x, y)| pixel_at(&pixels, SHEET, x, y) == (255, 255, 255));
    assert!(solid, "no pixel reached the text colour");
}

#[test]
fn text_is_drawn_over_the_box_behind_it() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 700))
        .expect("the system face opens");
    let line = r.ui_shape(font, "II").expect("shapes");
    let mut list = UiList::new();
    list.quad(UiQuad::new(UiRect::new(4.0, 4.0, 120.0, 56.0)).fill(tint(MIDTONE, 1.0)));
    r.ui_text(
        &mut list,
        &line,
        [10.0, 10.0],
        tint(WHITE, 1.0),
        UiRect::UNBOUNDED,
    );
    let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
    let behind = pixel_at(&pixels, SHEET, 100, 50);
    assert!(
        near(behind, (0x1a, 0x1c, 0x21), 1),
        "the box shows: {behind:?}"
    );
    let (left, top, right, bottom) =
        ink_box(&pixels, (0x1a, 0x1c, 0x21), (4, 4, 124, 60)).expect("text over the box");
    let _ = (top, bottom);
    assert!(left >= 8 && right < 60, "the text is where it was put");
    let solid = (4..60)
        .flat_map(|y| (4..120).map(move |x| (x, y)))
        .any(|(x, y)| pixel_at(&pixels, SHEET, x, y) == (255, 255, 255));
    assert!(solid, "the text colour is on top of the box");
}

#[test]
fn text_is_clipped() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHHHH").expect("shapes");
    let mut list = UiList::new();
    r.ui_text(
        &mut list,
        &line,
        [4.0, 4.0],
        tint(WHITE, 1.0),
        UiRect::new(0.0, 0.0, 40.0, 128.0),
    );
    let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
    let (_, _, right, _) = ink_box(&pixels, (0, 0, 0), (0, 0, SHEET, SHEET)).expect("some ink");
    assert!(right < 40, "nothing past the clip: {right}");
}

#[test]
fn text_is_cut_by_the_round_corners_of_its_clip() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHHHH").expect("shapes");
    let whole = UiRect::new(0.0, 0.0, SHEET as f32, SHEET as f32);
    let ink = |clip: UiClip| {
        let mut list = UiList::new();
        r.ui_text_clipped(&mut list, &line, [4.0, 4.0], tint(WHITE, 1.0), clip);
        let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
        ink_box(&pixels, (0, 0, 0), (0, 0, 16, 16))
    };
    assert!(
        ink(UiClip::new(whole)).is_some(),
        "the first letter reaches the corner"
    );
    // A circle in the sheet leaves its corners out: the first letter's top left is one of them.
    let round = UiClip {
        rect: whole,
        round: Some(UiRound {
            rect: whole,
            radii: [64.0; 4],
        }),
        fade: None,
    };
    assert_eq!(ink(round), None);
}

#[test]
fn text_thins_out_towards_the_soft_edge_of_its_clip_and_is_whole_before_it() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 700))
        .expect("the system face opens");
    let line = r.ui_shape(font, "HHHHHH").expect("shapes");
    let whole = UiRect::new(0.0, 0.0, SHEET as f32, SHEET as f32);
    // The box that fades ends at 100, and 48 pixels in from it the text is whole.
    let faded = UiClip {
        fade: Some(UiFade {
            rect: UiRect::new(0.0, 0.0, 100.0, SHEET as f32),
            widths: [0.0, 0.0, 48.0, 0.0],
        }),
        ..UiClip::new(whole)
    };
    let draw = |clip: UiClip| {
        let mut list = UiList::new();
        r.ui_text_clipped(&mut list, &line, [4.0, 4.0], tint(WHITE, 1.0), clip);
        r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list)
    };
    // The strongest ink of a column, as light, on the black the sheet is cleared to.
    let peak = |pixels: &[u8], x: usize| {
        (0..SHEET)
            .map(|y| light(pixel_at(pixels, SHEET, x, y).0))
            .fold(0.0_f32, f32::max)
    };
    let plain = draw(UiClip::new(whole));
    let soft = draw(faded);
    // Where the text is not faded, it is what it was; where it is, no column is stronger than the
    // fade lets it be, and the stems that were whole there are less than that.
    for x in 4..52 {
        assert!(
            (peak(&soft, x) - peak(&plain, x)).abs() < 0.01,
            "column {x} is not faded"
        );
    }
    assert!((52..100).any(|x| peak(&plain, x) > 0.9), "a stem to fade");
    for x in 52..100 {
        let allowed = (100.0 - (x as f32 + 0.5)) / 48.0;
        assert!(
            peak(&soft, x) <= allowed + 0.03,
            "column {x}: {} over {allowed}",
            peak(&soft, x)
        );
    }
    assert!(
        (52..100).any(|x| peak(&soft, x) > 0.0),
        "faded is not gone before the edge"
    );
    // Past the box nothing shows.
    assert!((100..SHEET).all(|x| peak(&soft, x) < 0.005));
}

#[test]
fn a_line_stands_on_the_baseline_it_names() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 32.0, 400))
        .expect("the system face opens");
    // Capitals with nothing below the baseline: the ink ends where the line's baseline is, which is
    // what a page's layout is told (the line's ascent, as the kit asks it) and aligns rows by.
    let line = r.ui_shape(font, "HHHH").expect("shapes");
    for top in [12.0_f32, 30.5, 50.0] {
        let mut list = UiList::new();
        r.ui_text(
            &mut list,
            &line,
            [10.0, top],
            tint(WHITE, 1.0),
            UiRect::UNBOUNDED,
        );
        let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
        let (_, _, _, bottom) =
            ink_box(&pixels, (0, 0, 0), (0, 0, SHEET, SHEET)).expect("the text painted something");
        let baseline = (f64::from(top) + line.baseline()).round();
        assert!(
            (bottom as f64 + 1.0 - baseline).abs() <= 1.0,
            "ink ends at row {bottom}, the baseline is {baseline}"
        );
    }
}

#[test]
fn a_heavier_weight_paints_more_ink() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let ink = |weight: u16| {
        let font = r
            .ui_font(&style(Family::System, 40.0, weight))
            .expect("opens");
        let line = r.ui_shape(font, "Il").expect("shapes");
        let mut list = UiList::new();
        r.ui_text(
            &mut list,
            &line,
            [8.0, 8.0],
            tint(WHITE, 1.0),
            UiRect::UNBOUNDED,
        );
        let pixels = r.render_ui_offscreen(SHEET as u32, BACKGROUND, &list);
        (0..SHEET)
            .flat_map(|y| (0..SHEET).map(move |x| (x, y)))
            .map(|(x, y)| u32::from(pixel_at(&pixels, SHEET, x, y).0))
            .sum::<u32>()
    };
    let (light, bold) = (ink(300), ink(800));
    assert!(bold > light, "bold {bold} against light {light}");
}

#[test]
fn the_carets_of_a_line_are_where_its_shaping_puts_its_characters() {
    if !proportional() {
        return;
    }
    let r = renderer();
    let font = r
        .ui_font(&style(Family::System, 20.0, 400))
        .expect("the system face opens");
    // Before each character and at the end; a character of two UTF-16 units and one of three
    // bytes are counted as the line counts them.
    let text = "Ab😀ç";
    let at = [0, 1, 2, 6, text.len()];
    let carets = r.ui_carets(font, text, &at).expect("carets");
    let whole = r.ui_shape(font, text).expect("shapes").width;
    assert_eq!(carets.len(), at.len());
    assert!(carets[0].abs() < 0.01, "{carets:?}");
    assert!(
        carets.windows(2).all(|pair| pair[0] < pair[1]),
        "{carets:?}"
    );
    assert!(
        (carets[4] - whole).abs() < 0.5,
        "{carets:?} against {whole}"
    );
    // The caret after `A` is where the line of `A` alone ends (no kerning across one letter).
    let one = r.ui_shape(font, "A").expect("shapes").width;
    assert!((carets[1] - one).abs() < 0.5, "{carets:?} against {one}");
    // A place inside a character is not one: the line's end.
    let inside = r.ui_carets(font, text, &[3]).expect("carets");
    assert!((inside[0] - whole).abs() < 0.5, "{inside:?}");
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// One pixel as a decoder hands it over: sRGB, premultiplied by alpha.
fn texel(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    let times = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
    [times(r), times(g), times(b), a]
}

fn bitmap(id: u64, width: u32, pixels: &[[u8; 4]]) -> (u64, u32, u32, Vec<u8>) {
    (id, width, pixels.len() as u32 / width, pixels.concat())
}

/// Puts `(id, width, height, pixels)` into `list` as `image`.
fn put(r: &Renderer, list: &mut UiList, bitmap: &(u64, u32, u32, Vec<u8>), image: UiImage) -> bool {
    r.ui_image(
        list,
        &UiBitmap {
            id: bitmap.0,
            width: bitmap.1,
            height: bitmap.2,
            pixels: &bitmap.3,
        },
        image,
    )
}

const RED: (u8, u8, u8) = (0xc8, 0x40, 0x40);
const GREEN: (u8, u8, u8) = (0x40, 0xa0, 0x50);
const BLUE: (u8, u8, u8) = (0x40, 0x60, 0xd0);
const CREAM: (u8, u8, u8) = (0xe0, 0xd0, 0x90);
const GROUND: (u8, u8, u8) = (0x1a, 0x1c, 0x21);

fn opaque((r, g, b): (u8, u8, u8)) -> [u8; 4] {
    texel(r, g, b, 255)
}

#[test]
fn an_image_lands_in_its_rectangle_in_its_own_colours() {
    // Mid-tones throughout: a missing sRGB decode (or a double one) moves every one of them.
    let r = renderer();
    let image = bitmap(
        1,
        2,
        &[opaque(RED), opaque(GREEN), opaque(BLUE), opaque(CREAM)],
    );
    let mut list = UiList::new();
    // Pixel for texel: each pixel centre is a texel centre, so nothing is filtered.
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(10.0, 12.0, 2.0, 2.0))
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!(
        near(at(&pixels, 10, 12), RED, 1),
        "{:?}",
        at(&pixels, 10, 12)
    );
    assert!(near(at(&pixels, 11, 12), GREEN, 1));
    assert!(near(at(&pixels, 10, 13), BLUE, 1));
    assert!(near(at(&pixels, 11, 13), CREAM, 1));
    // And only there.
    for (x, y) in [(9, 12), (12, 12), (10, 11), (11, 14), (40, 40)] {
        assert!(near(at(&pixels, x, y), GROUND, 1), "({x}, {y})");
    }
}

#[test]
fn a_turned_image_is_the_image_turned_clockwise_about_the_middle_of_its_rectangle() {
    let r = renderer();
    // Two texels side by side: red on the left, green on the right, in a rectangle 24 wide and 8
    // high about (32, 32).
    let image = bitmap(7, 2, &[opaque(RED), opaque(GREEN)]);
    let draw = |image_in: UiImage| {
        let mut list = UiList::new();
        assert!(put(&r, &mut list, &image, image_in));
        r.render_ui_offscreen(EDGE as u32, MIDTONE, &list)
    };
    let rect = UiRect::new(20.0, 28.0, 24.0, 8.0);
    let plain = draw(UiImage::new(rect));
    assert!(near(at(&plain, 24, 32), RED, 1));
    assert!(near(at(&plain, 40, 32), GREEN, 1));
    assert!(near(at(&plain, 32, 22), GROUND, 1));
    // A quarter turn clockwise: what was on the right is below, what was on the left above; the
    // rectangle stands up, 8 wide and 24 high, about the same middle.
    let turned = draw(UiImage::new(rect).turn(90.0));
    assert!(
        near(at(&turned, 32, 22), RED, 1),
        "{:?}",
        at(&turned, 32, 22)
    );
    assert!(
        near(at(&turned, 32, 42), GREEN, 1),
        "{:?}",
        at(&turned, 32, 42)
    );
    for (x, y) in [(22, 32), (42, 32), (26, 22), (38, 42), (32, 18), (32, 46)] {
        assert!(
            near(at(&turned, x, y), GROUND, 1),
            "({x}, {y}) is outside it"
        );
    }
    // A turn of a half is the image the other way round, in the same place.
    let half = draw(UiImage::new(rect).turn(180.0));
    assert!(near(at(&half, 24, 32), GREEN, 1));
    assert!(near(at(&half, 40, 32), RED, 1));
    // The clip does not turn: what is outside it is not drawn, turned or not.
    let cut = draw(
        UiImage::new(rect)
            .turn(90.0)
            .clip(UiRect::new(0.0, 0.0, 64.0, 32.0)),
    );
    assert!(near(at(&cut, 32, 22), RED, 1));
    assert!(near(at(&cut, 32, 42), GROUND, 1));
}

#[test]
fn an_image_that_is_half_transparent_blends_in_linear_light_not_darker() {
    // Premultiplied sRGB: the stored colour is `encoded × alpha`. Read as an sRGB texture it
    // would be decoded as if it were an encoded colour and every soft edge would come out
    // dark; the blend must be the colour at half alpha over the ground, in linear light.
    let r = renderer();
    let half = texel(RED.0, RED.1, RED.2, 0x80);
    let image = bitmap(2, 1, &[half]);
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(8.0, 8.0, 8.0, 8.0))
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    let expected = bytes(LinearRgba::from_srgb(RED.0, RED.1, RED.2).over(128.0 / 255.0, MIDTONE));
    let got = at(&pixels, 12, 12);
    assert!(near(got, expected, 3), "got {got:?}, expected {expected:?}");
    // The wrong reading (decode the product) is further than that from the right one.
    let wrong =
        bytes(LinearRgba::from_srgb(half[0], half[1], half[2]).over(128.0 / 255.0, MIDTONE));
    assert!(!near(wrong, expected, 8), "the guard cannot tell {wrong:?}");
}

#[test]
fn a_tint_paints_the_shape_with_the_images_alpha() {
    let r = renderer();
    // Opaque, clear, half, opaque: the colours the file had are of no matter.
    let image = bitmap(
        3,
        4,
        &[
            opaque(RED),
            texel(0, 0, 0, 0),
            texel(GREEN.0, GREEN.1, GREEN.2, 0x80),
            opaque(BLUE),
        ],
    );
    let paint_in = LinearRgba::from_srgb(CREAM.0, CREAM.1, CREAM.2);
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(8.0, 8.0, 4.0, 1.0)).tint(tint(paint_in, 1.0))
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!(near(at(&pixels, 8, 8), CREAM, 1), "{:?}", at(&pixels, 8, 8));
    assert!(
        near(at(&pixels, 9, 8), GROUND, 1),
        "a clear texel paints nothing"
    );
    let half = bytes(paint_in.over(128.0 / 255.0, MIDTONE));
    assert!(
        near(at(&pixels, 10, 8), half, 3),
        "{:?}",
        at(&pixels, 10, 8)
    );
    assert!(near(at(&pixels, 11, 8), CREAM, 1));
}

#[test]
fn a_cover_crop_shows_the_middle_of_the_image_and_leaves_the_rest_out() {
    let r = renderer();
    // Four texels across; the rectangle is two pixels, cut to the middle two.
    let image = bitmap(
        4,
        4,
        &[opaque(RED), opaque(GREEN), opaque(BLUE), opaque(CREAM)],
    );
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(8.0, 8.0, 2.0, 1.0)).crop(UiRect::new(0.25, 0.0, 0.5, 1.0))
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!(near(at(&pixels, 8, 8), GREEN, 1), "{:?}", at(&pixels, 8, 8));
    assert!(near(at(&pixels, 9, 8), BLUE, 1), "{:?}", at(&pixels, 9, 8));
    // Neither end of the file is anywhere: not in the rectangle, not at its antialiased edge.
    assert!(near(at(&pixels, 7, 8), GROUND, 1));
    assert!(near(at(&pixels, 10, 8), GROUND, 1));
}

#[test]
fn an_image_has_the_corners_clip_and_opacity_of_a_box() {
    let r = renderer();
    let white = bitmap(5, 1, &[opaque((255, 255, 255))]);
    let rounded = |image: UiImage| {
        let mut list = UiList::new();
        assert!(put(&r, &mut list, &white, image));
        r.render_ui_offscreen(EDGE as u32, MIDTONE, &list)
    };
    // Corners: the square corner's pixel is outside, the middle of a side and the centre in.
    let pixels = rounded(UiImage::new(UiRect::new(8.0, 8.0, 32.0, 32.0)).radii([12.0; 4]));
    assert!(
        near(at(&pixels, 8, 8), GROUND, 1),
        "{:?}",
        at(&pixels, 8, 8)
    );
    assert!(near(at(&pixels, 39, 39), GROUND, 1));
    assert_eq!(at(&pixels, 24, 8), (255, 255, 255));
    assert_eq!(at(&pixels, 24, 24), (255, 255, 255));
    // Clip: nothing past it.
    let pixels = rounded(
        UiImage::new(UiRect::new(8.0, 8.0, 32.0, 32.0)).clip(UiRect::new(0.0, 0.0, 20.0, 64.0)),
    );
    assert_eq!(at(&pixels, 19, 24), (255, 255, 255));
    assert!(near(at(&pixels, 21, 24), GROUND, 1));
    // Opacity: half of white over the ground, in linear light.
    let pixels = rounded(UiImage::new(UiRect::new(8.0, 8.0, 32.0, 32.0)).opacity(0.5));
    let expected = bytes(WHITE.over(0.5, MIDTONE));
    assert!(
        near(at(&pixels, 24, 24), expected, 2),
        "{:?}",
        at(&pixels, 24, 24)
    );
}

#[test]
fn an_image_is_cut_by_the_round_corners_of_its_clip() {
    let r = renderer();
    let white = bitmap(6, 1, &[opaque((255, 255, 255))]);
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &white,
        UiImage::new(UiRect::new(0.0, 0.0, 64.0, 64.0)).clipped(round_clip()),
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!(
        near(at(&pixels, 8, 8), GROUND, 1),
        "{:?}",
        at(&pixels, 8, 8)
    );
    assert!(near(at(&pixels, 39, 39), GROUND, 1));
    assert_eq!(at(&pixels, 24, 8), (255, 255, 255));
    assert_eq!(at(&pixels, 24, 24), (255, 255, 255));
    assert!(
        near(at(&pixels, 7, 24), GROUND, 1),
        "nothing past the rectangle"
    );
}

/// A bitmap that costs something to make is asked for by its id first: nothing goes into the list
/// until the renderer has its texture, and then what is drawn is that texture, with no pixels asked
/// for, for as long as the lists name it.
#[test]
fn an_image_is_drawn_from_the_texture_held_without_its_pixels() {
    let r = renderer();
    let one = bitmap(8, 1, &[opaque(RED)]);
    let rect = UiRect::new(8.0, 8.0, 4.0, 4.0);

    let mut list = UiList::new();
    assert!(!r.ui_image_held(&mut list, 8, UiImage::new(rect)));
    assert_eq!(list, UiList::new(), "nothing was put in the list");
    assert!(put(&r, &mut list, &one, UiImage::new(rect)));
    r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);

    let mut next = UiList::new();
    assert!(r.ui_image_held(&mut next, 8, UiImage::new(rect)));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &next);
    let (red, green, blue) = at(&pixels, 9, 9);
    assert!(
        red > 150 && green < 100 && blue < 100,
        "{:?}",
        (red, green, blue)
    );

    // A frame that names nothing lets it go, and it is asked for again.
    r.render_ui_offscreen(EDGE as u32, MIDTONE, &UiList::new());
    assert!(!r.ui_image_held(&mut UiList::new(), 8, UiImage::new(rect)));
}

#[test]
fn an_images_texture_lives_with_the_lists_that_name_it() {
    let r = renderer();
    let held = |r: &Renderer| r.ui_images_held();
    let one = bitmap(6, 1, &[opaque(RED)]);
    let other = bitmap(7, 1, &[opaque(GREEN)]);
    let rect = UiRect::new(8.0, 8.0, 4.0, 4.0);

    let mut list = UiList::new();
    assert!(put(&r, &mut list, &one, UiImage::new(rect)));
    assert!(put(&r, &mut list, &other, UiImage::new(rect)));
    r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert_eq!(held(&r), 2);

    // A frame that names one of them lets the other go (an SVG at a new size is a new id).
    let mut list = UiList::new();
    assert!(put(&r, &mut list, &other, UiImage::new(rect)));
    r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert_eq!(held(&r), 1);

    // The page going away lets go of the rest, drawn or not.
    r.ui_release_images();
    assert_eq!(held(&r), 0);
}

#[test]
fn pixels_that_are_not_a_texture_are_left_out_of_the_list() {
    let r = renderer();
    let mut list = UiList::new();
    let short = UiBitmap {
        id: 8,
        width: 2,
        height: 2,
        pixels: &[0; 12],
    };
    assert!(!r.ui_image(
        &mut list,
        &short,
        UiImage::new(UiRect::new(0.0, 0.0, 4.0, 4.0))
    ));
    let empty = UiBitmap {
        id: 9,
        width: 0,
        height: 0,
        pixels: &[],
    };
    assert!(!r.ui_image(
        &mut list,
        &empty,
        UiImage::new(UiRect::new(0.0, 0.0, 4.0, 4.0))
    ));
    assert!(list.is_empty());
}

#[test]
fn a_crop_blown_up_reads_nothing_beyond_its_edge() {
    let r = renderer();
    // Four texels across, the rectangle cut to the middle two and drawn eight pixels to a texel:
    // the filter at its ends is half a texel from the red and the cream on the other side of the
    // cut, and must not take any of them.
    let image = bitmap(
        10,
        4,
        &[opaque(RED), opaque(GREEN), opaque(BLUE), opaque(CREAM)],
    );
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(8.0, 8.0, 16.0, 2.0)).crop(UiRect::new(0.25, 0.0, 0.5, 1.0))
    ));
    let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert!(near(at(&pixels, 8, 8), GREEN, 1), "{:?}", at(&pixels, 8, 8));
    assert!(
        near(at(&pixels, 23, 8), BLUE, 1),
        "{:?}",
        at(&pixels, 23, 8)
    );
    // Across the cut's middle the two blend, and the colours of the file's ends are in none.
    for x in 8..24 {
        let (red, _, blue) = at(&pixels, x, 8);
        assert!(
            red <= GREEN.0 + 1 || blue >= GREEN.2,
            "({x}) leans toward the red end: {:?}",
            at(&pixels, x, 8)
        );
        assert!(
            at(&pixels, x, 8).0 <= RED.0.min(0xa0),
            "({x}) took the cream: {:?}",
            at(&pixels, x, 8)
        );
    }
}

#[test]
fn an_image_drawn_far_smaller_than_its_file_is_its_average_and_not_a_sample_of_it() {
    let r = renderer();
    // One-pixel black and white checks, 63 to a side, drawn 9 to a side: seven texels a pixel,
    // and every pixel's centre is a texel's centre, so read at the file's finest level each
    // pixel would be one check — black or white, and the other when the image moves by a
    // pixel. Its average is grey.
    let black = opaque((0, 0, 0));
    let white = opaque((255, 255, 255));
    let side = 63u32;
    let mut pixels = Vec::new();
    for y in 0..side {
        for x in 0..side {
            pixels.push(if (x + y) % 2 == 0 { black } else { white });
        }
    }
    let image = bitmap(11, side, &pixels);
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(8.0, 8.0, 9.0, 9.0))
    ));
    let painted = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    for y in 8..17 {
        for x in 8..17 {
            // About half black and half white, which the shader decodes and the target
            // encodes again.
            assert!(
                near(at(&painted, x, y), (0x80, 0x80, 0x80), 24),
                "({x}, {y}): {:?}",
                at(&painted, x, y)
            );
        }
    }
    // At its own size the same file is the checks themselves: the chain is not read.
    let mut list = UiList::new();
    assert!(put(
        &r,
        &mut list,
        &image,
        UiImage::new(UiRect::new(0.0, 0.0, 63.0, 63.0))
    ));
    let painted = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
    assert_eq!(at(&painted, 10, 10), (0, 0, 0));
    assert_eq!(at(&painted, 11, 10), (255, 255, 255));
}

#[test]
fn a_rectangle_with_no_area_paints_nothing_and_harms_nothing() {
    let r = renderer();
    let image = bitmap(12, 1, &[opaque(RED)]);
    for rect in [
        UiRect::new(20.0, 20.0, 0.0, 8.0),
        UiRect::new(20.0, 20.0, 8.0, 0.0),
        UiRect::new(20.0, 20.0, 0.0, 0.0),
    ] {
        let mut list = UiList::new();
        assert!(put(&r, &mut list, &image, UiImage::new(rect)));
        // A real one after it, to see that the empty one broke nothing.
        assert!(put(
            &r,
            &mut list,
            &image,
            UiImage::new(UiRect::new(40.0, 40.0, 4.0, 4.0))
        ));
        let pixels = r.render_ui_offscreen(EDGE as u32, MIDTONE, &list);
        for (x, y) in [(19, 20), (20, 20), (20, 24), (21, 21), (28, 28)] {
            assert!(near(at(&pixels, x, y), GROUND, 1), "{rect:?} ({x}, {y})");
        }
        assert!(near(at(&pixels, 42, 42), RED, 1));
    }
}
