//! The draw list of one frame.
//!
//! `bt-core`'s `frame()` sink fills this directly: the grid coordinate is
//! converted to pixels here and enters the layout the GPU will see. The
//! renderer reads "what to draw" from here and does not know "what it means".
//!
//! **Ten lists (plus the dock's two effect lists, the selection's two and the
//! search's four), three surfaces, three pipelines** (of the lists here; the
//! effects belong to the fifth, `glyph_fx`). The lists come in quad/triple
//! groups per surface: the grid's four (command block stripes, backgrounds,
//! glyphs, rule lines), the dock's three (`dock_bg`/`dock_glyphs`/
//! `dock_rules`) and the fill band's three (`fill_bg`/`fill_glyphs`/
//! `fill_rules`). What separates the groups is not order but **coordinate
//! space**: each surface has its own `setViewport` and the row numbers are
//! surface-local, so they could not be told apart in a single list
//! ([`crate::Renderer`]). The pipelines, on the other hand, are three and
//! surface-independent: stripes and backgrounds go to `cell_bg`'s, glyphs and
//! rule lines to `cell`'s, and the caret to the sibling fragment (`caret`)
//! that shares `cell_bg`'s vertex. The selection's list belongs to the
//! sixth pipeline (`selection`): the same `Instance`, its own vertex and a
//! corner-masked fragment; the search's four lists (two each on the grid
//! and on the band, one per role) share the same pipeline. The reason the
//! lists within a group stay separate is draw order — glyphs must come on top
//! of backgrounds and rules on top of glyphs, and in a single list the order
//! would get mixed cell by cell. Glyph and rule being in separate lists is
//! the continuation of the same sentence: both go through the same pipeline
//! but the strikeout must be drawn after the letter under it. The stripe
//! shares `cell_bg` with the backgrounds but its list is separate and the
//! reason is not order but **lifetime**: [`Frame::move_caret`] trims the
//! background list, while the stripe must stay as it was in a motion frame
//! (see [`Frame::stripes`]).

use std::mem::offset_of;

use bt_atlas::{Face, RuleKind, Shaped, SizeClass};
use bt_core::{
    Block, ButtonState, CaretShape, CaretStyle, Cell, ClusterId, Clusters, ContentEdge, DockButton,
    Leads, LinearRgba, Picture, Pictures, SearchRun, SelectionRun, TrackBlock, TrackMark,
    UnderlineStyle, UnfocusedCaret,
};
use pencere_view::bands;

use crate::arrival::dust::{self, HOT_LENGTH_PT, Zone};
use crate::arrival::{Scene, WAVE_REACH_PT};
use crate::glyph_fx::{Fx, GlyphFx, Kind};
use crate::metrics::CellMetrics;
use crate::scrollbar::{HAIRLINE_ALPHA, Look, ScrollbarLayout, TRACK_ALPHA};
use crate::slots::Above;

/// Identical to `shaders/cell_bg.wgsl` -> `Instance`, field by field.
///
/// Not exposed outside the crate: this is a GPU byte layout, whereas
/// `bt-core`'s `Cell` is a grid coordinate that carries meaning. Making the
/// two the same type would nail the cell model to the shader layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Instance {
    pos: [f32; 2],
    size: [f32; 2],
    /// **Linear** RGBA. The target is `BGRA8Unorm_sRGB` and the ROP does the
    /// encoding: a second gamma correction on the shader side would encode the
    /// palette twice. Its source is `bt_core::color::linear_rgba`.
    rgba: [f32; 4],
}

// In MSL float2 is 8-aligned and float4 16-aligned; in Rust everything is
// 4-aligned but the field offsets and the stride coincide. These are the
// three numbers being pinned — if one drifts the GPU reads the wrong
// colour/position throughout and the symptom is silent. (`pos` being at 0 is
// `repr(C)`'s definition, not something to assert.) These pin only THIS
// side; the MSL side has its own `static_assert`s.
const _: () = assert!(size_of::<Instance>() == 32);
const _: () = assert!(offset_of!(Instance, size) == 8);
const _: () = assert!(offset_of!(Instance, rgba) == 16);

/// `Instance`'s field offsets, for the wgpu vertex layout
/// (`crate::renderer`): the fields are private and `offset_of!` only sees
/// them here. The layout's second consumer is fed from next to the asserts,
/// not from three hand-written numbers.
pub(crate) const INSTANCE_OFFSETS: [u64; 3] = [
    offset_of!(Instance, pos) as u64,
    offset_of!(Instance, size) as u64,
    offset_of!(Instance, rgba) as u64,
];

/// Identical to `shaders/cell.wgsl` -> `GlyphInstance`, field by field.
///
/// **No `size`, no uv size**: in this set every glyph is exactly one cell
/// tall (fixed slot grid) and both are constant across the
/// frame, so they are passed as uniforms rather than per instance. The gain
/// is not just bandwidth: the `{pos, size, uv0, rgba}` layout comes to 40
/// bytes in Rust and 48 in MSL (`float4` is 16-aligned, `[f32; 4]` 4) and
/// would only map with a padding field that exists purely for alignment. As
/// it is, the two sides overlap without padding and the stride is the same
/// 32 as `Instance`'s.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GlyphInstance {
    /// Top-left corner of the cell, pixels.
    pub(crate) pos: [f32; 2],
    /// Top-left corner of the slot in the atlas, a **normalized** texture coordinate.
    pub(crate) uv0: [f32; 2],
    /// Foreground, **linear** RGBA; the same space and the same warning as `Instance.rgba`.
    pub(crate) rgba: [f32; 4],
}

// The same rationale as `Instance`, the same pair of ties.
const _: () = assert!(size_of::<GlyphInstance>() == 32);
const _: () = assert!(offset_of!(GlyphInstance, uv0) == 8);
const _: () = assert!(offset_of!(GlyphInstance, rgba) == 16);

/// `GlyphInstance`'s field offsets, for the wgpu vertex layout
/// (`crate::renderer`): fed from next to the asserts, like
/// [`INSTANCE_OFFSETS`].
pub(crate) const GLYPH_INSTANCE_OFFSETS: [u64; 3] = [
    offset_of!(GlyphInstance, pos) as u64,
    offset_of!(GlyphInstance, uv0) as u64,
    offset_of!(GlyphInstance, rgba) as u64,
];

/// Identical to `shaders/glyph_fx.wgsl` -> `FxInstance`, field by field: the
/// instance of the dock's typing effects.
///
/// **A sibling of [`GlyphInstance`], not an extension of it**: the stride of
/// all the glyph lists would grow for a handful of animated glyphs. The
/// first three fields are in the same places as its, the fourth is the
/// effect's parameters:
///
/// - `fx[0]` — progress `t`, `0..=1`; the curve is in the shader.
/// - `fx[1]` — effect id, plane and half in **one small integer**
///   (`id | plane << 5 | half << 6`), as an `f32`: an integer is represented
///   exactly in `f32`, and had it been carried as a bit pattern
///   (`from_bits`) a small pattern could be treated as a denormal and
///   flushed to zero in `flat` interpolation.
/// - `fx[2]` — seed ([`crate::glyph_fx::Fx::seed`]).
/// - `fx[3]` — spare, zero.
///
/// The layout has no padding: `float2` is 8-aligned, `float4` 16 → 0/8/16/32,
/// stride 48.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FxInstance {
    pub(crate) pos: [f32; 2],
    pub(crate) uv0: [f32; 2],
    pub(crate) rgba: [f32; 4],
    pub(crate) fx: [f32; 4],
}

const _: () = assert!(size_of::<FxInstance>() == 48);
const _: () = assert!(offset_of!(FxInstance, uv0) == 8);
const _: () = assert!(offset_of!(FxInstance, rgba) == 16);
const _: () = assert!(offset_of!(FxInstance, fx) == 32);

/// `FxInstance`'s field offsets, for the wgpu vertex layout
/// (`crate::renderer`): fed from next to the asserts, like
/// [`INSTANCE_OFFSETS`].
pub(crate) const FX_INSTANCE_OFFSETS: [u64; 4] = [
    offset_of!(FxInstance, pos) as u64,
    offset_of!(FxInstance, uv0) as u64,
    offset_of!(FxInstance, rgba) as u64,
    offset_of!(FxInstance, fx) as u64,
];

/// Identical, field by field, to the `cursor_rect`/`cursor_rgba` fields of
/// `shaders/cell.wgsl` → `Immediates`: the caret's **pixel** rectangle and the
/// colour of the text that remains under the block.
///
/// A **uniform**, not an instance: there is a single caret across the frame
/// and every fragment going through the `cell` pipeline looks at it. The two
/// values are in one `#[repr(C)]` struct because they answer one question
/// ("is this fragment under the block, and if so what colour") and a single
/// binding means a single layout contract — had they been bound separately
/// there would be no offset left to pin either.
///
/// The rectangle is min/max (`x0, y0, x1, y1`), not corner+size: the
/// fragment test comes down to two comparisons with no addition. **An
/// invisible caret is a degenerate rectangle** (all zero: `x >= 0 && x < 0`
/// is true for no fragment) — there is no second flag in the shader, because
/// a flag and a rectangle would be two truths that could drift apart.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CursorBlock {
    /// `[x0, y0, x1, y1]`, pixels; top-left origin — the same space as the
    /// fragment's `[[position]]`.
    rect: [f32; 4],
    /// **Linear** RGBA of the text that remains under the block; the same
    /// space and the same warning as `Instance.rgba`. Its source is
    /// `bt_core::Cursor::text`, so the decision is `bt-core`'s.
    rgba: [f32; 4],
}

// The same rationale as `Instance`, the same pair of ties; the MSL side has
// its own `static_assert`s.
const _: () = assert!(size_of::<CursorBlock>() == 32);
const _: () = assert!(offset_of!(CursorBlock, rgba) == 16);

/// The caret's instance in this frame: position and colour.
///
/// A separate type because the caret has **two slots** (grid and dock) and
/// both carry the same data; keeping two `Option<Instance>`s would mean
/// writing `size` twice. The cell size is `Frame`'s own field, so it is not
/// here.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Caret {
    /// Top-left corner, in pixels **in window space**.
    at: [f32; 2],
    /// The block's colour; the alpha arrives baked in during the fade mode.
    rgba: [f32; 4],
}

impl Caret {
    /// Converts to an instance; the caller supplies the cell size, shape, rule
    /// thickness and halo margin ([`Frame`]'s fields).
    ///
    /// **The quad swells by the halo margin**, the painted rectangle does not:
    /// the halo lives outside the paint and the fragment draws it from the
    /// distance **outside** the rectangle. The swelling is only here, because
    /// slot selection ([`Frame::push_caret`]) **must** look at the unswollen
    /// rectangle — had the halo enlarged the footprint and moved the caret
    /// into the dock slot, the caret would be drawn after the grid's glyphs
    /// and paint over the letter beneath it (the same trap was fallen into
    /// once before).
    fn instance(self, cell_px: (f32, f32), shape: CaretShape, rule: f32, glow: f32) -> Instance {
        let (pos, size) = caret_painted_rect(self.at, cell_px, shape, rule);
        Instance {
            pos: [pos[0] - glow, pos[1] - glow],
            size: [size[0] + glow * 2.0, size[1] + glow * 2.0],
            rgba: self.rgba,
        }
    }
}

/// The halo's margin, as a **ratio of the left margin**.
///
/// **Chosen, not measured**, and corrected once by eye: the margin was
/// initially the whole left margin (~8 px at the default point size) and as
/// the halo grew as wide as the caret itself the result was neon rather than
/// a "box shadow" — which was what the user said at first glance. Half of it
/// stays in the shadow range.
///
/// A ratio, because the margin's source is still single:
/// `CellMetrics::gutter_px`. There is no second design constant and the halo
/// grows when the point size grows.
///
/// It came down in two rounds: whole left margin → half → **two fifths**;
/// both by eye.
///
/// **This is a floor**, not the setting itself: `[terminal] cursor_glow` is
/// its **multiplier** ([`bt_core::CaretStyle`]). Keeping the constant here
/// preserves the "no second design constant" rule — the user scales the
/// design's measure, they do not invent a new measure.
pub(crate) const CARET_GLOW_RATIO: f32 = 0.4;

/// The halo's peak alpha — this at the rectangle's edge, zero at the tip of
/// the halo margin.
///
/// **Chosen, not measured**, and again corrected by eye: 0.35 glowed around a
/// gold block. What was wanted is "a clean, light design touch like a box
/// shadow", that is, an alpha at shadow scale. It is **multiplied** by the
/// caret's own alpha, so when the blink goes dark the halo goes dark too
/// and no second path is written.
///
/// It came down in two rounds: 0.35 → 0.14 → **0.10**; both by eye. Like
/// [`CARET_GLOW_RATIO`] it is a **floor**: `cursor_glow` scales it with the
/// same multiplier, because margin and alpha are one feeling.
const CARET_GLOW_ALPHA: f32 = 0.10;

/// The caret's corner radius, in pixels — **including its clamp**.
///
/// The clamp is here, not in the shader: there must be a single party that
/// decides the radius's value and that party is the one that knows the cell
/// size. `caret_fragment` keeps its own `min` but that is a **mathematical
/// precondition, not a policy** (the SDF wants the radius not to exceed half
/// the extent); this function chooses the value. Tests read from here too,
/// otherwise the formula would have a third writer.
///
/// The ratio is an **argument**, not a constant: it comes from the
/// setting ([`bt_core::CaretStyle`]) and its default has a single owner,
/// `bt-core` ([`bt_core::CURSOR_RADIUS`]).
pub(crate) fn caret_radius_px(cell_px: (f32, f32), ratio: f32) -> f32 {
    (cell_px.1 * ratio)
        .min(cell_px.0 / 2.0)
        .min(cell_px.1 / 2.0)
}

/// The selection shape's corner radius, as a ratio of the cell **height** —
/// a design constant, not a measured number.
///
/// **Separate** from the caret's ratio ([`bt_core::CURSOR_RADIUS`]) and more
/// than twice as large: the selection is a surface wrapping a block of text,
/// whereas the caret is a block one cell tall — the same pixel radius made
/// the corner invisible on the selection (a by-eye check, the
/// user: "you could increase the radius value a bit"; at 13pt@2x ≈3 px → ≈7
/// px). A ratio, not pixels: the corner grows with Cmd +/−. The clamp is from
/// [`caret_radius_px`]: on a one-cell selection the radius does not exceed
/// half the cell's short side, so the shape is not broken even if it becomes
/// a pill. The user's `cursor_radius` does not touch this (the key
/// is the caret's).
pub const SELECTION_RADIUS: f32 = 0.22;

/// The caret's **two** rectangles; both are top-left corner + size, window space.
///
/// The invariant ("one place, two consumers") is not broken, it was
/// **under-defined**: the area a caret paints and the area in which it
/// inverts the text beneath are not the same thing. On a solid caret the two
/// are equal; **on a hollow caret there is paint but no opaque interior** —
/// the inversion rests on the painted ground.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CaretRects {
    /// The area where the fragment draws the body — the halo lives **outside** it.
    painted: ([f32; 2], [f32; 2]),
    /// The inversion's area ([`CursorBlock`]). An empty rectangle = no
    /// inversion, not a separate flag.
    opaque: ([f32; 2], [f32; 2]),
}

/// How thick the caret's bar and line are, in pixels: the font's underline metric (`rule`),
/// one pixel at the least and the cell's short side at the most. Public because the page of a
/// pane is told it (as points, `bt-shell-common`'s terminal look), so that an editor's caret
/// is as thick as the terminal's.
///
/// **`min`+`max`, not `clamp`**: `f32::clamp` wants `min <= max` and `Frame::default()`'s cell is
/// `(0.0, 0.0)`: a `push_caret` arriving without `clear` would **panic** inside the display link
/// callback. At a zero cell the thickness also stays zero, i.e. a caret that is not drawn.
pub fn caret_thickness_px(cell_px: (f32, f32), rule: f32) -> f32 {
    rule.max(1.0).min(cell_px.0.min(cell_px.1))
}

/// The caret's rectangles: top-left corner and size, in pixels **in window
/// space**.
///
/// **One place, two consumers:** the painted quad ([`Caret::instance`]) and
/// the inversion rectangle ([`CursorBlock`]). Had they been written
/// separately one would narrow while the other stayed at the whole cell, and
/// the symptom would be silent — the letter under a thin bar would look
/// inverted across the whole cell.
///
/// **The thickness is not made up:** it comes from the font's own underline
/// metric (`CellMetrics::rule_px`), the chevron's precedent. It cannot exceed
/// the cell — at a small point size the metric can come out larger than the
/// cell and the caret would spill into the neighbouring cell.
fn caret_painted_rect(
    at: [f32; 2],
    cell_px: (f32, f32),
    shape: CaretShape,
    rule: f32,
) -> ([f32; 2], [f32; 2]) {
    let thick = caret_thickness_px(cell_px, rule);
    match shape {
        CaretShape::Block => (at, [cell_px.0, cell_px.1]),
        // At the **bottom** of the cell, not at the font's underline
        // position: that position is just below the baseline and there the
        // caret would cut off the tail of a `g`. What is taken from the
        // metric is the **thickness**, not the position.
        CaretShape::Underline => ([at[0], at[1] + cell_px.1 - thick], [cell_px.0, thick]),
        CaretShape::Beam => (at, [thick, cell_px.1]),
    }
}

/// Adds the inversion area on top of [`caret_painted_rect`].
///
/// **The painted area does not know the focus** and must not: a hollow caret
/// occupies the same place, it just does not paint its interior. The only
/// thing that depends on focus is the opaque interior.
fn caret_rect(
    at: [f32; 2],
    cell_px: (f32, f32),
    shape: CaretShape,
    rule: f32,
    hollow: bool,
) -> CaretRects {
    let rect = caret_painted_rect(at, cell_px, shape, rule);
    CaretRects {
        painted: rect,
        // **A hollow caret has no opaque interior.** The inversion rests on
        // the painted ground: the letter under an unpainted pixel must stay
        // in its own colour, otherwise the text in the middle of the frame
        // would be drawn in the ground colour and become **invisible**. The
        // empty rectangle is not a separate flag, it is `CursorBlock`'s own
        // contract ("an invisible caret is a degenerate rectangle").
        opaque: if hollow {
            ([0.0, 0.0], [0.0, 0.0])
        } else {
            rect
        },
    }
}

/// One of the context row's non-glyph entries: which list it is in, its index
/// there and its column on the row ([`Frame::set_context_trailing`]).
#[derive(Clone, Copy)]
struct ContextMark {
    list: ContextList,
    index: usize,
    col: u16,
}

/// The dock lists a [`ContextMark`] can point into.
#[derive(Clone, Copy)]
enum ContextList {
    Bg,
    Rules,
}

/// A glyph to draw — **without uv**.
///
/// Which slot the character falls into is not known here and must not be:
/// slot resolution borrows the atlas `&mut` and this list is filled in
/// `Session::frame`'s sink, i.e. without touching the `Renderer` at all.
/// Hoisting the resolution into the sink would keep the atlas borrow alive
/// across `draw` and give a `BorrowMutError` on the first frame with a glyph
/// (`link.rs` holds `frame` exactly that way). This split also gives a free
/// guarantee: the whole frame is drawn with **one** atlas generation, with no
/// generation counter needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GlyphCell {
    pub(crate) pos: [f32; 2],
    pub(crate) ch: char,
    /// Which font face to rasterize from; [`face`]'s translation of
    /// `(bold, italic)`. [`GlyphInstance`] does **not** carry it: uv0 encodes
    /// the slot, and the slot already encodes the face.
    pub(crate) face: Face,
    /// Which point-size class to rasterize from; an axis **orthogonal** to
    /// the face.
    ///
    /// Its only producer is [`Frame::push_dock`] and its only value is
    /// `Small` on the dock's context row. A separate list was not opened and
    /// the reason is the encode: `GlyphInstance` is not affected by this
    /// either (uv0 encodes the slot), so the small glyph is drawn in the same
    /// list, in the same draw call and with the same `cell_px` uniform. The
    /// quad stays large and the small letter sits on its left edge;
    /// neighbouring quads overlap but the overlapping pixels are transparent
    /// and the blend is `SourceAlpha`, so the letter underneath is not
    /// damaged.
    pub(crate) size: SizeClass,
    pub(crate) rgba: [f32; 4],
    /// The boundary's `Cell::wide`: whether this is the head cell of a
    /// character **two columns** wide.
    ///
    /// The field is **not** `half` and this is deliberate: the answer to
    /// "which half" is born in the ink gate, i.e. in `Atlas::slot`, and this
    /// list never sees the atlas (the reason the type has no uv is right
    /// above). The fan-out is therefore in `slots::fan`: there the atlas is
    /// already borrowed and the cell size is at hand.
    pub(crate) wide: bool,
    /// The boundary's `Cell::cluster`: the emoji sequence's id in the
    /// list's **own** table — the grid and the fill band use
    /// [`Frame::clusters`], the dock [`Frame::dock_clusters`], the ghosts
    /// [`Frame::fx_clusters`]. The string goes into the atlas at fan-out
    /// time (`slots::fan`, `Atlas::intern`), like `ch`: this list does not see
    /// the atlas.
    pub(crate) cluster: Option<ClusterId>,
    /// The boundary's column and row, in the list's own coordinates (the
    /// grid's, the fill band's or the dock's); what the shaping pass reads a
    /// row of cells by — `pos` is pixels, shifted by margins and scrolling,
    /// and says nothing about which cell is next to which.
    pub(crate) col: u16,
    pub(crate) row: u16,
    /// The glyph the font's own rules draw this cell as when it is not the
    /// character's own (`Atlas::shape_row`; a masked letter, an alternate),
    /// `None` for a character drawn as itself.
    ///
    /// Written **after** the list is built, by [`Frame::shape_grid`] and
    /// [`Frame::shape_dock`]: the sink does not see the atlas (the reason is
    /// above). It lives on the cell, not in a side table, because the typing
    /// effects copy cells: an arrival is the dock's glyph itself and so carries
    /// the answer, where a table by position would have to be found again.
    pub(crate) glyph: Option<Shaped>,
    /// The boundary's `Cell::continues`: this cell's row runs on from the row
    /// above it as one logical line. What lets the shaping pass read the
    /// rows a wrap split as the text they are ([`slots::shape_cells`]).
    pub(crate) continues: bool,
}

/// Takes the joined shape the cell at `(row, col)` draws a slice of back to
/// the characters of its cells ([`Frame::unjoin_grid`]). A cell that is not
/// part of one, or is not there, changes nothing.
fn unjoin(cells: &mut [GlyphCell], row: u16, col: u16) {
    let Some(shape) = cells
        .iter()
        .find(|cell| (cell.row, cell.col) == (row, col))
        .and_then(|cell| cell.glyph)
        .filter(|shape| shape.joined())
    else {
        return;
    };
    let first = col.saturating_sub(u16::from(shape.slice));
    let covered = first..first + u16::from(shape.cells);
    for cell in cells.iter_mut().filter(|cell| {
        cell.row == row
            && covered.contains(&cell.col)
            && cell
                .glyph
                .is_some_and(|other| (other.glyph, other.cells) == (shape.glyph, shape.cells))
    }) {
        cell.glyph = None;
    }
}

/// Moves a cluster id from the `from` table to the `to` table: lists
/// that outlive their source (typing effects) copy the string into their own
/// tables. An id not found in the source is `None` — the glyph is drawn with
/// its base character, not with a wrong string.
pub(crate) fn copy_cluster(
    id: Option<ClusterId>,
    from: &Clusters,
    to: &mut Clusters,
) -> Option<ClusterId> {
    id.and_then(|id| from.get(id))
        .and_then(|text| to.push(text))
}

/// A typing effect to draw: its glyph and the effect's parameters — without
/// uv, for the same reason as [`GlyphCell`] (slot resolution at `encode`
/// time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FxCell {
    pub(crate) glyph: GlyphCell,
    /// `Some` → the effect draws this rule sprite at the glyph's position and
    /// colour instead of the glyph's character (the dock's › arriving).
    pub(crate) rule: Option<RuleKind>,
    /// Progress, `0..=1`.
    pub(crate) t: f32,
    /// The shader's effect id ([`crate::glyph_fx`]).
    pub(crate) effect: u32,
    pub(crate) seed: f32,
}

/// A rule line to draw — [`GlyphCell`]'s sibling and uv-less for the same
/// reason: slot resolution happens where the atlas borrow lives
/// (`encode_glyphs`).
///
/// It carries no face because rules are independent of the face (the line
/// under bold text is not bold); the caller always asks for them with
/// [`Face::Regular`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RuleCell {
    pub(crate) pos: [f32; 2],
    pub(crate) kind: RuleKind,
    pub(crate) rgba: [f32; 4],
}

/// `bt_core`'s SGR flags → `bt_atlas`'s font face.
///
/// **The translation is here because it is the only place.** `bt-atlas` does
/// not see `bt-core` and must not: that edge would pull `alacritty_terminal`
/// into the pure-CoreText crate (a dependency is an
/// architectural decision); `bt-gpu` is the only layer that sees both. Their
/// four variants are the same but **their reasons are separate** — one is SGR
/// 1/3 semantics, the other a CoreText trait. If they are merged because
/// "they look the same", the layer direction inverts: the merged type would
/// go either into `bt-core` (`bt-atlas` cannot see it) or into `bt-atlas`
/// (`bt-core` cannot see it).
fn face(bold: bool, italic: bool) -> Face {
    match (bold, italic) {
        (false, false) => Face::Regular,
        (true, false) => Face::Bold,
        (false, true) => Face::Italic,
        (true, true) => Face::BoldItalic,
    }
}

/// The palette's colour + this frame's opacity.
///
/// The alpha does **not** go into [`LinearRgba`] and this is a consequence of
/// the layer rule: that type carries the palette's space (`bt-core`), whereas
/// opacity is this frame's drawing state. Opening an alpha field on the theme
/// would spawn a second truth that could be read as "translucent accent";
/// here only the last component changes.
fn with_alpha(rgba: LinearRgba, alpha: f32) -> [f32; 4] {
    let [r, g, b, _] = rgba.to_array();
    [r, g, b, alpha]
}

/// `rgba` at `share` of its own opacity. `1.0` returns it untouched.
fn faded(rgba: [f32; 4], share: f32) -> [f32; 4] {
    let [r, g, b, a] = rgba;
    [r, g, b, a * share]
}

/// How wide a line is when `share` of it is drawn: a whole number of pixels
/// (an edge that does not land on the device grid would fade), and exactly
/// `width_px` when all of it is — so a surface without a scene is today's
/// to the bit.
fn drawn(width_px: f32, share: f32) -> f32 {
    if share >= 1.0 {
        width_px
    } else {
        (width_px * share).round()
    }
}

/// Underline variant → rule sprite; [`UnderlineStyle::None`] wants no line.
///
/// All five variants find their exact counterpart and the `Option` carries
/// only "no line" — [`RuleKind`]'s sixth ([`RuleKind::Strike`]) does not go
/// through this translation, because in SGR strikeout is not a variant of
/// underline but a separate flag.
fn rule_kind(underline: UnderlineStyle) -> Option<RuleKind> {
    match underline {
        UnderlineStyle::None => None,
        UnderlineStyle::Single => Some(RuleKind::Single),
        UnderlineStyle::Double => Some(RuleKind::Double),
        UnderlineStyle::Curl => Some(RuleKind::Curl),
        UnderlineStyle::Dotted => Some(RuleKind::Dotted),
        UnderlineStyle::Dashed => Some(RuleKind::Dashed),
    }
}

/// The dock's colours, one per frame.
///
/// The row count is **not** here: the cells' layout depends on it and
/// the cells are pushed **before** the surface ([`Frame::open_dock`]), so the
/// count is in a separate field written before the cells
/// ([`Frame::set_dock_rows`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockSurface {
    /// The surface's ground; **opaque** (`bt_core::Dock::ground`). During the
    /// slide the grid's overflowing bottom row stays under it.
    ground: [f32; 4],
    /// The **top** hairline that separates the dock from the grid
    /// (`bt_core::Dock::edge`): on a remote session it is a separate colour
    /// so it cannot be the same field as the theme's quiet one.
    edge: [f32; 4],
    /// The theme's quiet hairline: only the progress bar's empty track starts
    /// from it (`bt_core::Dock::separator`).
    separator: [f32; 4],
    /// The context row's tone (`bt_core::Dock::band`), **opaque**: it covers
    /// the row from the middle of the gap above it down to the surface's
    /// bottom edge ([`Frame::dock_ground`]).
    band: [f32; 4],
    /// The filled share of the top line, `0..=1`
    /// ([`Frame::set_dock_progress`]); `None` → the line is entirely `edge`.
    progress: Option<f32>,
    /// The empty track of the progress bar (`bt_core::Dock::track`); drawn only while `progress` is present.
    track: [f32; 4],
    /// The upload row's buttons ([`Frame::set_dock_buttons`]); opening clears
    /// them every frame, so a button exists only in the frame it is told.
    buttons: [Option<DockButton>; 2],
    /// The shadow the surface casts on the content above it, its strength at
    /// the edge in the alpha ([`Frame::set_dock_depth`]); transparent until
    /// told, so a frame that is not told casts none.
    shadow: [f32; 4],
    /// The glow the top edge's meaning casts into the shadow, its strength in
    /// the alpha; `None` while the edge is the plain rim.
    glow: Option<[f32; 4]>,
    /// Whether the glow is cast where the dock has no input row too ([`Frame::set_dock_glow_alone`]).
    glow_alone: bool,
}

impl DockSurface {
    /// The colour the top line is drawn in: its own, or the progress bar's
    /// empty track while an upload fills it.
    fn top_line(&self) -> [f32; 4] {
        if self.progress.is_some() {
            self.track
        } else {
            self.edge
        }
    }
}

/// Alpha of the upload button's fill and border, per state —
/// a **design constant**, the values of the approved design: a resting button
/// is a faint fill and a distinct border, under the pointer both darken, and
/// while pressed the fill goes one shade further.
///
/// The alpha is here, not in `bt-core`: the colour is the palette's (the
/// mark's colour), the opacity is this frame's drawing state ([`with_alpha`]'s
/// rationale).
const fn button_alpha(state: ButtonState) -> (f32, f32) {
    match state {
        ButtonState::Idle => (0.16, 0.38),
        ButtonState::Hover => (0.34, 0.7),
        ButtonState::Pressed => (0.5, 0.7),
    }
}

/// The dock's top line drawn as a wave ([`Frame::dock_wave`]): one quad in
/// **window** space with the `wave_fragment`'s `core` and `shape`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaveDraw {
    pub(crate) instance: Instance,
    /// `(the line's centre y in window space, pixels per point, 0, 0)`.
    pub(crate) core: [f32; 4],
    /// `(resting peak, phase, the ring's front x, the ring's peak)`, all in
    /// pixels but the phase.
    pub(crate) shape: [f32; 4],
}

/// The colours the dust scene is drawn in, linear: the motes' (the text's,
/// moving to the accent as they land) and the accent; with the relative
/// luminance of each and of the ground they are drawn over, which a mote's
/// opacity is fitted to ([`dust::opacity_over`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DustTones {
    text: [f32; 4],
    accent: [f32; 4],
    text_luminance: f32,
    accent_luminance: f32,
    ground_luminance: f32,
}

/// What is too faint to be worth a quad: under half an 8-bit step.
const INVISIBLE: f32 = 1.0 / 512.0;

/// How far above the dock its shadow reaches before it is gone, points —
/// **chosen by eye, from the design**: deep enough to read as a plate standing
/// off the content, short enough to have faded out within the last line of
/// output above it.
pub(crate) const SHADOW_PT: f32 = 12.0;

/// `wave_fragment`'s modes for the plate, in `core.z` (`cell_bg.wgsl`): the
/// shadow above the curve and the fill under it.
const WAVE_SHADOW: f32 = 2.0;
const WAVE_FILL: f32 = 3.0;

/// The diameters and blurs, points, of the woven line's spark: a soft halo
/// and a small brighter core.
const SPARK_HALO_PT: (f32, f32) = (7.0, 2.0);
const SPARK_CORE_PT: (f32, f32) = (2.6, 0.8);

/// One draw of a rounded rectangle: the quad (dock-local), `caret_fragment`'s
/// core in window space and the shape uniform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RoundedDraw {
    pub(crate) instance: Instance,
    pub(crate) core: [f32; 4],
    pub(crate) shape: [f32; 4],
}

/// The share the PTY **reserves** for the dock, in rows: one input row + one
/// context row.
///
/// Two, because the dock's design is two rows: on top
/// `>` + ZLE's display, below `[folder] | [branch]`. The share is deducted
/// from the grid's height, so enlarging the number later would mean a second
/// `TIOCSWINSZ` that shortens the user's window by a row.
///
/// **Reserved, not drawn**: the dock's drawn band grows with the number
/// of input rows ([`band_px`]) but this share **never changes** — the shell
/// sees no SIGWINCH, the grid makes room by being offset upward in the
/// drawing.
///
/// A constant of this crate because this crate does the drawing; `bt-shell`
/// **consumes** it in the grid arithmetic (`split_into_grid`) and keeps no
/// second copy — the same discipline as the share being carried with
/// `CellMetrics`.
pub const DOCK_ROWS: u16 = 2;

/// The height the PTY **reserves** for the dock, in **pixels**; zero if
/// `dock_rows == 0`. This is not the drawn band's height: that is [`band_px`].
///
/// This is the formula's **only** copy and it has two consumers: the grid's
/// row arithmetic (`bt_shell`'s `split_into_grid`) and the second viewport's
/// origin ([`Frame::dock_layout_px`]). Had they been written separately they
/// would diverge for a frame during a resize — the same discipline as
/// `DOCK_ROWS` being consumed by `bt-shell`.
///
/// **Breathing room above and below the rows** (`2 *`): with the two rows
/// glued to the hairline the dock looked "ugly" (the user). The
/// user chose the adjacent + breathing-room look, not a detached surface.
///
/// The margin's source is **the left margin itself** ([`CellMetrics::gutter_px`]):
/// no second design constant was invented, the same inner indent is used on
/// two axes. A fixed pixel count would not do either — when the point size
/// grows with Cmd +/− the margin would stay the same and the proportion would
/// break; `gutter_px` is already multiplied by the scale.
pub fn dock_px(dock_rows: u16, cell: CellMetrics) -> f32 {
    dock_height(
        dock_rows,
        f32::from(cell.cell_px().1),
        f32::from(cell.gutter_px()),
    )
}

/// The height of the dock's **drawn** band, in pixels: `input_rows` input
/// rows plus the context row.
///
/// The sibling of [`dock_px`] (the share the PTY **reserves**) and a separate
/// name from it, because the two numbers now diverge: the share is fixed at
/// [`DOCK_ROWS`], the band grows with the input rows, and the difference is
/// closed by the grid being offset upward in the drawing. At
/// `input_rows == 1` the two are the **same** pixels.
///
/// There is no gap between input rows — a single editor surface; the gap and
/// the tone's edge are only between the input block and the context row.
/// The formula's body is still [`dock_height`]:
/// the band is a dock of `input_rows + 1` rows.
///
/// `None` is **no band** (`bt_core::Cursor::band_rows`): zero pixels — a
/// program reading the keyboard itself has the dock step aside, and the
/// grid is drawn the whole PTY share lower. A height, not a terminal
/// concept: this layer only learns that the band is empty.
pub(crate) fn band_px(input_rows: Option<u16>, cell: CellMetrics) -> f32 {
    input_rows.map_or(0.0, |rows| dock_px(rows.saturating_add(1), cell))
}

/// Where a dock band `band_px` tall starts in a window `height_px` tall,
/// from the top: the band is bottom-anchored. **One expression for two
/// bands**: the drawn one ([`Frame::band_top_px`], the dock's ground) and the
/// target one (the scroll bar's track, which ends where the dock will
/// stand). Clamped at zero: in a window shorter than the dock, the dock
/// covers it all.
pub(crate) fn band_top(height_px: f32, band_px: f32) -> f32 {
    (height_px - band_px).max(0.0)
}

/// Whether the mode fades the content's top edge at all — **the one place
/// `Line` reads as `Cut`**: the line is the container's chrome, not the
/// grid's, so to this layer the two are the same mode. The three numbers
/// below ask it, and so does a change of mode on both sides of the crate
/// boundary: one that flips it moves the grid (the rows, and where the
/// leftover goes), one that keeps it moves nothing here.
pub fn edge_fades(edge: ContentEdge) -> bool {
    match edge {
        ContentEdge::Fade => true,
        ContentEdge::Line | ContentEdge::Cut => false,
    }
}

/// The height the grid's **row arithmetic** keeps free at the pane's top, in
/// pixels: in `Fade` the content's top edge fades inside the leftover above
/// the grid, and this much of it is kept even when the height divides into
/// rows — so a row at rest never enters the fade. Zero in `Line` and `Cut`:
/// every row the height allows, as before the fade.
///
/// **The left margin itself** ([`CellMetrics::gutter_px`]), the third use of
/// one inner indent after the margin and the dock's breathing room
/// ([`dock_px`]): no second design constant, and the strip grows with the
/// point size. Changing the margin changes the row count too.
///
/// `bt-shell` **consumes** it as a parameter of its row arithmetic
/// (`split_into_grid`), the [`dock_px`] discipline: a second copy would put
/// the grid's rows and the drawn fade a row apart for a frame on resize.
pub fn edge_reserve_px(edge: ContentEdge, cell: CellMetrics) -> f32 {
    if edge_fades(edge) {
        f32::from(cell.gutter_px())
    } else {
        0.0
    }
}

/// The **drawn** height of the content's top fade, in pixels from the
/// window's top: the whole leftover the grid's rows leave above them once the
/// grid sits its foot above the dock's PTY share — `band_top(height,
/// dock_px(share)) − foot − rows · cell`, clamped at zero. Zero in `Line` and
/// `Cut`: the leftover stays below the grid and nothing fades.
///
/// `dock_rows` is the PTY share's rows (the number the row arithmetic
/// subtracted, one on a remote alternate screen), not the drawn band's; `rows`
/// is the grid's height from the frame's own read (`bt_core::Cursor::rows`),
/// so this layer keeps no second copy of the row count ([`crate::Layout`]).
/// Since the rows were cut with [`edge_reserve_px`] kept free, the result is
/// in `[reserve, reserve + cell)` — the window's height is a whole number of
/// pixels and so is every term, so there is nothing to round.
pub fn edge_drawn_px(
    edge: ContentEdge,
    height_px: f32,
    dock_rows: u16,
    rows: u16,
    cell: CellMetrics,
) -> f32 {
    if !edge_fades(edge) {
        return 0.0;
    }
    (band_top(height_px, dock_px(dock_rows, cell))
        - f32::from(cell.grid_inset().foot)
        - f32::from(rows) * f32::from(cell.cell_px().1))
    .max(0.0)
}

/// How many history rows the fill band must stand above the grid's top to
/// cover the fade, at most — **stateless**, a function of the mode and the
/// cell alone: `⌈(reserve + cell) / cell⌉` in `Fade`, zero otherwise.
///
/// It is asked **before** the scan (`bt_core::Session::set_grid_top`), when
/// this frame's drawn height ([`edge_drawn_px`]) is not known yet; the drawn
/// height is always under `reserve + cell`, so the ceiling covers it in every
/// frame — the first one, a resize and a change of mode included. The error
/// is always on the long side: a row or so of history beyond the fade sits
/// above the window and is clipped, the grid top's own contract ("a little
/// larger than needed, so the excess is off screen").
pub fn edge_ceiling_rows(edge: ContentEdge, cell: CellMetrics) -> u16 {
    if !edge_fades(edge) {
        return 0;
    }
    let cell_h = u32::from(cell.cell_px().1);
    let rows = (u32::from(cell.gutter_px()) + cell_h).div_ceil(cell_h);
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// The ceiling of the dock's input rows: **half** of the grid's rows — a
/// **design constant**, not a measured number (the precedent of
/// [`bt_atlas::CONTEXT_SCALE`]).
///
/// Rationale: the surface where the command is typed and the output that is
/// its context should stay equal, and the editor should not swallow the
/// window. It is a **ratio**, not an absolute number: it scales with the
/// window and the point size. On an input that overflows, the dock opens a
/// vertical window inside itself that follows the caret (`bt_core`'s
/// `dock::window_top`).
///
/// The layout decision is the drawer's, hence the constant is here; `bt-core`
/// takes it as a budget ([`bt_core::DockBudget::share`]) and applies it to
/// the single reading of the grid's row count — this layer keeps no second
/// copy of the row count (`Layout`'s doc).
pub(crate) const DOCK_MAX_SHARE: f32 = 0.5;

/// The context row's strip: the pixels between the window's two side margins,
/// counted in the small face's columns.
///
/// The budget is `cols` whole columns from the left margin; what does not
/// make a whole column is `offset_px`. That leftover goes **before the
/// trailing zone** (the ports, the load indicator, the buttons), not after
/// it: the path stays aligned with the grid's `›` and the zone ends flush with
/// the right margin whatever the window's width — [`context_shift_px`] is
/// the one place that says how far a column moves.
///
/// Its owner is `bt-shell-common`'s `Grid` (`split_into_grid` computes it
/// with the grid's own columns, `bt-core` sees no pixels and must not:
/// `DockCols::context` is a **budget**, not a point-size decision); this
/// layer carries it to the frame and the mouse reads the same value.
///
/// `offset_px` is whole pixels and always below one column, so a glyph keeps
/// landing on the pixel grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextStrip {
    /// The row's column budget (`bt_core::DockCols::context`).
    pub cols: u16,
    /// The leftover of the strip after `cols` whole columns, in pixels.
    pub offset_px: u16,
}

/// Where the context row's trailing zone starts and how far right the strip's
/// leftover moves it: [`context_shift_px`]'s and [`context_col_under`]'s
/// input. Built from the dock's own column (`bt_core::Dock::trailing`, the
/// plan the cells are placed by) and the strip's offset — never from a second
/// reading of the row's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextTrailing {
    /// The dock-local column the zone's first item starts at.
    pub col: u16,
    /// The pixels the zone and everything after it moves right.
    pub offset_px: u16,
}

impl ContextTrailing {
    /// `None` when there is nothing to move: no zone, or no leftover.
    pub fn new(col: Option<u16>, offset_px: u16) -> Option<Self> {
        col.filter(|_| offset_px > 0)
            .map(|col| Self { col, offset_px })
    }
}

/// How many pixels the context row's column `col` sits right of where the
/// small grid puts it: the strip's leftover from the trailing zone's first
/// column on, nothing before it. **Every** reader of a context column's
/// position goes through here — the cells ([`Frame::dock_pos`]), the buttons'
/// fills, and the mouse's rectangles and columns ([`context_col_under`]) —
/// so what is drawn and what is clicked cannot part.
pub fn context_shift_px(col: u16, trailing: Option<ContextTrailing>) -> f32 {
    match trailing {
        Some(zone) if col >= zone.col => f32::from(zone.offset_px),
        _ => 0.0,
    }
}

/// The context column under `x` pixels from the strip's left edge (the side
/// margin already taken off), at `step` pixels per column — the inverse of
/// [`context_shift_px`]. `x` is not negative.
///
/// The leftover's own pixels (between the last lead column's edge and the
/// zone's shifted start) belong to the column before the zone, which nothing
/// clickable occupies; `None` when there is no such column (a row that is
/// the zone alone).
pub fn context_col_under(x: f64, step: f64, trailing: Option<ContextTrailing>) -> Option<u16> {
    // audit: `x ≥ 0` and the window width fits a `u16` column; the cast
    // saturates, and an overflowing value only becomes a column that falls on
    // nothing.
    let column = |x: f64| (x / step).floor() as u16;
    let Some(zone) = trailing else {
        return Some(column(x));
    };
    let start = f64::from(zone.col) * step + f64::from(zone.offset_px);
    if x >= start {
        return Some(column(x - f64::from(zone.offset_px)));
    }
    let col = column(x);
    if col < zone.col {
        Some(col)
    } else {
        zone.col.checked_sub(1)
    }
}

/// The top of the context row's cell band, in pixels measured from the
/// **bottom** of the input block: the row gap if there is an input row,
/// otherwise (remote session) zero — [`Frame::dock_pos`]'s rule. The
/// mouse reads the upload button's vertical span from this:
/// the fill is exactly in that band ([`Frame::dock_button_draws`]).
pub fn context_row_offset(input_rows: u16, cell: CellMetrics) -> f32 {
    if input_rows == 0 {
        0.0
    } else {
        dock_row_gap(f32::from(cell.gutter_px()))
    }
}

/// The formula's body, with raw numbers: separate so that [`dock_px`] and
/// [`Frame`] share the same arithmetic. `Frame` cannot hold [`CellMetrics`]
/// as a field (its constructor rejects zero, so it has no `Default`), but it
/// already has the two components.
///
/// **A single row gap**: between the context row and the input block
/// above it. The input rows are adjacent among themselves, so a dock of
/// `rows` rows is `rows · cell_h + 2 · pad + gap`; a one-row dock (only in
/// tests) has no gap. Before multi-row input there was a gap between every row, and for a
/// two-row dock the two formulas give the same number.
fn dock_height(rows: u16, cell_h: f32, pad: f32) -> f32 {
    if rows == 0 {
        return 0.0;
    }
    let gap = if rows >= 2 { dock_row_gap(pad) } else { 0.0 };
    f32::from(rows) * cell_h + 2.0 * pad + gap
}

/// The gap **between** the dock's rows, in pixels.
///
/// **Twice** the outer margin, and this number is not a taste but the result
/// of a single rule: since a hairline comes between, each row became its own
/// **band** and the inside of a band must be symmetric. With one `pad` on
/// each side of the line, the dock's four gaps come out equal:
///
/// ```text
///   ─────────── top hairline
///        pad
///   input row
///        pad
///   ─────────── line between rows
///        pad
///   context row
///        pad
///   ─────────── bottom of the dock
/// ```
///
/// It used to be `pad / 2` and its rationale was "the outer gap is larger
/// than the inner one". That rule is right for **groups** but there is no
/// group here: the line turns the two rows into two separate things, and then
/// above the input row there was `pad` and below it `pad / 2` — the user saw
/// it ("the lines from the bottom and from the top should be at the same
/// distance"), and it was something they should not have had to see.
///
/// It is rounded, because an offset that does not land on the device grid
/// would blur all the dock text — the same rationale as
/// `Frame::set_origin_rows`.
fn dock_row_gap(pad: f32) -> f32 {
    (pad * 2.0).round()
}

/// The thickness of the dock's line, in **points** — two pixels at @2x.
///
/// It used to be one **pixel** at every scale, on the reasoning that a
/// hairline should get finer on a Retina display. On one it read as faint
/// (the user: "too feeble"), so the line now keeps its size in points like
/// the scroll bar's hairline (`scrollbar::HAIRLINE_PT`). Converted once per
/// geometry ([`Frame::clear`], the gutter's road); not a measured number, a
/// design constant (the precedent of `CellMetrics::GUTTER_PT`).
const SEPARATOR_PT: f32 = 1.0;

/// What is to be drawn in a single frame.
///
/// Cell backgrounds and the caret live in the same list: both are drawn with
/// the same pipeline and the order is the draw order (the caret is appended at
/// the end so that it comes on top of the backgrounds). The glyphs are in a
/// separate list with the second pipeline, drawn on top of the caret too —
/// the caret is opaque and would cover the letter beneath it.
///
/// It is long-lived: the display link holds it in an ivar and refills it with
/// `clear` in a **content** frame. For that reason the grid geometry (cell
/// size and left margin) is **a parameter of `clear`, not a field** — had it
/// been frozen in the constructor it would silently go stale when the screen
/// scale changes (`windowDidChangeBackingProperties:`).
///
/// **Not every frame sees `clear`, and this is the distinction motion frames brought:**
/// a motion frame draws without finding the grid dirty, so it cannot clear the
/// list — [`Frame::move_caret`] moves only the caret, preserving it. The only
/// place `clear` is called is the content frame.
/// A grid row's ends as the padding reads them ([`Frame::padding`]).
#[derive(Clone, Copy, Debug, Default)]
struct RowEdge {
    /// Columns with a background of their own (not the theme's).
    painted: u16,
    /// The first column's background, if it has one.
    first: Option<[f32; 4]>,
    /// The rightmost column with a background of its own, and that background.
    last: Option<(u16, [f32; 4])>,
    /// A powerline glyph in the row.
    powerline: bool,
}

/// Powerline's separators and caps: shapes drawn to fit their cell exactly,
/// which read wrong once the cell's background is stretched beside them
/// (Ghostty's list for the same rule).
fn is_powerline(c: char) -> bool {
    matches!(
        u32::from(c),
        0xe0b0..=0xe0c8 | 0xe0ca | 0xe0cc..=0xe0d2 | 0xe0d4
    )
}

/// Which surface's pictures ([`Frame::pictures`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PictureSurface {
    /// The grid's rows.
    Grid,
    /// The fill band's rows (the history above the grid), counted from its top.
    Band,
}

/// A picture's place in its surface's viewport ([`Frame::picture_quad`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PictureQuad {
    /// x, y, width, height, pixels.
    pub(crate) rect: [f32; 4],
    /// u0, v0, u1, v1: the part of the texture shown, normalised.
    pub(crate) uv: [f32; 4],
}

/// The grid's edges in window space, the padding lying outside them
/// ([`Frame::margins`]).
#[derive(Clone, Copy, Debug)]
struct Margins {
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
}

/// How far short of the grid's edge a picture may stop and still count as
/// reaching it ([`Frame::picture_padding`]): half a pixel, room for float
/// arithmetic and no more — a picture a pixel short leaves a line of the
/// theme between itself and its stretched edge. A geometric tolerance, not a
/// measured number.
const REACH_SLACK_PX: f32 = 0.5;

/// One shaped glyph of the previous dock, by the place it stood
/// ([`Frame::recalled`]).
struct Remembered {
    row: u16,
    col: u16,
    ch: char,
    glyph: Shaped,
}

#[derive(Default)]
pub(crate) struct Frame {
    /// The command blocks' stripes in the left margin; through the **same**
    /// pipeline as the backgrounds but in a separate list.
    ///
    /// The reason for the separation is not draw order but lifetime: had it gone into `bg`, it would go in either uncounted — back
    /// then the motion frame trimmed `bg` to `bg_count` and the stripe would
    /// **flicker** as the caret glided; now the caret has its own slot
    /// ([`Frame::grid_caret`]) and its own pipeline — it never
    /// enters the background list and the trimming is gone, but the
    /// rationale for the separation stands — or counted, and the meaning of
    /// the `cells=` token would drift ("drawn cells" would now also count
    /// something that is not a cell). A third list makes both
    /// unrepresentable.
    stripes: Vec<RuleCell>,
    bg: Vec<Instance>,
    /// The mouse selection's row runs and concave fills; drawn from its
    /// own pipeline (`selection`, a corner-masked SDF), **after** the
    /// backgrounds and before the caret and the glyphs
    /// ([`Renderer::plan`](crate::renderer::Renderer)).
    ///
    /// The reason for the list's separation beyond the pipeline is the same
    /// as the stripe's: had it gone into `bg`, it would go in either counted
    /// and the meaning of the `cells=` token would drift ("drawn cells" would
    /// count a row run too), or uncounted and it would defeat the guard on
    /// `bg_count`. It has **no** counter: the smoke recipe has no selection,
    /// so the token would say nothing; the proof is `renderer.rs`'s offscreen
    /// read.
    selection: Vec<Instance>,
    /// The dock's selection run: the twin of `selection` on the
    /// dock surface — the same pipeline, the same colour and radius uniform,
    /// in the dock's own viewport ([`Frame::push_dock_selection`]). A
    /// separate list, because the grid's list slides with the offset while
    /// the dock is exempt from it.
    dock_selection: Vec<Instance>,
    /// The selection's colour in this frame ([`Frame::push_selection`] writes
    /// it); a motion frame keeps it just as it keeps the list.
    selection_rgba: [f32; 4],
    /// The search highlight's pieces, from `selection`'s pipeline and
    /// shape: all the matches (`search_match`) and the current match
    /// (`search_current`). **One list per role**, because the colour is a
    /// per-call uniform — two roles, two encodes ([`Frame::push_search`]).
    /// Separate from the selection, because the selection is drawn **on top
    /// of** the search and carries its own colour. No counter, the
    /// same rationale as the selection's.
    search_match: Vec<Instance>,
    search_current: Vec<Instance>,
    /// The two roles' colours in this frame; like `selection_rgba` they are
    /// kept in a motion frame.
    search_match_rgba: [f32; 4],
    search_current_rgba: [f32; 4],
    /// A scratch buffer for the per-match corner decision
    /// ([`Frame::search_parts`]): no per-frame allocation.
    search_scratch: Vec<SelectionRun>,
    glyphs: Vec<GlyphCell>,
    /// Rule lines; through the **same** pipeline as the glyphs but drawn after
    /// them (a strikeout must pass over the letter beneath it).
    rules: Vec<RuleCell>,
    cell_px: (f32, f32),
    /// The column step on the dock's context row, in pixels
    /// ([`CellMetrics::context_cell_px`]). A field for the same reason as
    /// `cell_px`: a motion frame does not call `clear` and **keeps** the
    /// value.
    context_cell_px: f32,
    /// The rule line's thickness, in pixels — the width of the thin carets
    /// ([`caret_rect`]). A field for the same reason as `cell_px`: a motion
    /// frame does not call `clear` and **keeps** the value.
    rule_px: f32,
    /// The dock's line's thickness in pixels ([`SEPARATOR_PT`] at this
    /// scale). A field for the same reason as `rule_px`.
    separator_px: f32,
    /// The caret's shape; [`Frame::push_caret`] writes it, [`Frame::move_caret`]
    /// keeps it — that path never goes to `bt-core`.
    caret_shape: CaretShape,
    /// Whether the caret is hollow — the mark of an unfocused window.
    ///
    /// It lives in [`Frame`] rather than being carried in a signature and
    /// forgotten: a motion frame ([`Frame::move_caret`]) never goes to
    /// `bt-core` and does not know the focus. Without the field the caret
    /// would fill in on the first motion frame of an unfocused window.
    ///
    /// It was **not added** to `CaretShape`: that enum is the settings
    /// file's vocabulary (`"block" | "underline" | "beam"`) and focus is an
    /// axis **orthogonal** to the shape.
    caret_hollow: bool,
    /// Whether the window is focused — [`Frame::push_caret`] writes it,
    /// [`Frame::move_caret`] **keeps** it.
    ///
    /// The **setting-derived** drawing numbers of the caret; the second
    /// argument of `clear` writes them, a motion frame keeps them (it does not
    /// call `clear`).
    ///
    /// It was **not loaded onto** `CellMetrics`: that is font
    /// geometry and has 32 call sites; the doc of `GUTTER_PT` already says
    /// "a constant, not a setting".
    caret_style: CaretStyle,
    /// The gutter: the dock's breathing room, the row gap, the top fade and
    /// the caret glow are measured in it (the **vertical** margin; the
    /// horizontal starts are `side_left_px` and `grid_left_px`).
    ///
    /// A value [`Frame::clear`] carries rather than a field, for the same
    /// reason as `cell_px` (both arrive with one [`CellMetrics`]): when the
    /// scale changes the two are refreshed together. Had it been read from a
    /// separate constant it could diverge from the `cols` computation — its
    /// having a single source for all three is the condition for the gutter.
    gutter_px: f32,
    /// The dock's left start, the ruler: the gutter on a square corner, more
    /// beside a round one ([`CellMetrics::side_left_px`]). The dock's cells
    /// (`dock_pos`) start here; the vertical readers stay on `gutter_px`.
    side_left_px: f32,
    /// The grid's left start, from its frame ([`CellMetrics::grid_inset`]):
    /// the grid's cells, the fill band's, the stripe, the caret (`pos_at`)
    /// and the padding's paint start here. The ruler today, so the two
    /// surfaces' text lines up.
    grid_left_px: f32,
    /// The grid's columns and rows in this frame (`Cursor::cols`, `rows`):
    /// the padding needs a row's last column.
    grid_cols: u16,
    grid_rows: u16,
    /// What each grid row's ends are painted with, gathered as its cells come
    /// in ([`Frame::push`]); the padding takes them ([`Frame::padding`]).
    row_edges: Vec<RowEdge>,
    /// The backing scale, physical pixels per point — the design lengths the
    /// wave is drawn in are points ([`CellMetrics::scale`]). Carried by
    /// [`Frame::clear`] with the rest of the metrics.
    scale: f32,
    /// The tone the dock's wave line starts in ([`Frame::set_dock_quiet`]).
    dock_quiet: [f32; 4],
    /// The dust scene's colours ([`Frame::set_dock_dust_tones`]).
    dock_dust_tones: DustTones,
    /// The **drawn** top of the dock band, **in pixels in window space**; if
    /// there is no dock, infinity (the caret never falls into the dock slot).
    ///
    /// The caller writes it ([`Frame::set_dock_band`], in the same call as the
    /// band's height), because the only place that knows the height of the
    /// touch is the frame path; `Frame` knows the lists' space, not the
    /// window's (the same rationale as [`Frame::dock_ground`] taking the
    /// width as an argument).
    dock_top_px: f32,
    /// The dock's **layout** rows: input rows + the context row
    /// ([`Frame::set_dock_rows`]). The cells' positions ([`Frame::dock_pos`])
    /// and which row is the context row come from here; the band's **drawn**
    /// height ([`Frame::dock_band`]) is the animation's current value and
    /// separate from it.
    ///
    /// [`Frame::clear`] returns it to [`DOCK_ROWS`]; since a motion frame does
    /// not call `clear` it keeps the value — the cells are kept too.
    dock_rows: u16,
    /// Whether the layout's **last row is the context row**
    /// ([`Frame::is_context_row`]).
    ///
    /// It is not derived from the row count, because a one-row layout has two
    /// meanings: in production a remote session's band consisting of the
    /// context row alone ([`Frame::set_dock_input_rows`] with zero) and
    /// in tests a single input row without context ([`Frame::set_dock_rows`]).
    /// The second stays under the "two or more → last row is context" rule.
    dock_context: bool,
    /// The drawn band's **excess** over the PTY share, in pixels (rounded to
    /// the device grid); `None` → this frame did not say and the band is the
    /// layout's height ([`Frame::set_dock_band`]).
    ///
    /// Its two consumers read the same number and must not diverge: the
    /// band's height ([`Frame::dock_band_px`]) and the grid's drawn origin
    /// ([`Frame::origin_px`], `− excess`). The grid's bottom edge and the
    /// band's top edge therefore slide together **structurally** — two
    /// separate roundings could differ by a pixel.
    ///
    /// It is read at encode time (the precedent of `fill_origin_px`) and
    /// **both** frame paths write it: a motion frame does not call `clear`
    /// but the band advances in its frame too.
    dock_band: Option<f32>,
    /// The PTY share the band's excess is measured from, rows; `None` is
    /// [`DOCK_ROWS`]. One on a remote session's alternate screen, where the
    /// dock is the context row alone and reserves exactly that
    /// ([`Frame::set_dock_share`]).
    dock_share: Option<u16>,
    /// The bottom of the window, in pixels — the base of the band's
    /// bottom-anchored top and of the dock geometry published to the mouse
    /// ([`Frame::set_dock_band`]).
    dock_bottom_px: f32,
    /// The caret's grid slot: drawn after the grid's backgrounds and before
    /// its glyphs.
    grid_caret: Option<Caret>,
    /// The caret's dock slot: drawn after the dock's opaque ground, i.e. on top
    /// of everything.
    dock_caret: Option<Caret>,
    /// The grid's vertical origin, in pixels: the content starts this much
    /// **lower**.
    ///
    /// The vertical twin of `gutter_px` but **not baked into the lists**:
    /// [`Frame::pos_at`] does not see it and must not. The reason is order —
    /// the sink runs inside the loop and bakes the cell into an `Instance` at
    /// push time, whereas the fill count is born only when the loop ends
    /// (`bt_core::Cursor::content_rows`). The offset is therefore applied at
    /// **draw time**: `setViewport` shifts all four of the grid's lists at
    /// once ([`crate::Renderer`]) at zero per-instance cost.
    ///
    /// **Its second reader is the fill band** ([`Frame::fill_origin_px`]): it
    /// has its own viewport but its origin is derived from here
    /// (`origin_px − fill_px`), so the band slides **together with** the
    /// grid. The derivation is also at read time, otherwise it would go stale
    /// in a motion frame.
    ///
    /// The one exception is the caret: its target is a **screen** row and it
    /// is exempt from the offset, so its instance **gives the offset back**
    /// on the CPU while the rectangle never takes it at all
    /// ([`Frame::push_caret`]).
    ///
    /// **Pixels**, not rows, and `f32`: the slide rests between two rows. The
    /// value itself is still **rounded to a device pixel**
    /// ([`Frame::set_origin_rows`]) — what is fractional is the **row**, not
    /// the pixel.
    ///
    /// [`Frame::clear`] zeroes it, so a content frame must restate the value
    /// every frame; a motion frame does not call `clear` but **still writes**
    /// the offset (`link.rs`'s second write point): the slide advances between
    /// two content frames and a preserved value cannot advance.
    ///
    /// **The scroll fraction is not here** ([`Frame::frac_px`]): the
    /// viewport's origin is the sum of the two and only [`Frame::origin_px`]
    /// gives that sum, so the call order of the two setters does not change
    /// the result.
    origin_px: f32,
    /// The scroll fraction (`bt_core::Cursor::scroll_frac`), **rounded to a
    /// device pixel** — the second term of [`Frame::origin_px`].
    ///
    /// Kept **separate** from the offset and rounded separately, because its
    /// two consumers diverge: the grid's viewport wants the sum of the two,
    /// while the caret wants **only this** ([`Frame::push_caret`]) — the caret
    /// is exempt from the offset's slide (its target is a screen row) but not
    /// from the fraction, which shifts the grid's whole world, the caret
    /// beneath included. Had the sum been written with a single rounding, the
    /// caret's share could not have been subtracted back out of it and a
    /// settled caret could drift a pixel from its letter.
    ///
    /// **Shorter than a cell** ([`Frame::set_scroll_frac`]): rounding would
    /// lift a fraction above `1 − ½/h` to a full cell and the grid would be
    /// drawn a row lower without the offset changing.
    ///
    /// [`Frame::clear`] zeroes it (a content frame restates it every frame);
    /// a motion frame **keeps** it, because it does not call `clear` and the
    /// fraction can change only in a content frame — while a glide is in
    /// flight the link falls onto the content path.
    frac_px: f32,
    /// The height of the fade at the content's top edge, pixels from the
    /// window's top: the grid's and the fill band's fragments fade towards
    /// the clear colour inside it (`edge.wgsl` → `edge_alpha`). Zero → no
    /// fade, and the frame is bit for bit the one without it — the ramp's
    /// factor is then exactly `1.0`.
    ///
    /// Read by [`crate::Renderer`]'s plan, which hands it to the grid's and
    /// the band's draws and resets it to zero before the scroll bar and the
    /// dock: those two belong to the window's edge and the dock's panel, not
    /// to the content running into the top.
    ///
    /// **Its one home**: the content frame writes it once, after the scan, from
    /// the grid's row count of the same read ([`Frame::set_edge`],
    /// [`crate::edge_drawn_px`]); [`Frame::origin_px`], the mouse's
    /// publication and the plan read it from here, so the grid's place, the
    /// fade's height and the zone the mouse treats as the edge cannot part.
    ///
    /// [`Frame::clear`] zeroes it, under `origin_px`'s contract: a content
    /// frame that does not say draws no fade and sits the grid at the top. A
    /// motion frame does not call `clear` and **keeps** it — the edge is
    /// static, and the motion arm never reaches the row count.
    edge_px: f32,
    /// The caret's pixel rectangle and the colour of the text under the block;
    /// the `cell` pipeline's uniform.
    ///
    /// A **field**, not a list: there is a single caret per frame and
    /// [`Frame::clear`] returns it to degenerate. Its being a field is also a
    /// condition of the motion frame: that path empties the slots with
    /// [`Frame::move_caret`] and calls [`Frame::push_caret`] again with the new
    /// position, so the second call must overwrite the first.
    cursor: CursorBlock,
    /// The caret's **painted** rectangle (x0, y0, x1, y1), window space.
    ///
    /// A separate field from [`CursorBlock::rect`] and the separation is a
    /// condition of the hollow caret: on a hollow caret there is paint but no opaque
    /// interior. Degenerate (all zero) = no caret to draw.
    caret_core: [f32; 4],
    /// Where a cursor this frame does **not** draw stands, in screen cells
    /// ([`Frame::set_hidden_caret`]); `None` when the caret is drawn or has
    /// no real place. Only the insertion point reads it
    /// ([`Frame::insertion_px`]): nothing is painted there.
    hidden_caret: Option<[f32; 2]>,
    /// Where the text an input method is composing starts
    /// ([`Frame::set_composing`]); only the insertion point reads it.
    composing: Option<[f32; 2]>,
    /// The cell the caret stands in or is on its way to ([`Frame::set_home`]).
    home: Option<[f32; 2]>,
    /// The SDF uniform's **test override**; always `None` in production.
    ///
    /// **A half override**: it only flips the fragment
    /// uniform, not the quad's swelling by the halo margin
    /// ([`Frame::glow_px`]). So enlarging the halo margin here does not
    /// enlarge the quad and the halo cannot extend outside the core. The tests
    /// therefore turn the halo on **with a margined grid**, not with the
    /// override; the override is only to drive the radius and the edge.
    ///
    /// The single guard of the rollback path goes through here: the
    /// output of the "radius 0, halo 0" arm must be **bit for bit** the same as
    /// the plain quad and only the GPU can say that — in the degenerate arm
    /// the fragment uses `step`, in the open arm `smoothstep`, and their edge
    /// pixels would diverge. A constructor in production would be dead code.
    #[cfg(test)]
    caret_sdf_override: Option<[f32; 4]>,
    /// The dock surface: the **second coordinate space** below the window.
    ///
    /// An `Option`, because the dock is decided as the session is born
    /// (integrated zsh or not) and `None` means "no dock in this window" —
    /// `bt-shell` computes the grid height accordingly too. The difference
    /// between an empty dock and `None` is visible: an empty dock draws its
    /// ground, `None` draws nothing.
    dock: Option<DockSurface>,
    /// The dock's own backgrounds **and caret**; the twin of the grid's `bg`.
    ///
    /// Being a separate list has the **same** rationale as `stripes` and is one
    /// degree more compelling: had the dock entered the grid's list it would
    /// be tied to the grid's frame lifetime and torn from its own viewport.
    /// It also does not enter the counters (`bg_count`, `glyph_count`,
    /// `rule_count`): the `cells=8 glyphs=6 rules=15` smoke contract is
    /// measured in a shell without a dock and its meaning must be preserved
    /// bit for bit.
    dock_bg: Vec<Instance>,
    dock_glyphs: Vec<GlyphCell>,
    /// The shaped glyphs of the **previous** content frame's dock, by place:
    /// what a ghost is born from. A deleted character is not in this frame's
    /// dock any more, and it is the glyph that was on screen — a masked dot,
    /// not the letter — that has to fade out ([`Frame::recalled`]).
    dock_memory: Vec<Remembered>,
    dock_rules: Vec<RuleCell>,
    /// The clusters' tables: they live and are cleared
    /// **together with** the lists, so a motion frame (which keeps the lists)
    /// draws the same ids with the same strings. Three tables, because there
    /// are three writers: `frame()` fills the grid and the fill band in one
    /// call (`clusters`), `dock()` is a separate call (`dock_clusters`), and
    /// the ghosts are rebuilt every frame from effects whose lifetime exceeds
    /// the dock table (`fx_clusters`, [`Frame::set_dock_fx`]). The arrivals
    /// are copies of the static glyph, so they read the dock table.
    ///
    /// While being filled the table is outside `Frame` ([`Frame::take_clusters`]):
    /// since the sinks borrow `Frame` they cannot be given a second `&mut` in
    /// the same call (the rationale of `fill`).
    clusters: Clusters,
    dock_clusters: Clusters,
    fx_clusters: Clusters,
    /// The text above the first row of each list, when that row continues a
    /// wrapped line that began off it ([`Leads`]); what the shaping pass is
    /// given with the cells. Taken out for `frame()` and `dock()` to write,
    /// like the cluster tables.
    leads: Leads,
    /// The pictures the screen shows, for the grid and for the fill band
    /// ([`Frame::pictures`]). Filled by `frame()` like the cluster table
    /// ([`Frame::take_pictures`]) and positioned only when a plan is made
    /// ([`Frame::picture_quad`]): a motion frame keeps the list and moves the
    /// viewport, and the pictures ride with the text.
    pictures: Pictures,
    /// The dock's typing effects: the ghosts of deleted glyphs and the
    /// arriving glyphs. Two lists, because their draw orders are separate —
    /// ghosts **before** the dock glyphs, arrivals **after**
    /// ([`crate::Renderer`]'s `encode_dock`).
    ///
    /// **It has two writers** ([`Frame::set_dock_fx`]): the content frame and
    /// the motion frame. The motion frame does not call `clear` and the dock's
    /// static lists are kept; only these two change. They do not enter the
    /// counters.
    dock_ghosts: Vec<FxCell>,
    dock_arrivals: Vec<FxCell>,
    /// `heat`'s hot colour: the theme's `cursor` role, linear. A single value
    /// per frame rather than per effect, and it goes to the fragment as a
    /// uniform (`glyph_fx.wgsl` → `Immediates::heat`); it has no place in the
    /// instance (`FxInstance`'s `fx` has only one spare `f32`). Its writer is
    /// the same as the lists' ([`Frame::set_dock_fx`]), so the two cannot
    /// diverge.
    dock_fx_heat: [f32; 4],
    /// The dock glyphs with the static glyph of in-flight arrivals
    /// **removed**.
    ///
    /// `dock_glyphs` itself does not change and this is a condition: a motion
    /// frame does not re-push the dock, so the static glyph of an arrival whose
    /// effect has finished must still be there to come back. When no arrival
    /// is in flight this list is not read ([`Frame::dock_glyphs`]).
    dock_shown: Vec<GlyphCell>,
    /// Whether `dock_shown` is the list to draw ([`Frame::dock_glyphs`]): some
    /// static glyph is hidden because an effect or the arrival scene draws it.
    dock_shown_active: bool,
    /// The dock's arrival scene for this frame ([`Frame::set_dock_scene`]);
    /// `None` → the dock is drawn as it always is.
    ///
    /// It is read at encode time (`dock_ground`, `dock_rise_px`) and by
    /// [`Frame::set_dock_fx`], so the motion frame that keeps the dock's
    /// lists replays the scene by writing it again, the way it replays the
    /// effects.
    dock_scene: Option<Scene>,
    /// How far below its place the dock is drawn this frame, pixels
    /// ([`Frame::set_dock_scene`]).
    dock_rise_px: f32,
    /// The context row's glyphs the scene types out: the index into
    /// `dock_glyphs` and the column on the row, in push order.
    dock_letters: Vec<(usize, u16)>,
    /// Where the context row's trailing zone starts and what the strip's
    /// leftover moves it by ([`Frame::set_context_trailing`]); `None` → the
    /// row stands where the small grid puts it. [`Frame::dock_pos`] reads it,
    /// so the cells, the buttons' fills, the arrival's letters and the
    /// effects' static match all agree. A content frame says it after the
    /// cells are in; a motion frame keeps it, like the lists it positions.
    context_trailing: Option<ContextTrailing>,
    /// The context row's background and rule entries, by list and column — the
    /// ones [`Frame::set_context_trailing`] moves after the fact, as it moves
    /// the glyphs ([`Frame::dock_letters`] has their columns).
    context_marks: Vec<ContextMark>,
    /// The index of the dock's › in `dock_rules`, once pushed.
    dock_sigil: Option<usize>,
    /// `dock_rules` without the ›, while the scene draws it as an effect
    /// instead ([`Frame::dock_rules`]).
    dock_rules_shown: Vec<RuleCell>,
    dock_rules_hidden: bool,
    /// The glyph indices [`Frame::set_dock_fx`] hides, kept to reuse the
    /// allocation: the context row can hide a whole line of them.
    dock_hidden: Vec<usize>,
    /// Whether [`Frame::set_dock_fx`] has run since the last
    /// [`Frame::clear`]: the › must be pushed before it
    /// ([`Frame::push_dock_sigil`]).
    dock_fx_written: bool,
    /// The history rows that fill the gap at the top; the **third** twin of
    /// the grid's `bg` (after `stripes` and `dock_bg`).
    ///
    /// The rationale for the separation is the same as the dock's, with one
    /// more end: the band has its own viewport ([`Frame::fill_origin_px`]) and
    /// the row numbers are **fill-local**, i.e. they collide with the grid's —
    /// they could not be told apart in a single list and, drawn from the
    /// grid's space, would land on top of the content instead of in the
    /// band's place. They do not enter the counters either (`bg_count`,
    /// `glyph_count`, `rule_count`): the `cells=8 glyphs=6 rules=15` smoke
    /// contract is measured in a shell with no fill and its meaning must be
    /// preserved bit for bit.
    fill_bg: Vec<Instance>,
    fill_glyphs: Vec<GlyphCell>,
    fill_rules: Vec<RuleCell>,
    /// The fill band's search highlight: the band's rows are
    /// real history and their matches are highlighted like the grid's — the
    /// rows are fill-local, drawn in the band's viewport. The colours are the
    /// same uniform as the grid's. There is no selection drawing in the band.
    fill_search_match: Vec<Instance>,
    fill_search_current: Vec<Instance>,
    /// The fill band's height, in **rows** (`bt_core::Cursor::fill`); zero →
    /// no band and the third viewport is never set up.
    ///
    /// A field separate from the lists, in the `DockSurface` precedent: while
    /// it is zero nothing is drawn even if the lists are full, so a
    /// "half-opened fill" cannot be represented. The band's height is the
    /// boundary's own number and is not derived from the cells — a fill row
    /// with no cells (entirely empty) must also take up room in the band.
    fill_rows: u16,
    /// The scroll bar's thumb in this frame ([`Frame::set_scrollbar`]);
    /// `None` → no bar and not a single op is planned for it.
    ///
    /// A slot, not a list: one thumb per window. **Window space**, outside
    /// every surface's offset — the bar belongs to the window's edge, not to
    /// the grid sliding under it. Both frame paths write it (the bar fades in
    /// motion frames), and `clear` empties it so a frame that does not say
    /// draws no bar.
    scrollbar: Option<RoundedDraw>,
    /// The wide form's track and hairline under the thumb
    /// ([`Frame::set_scrollbar`]); `None` → thin, or no bar. Written and
    /// emptied with the thumb.
    scrollbar_track: Option<[Instance; 2]>,
    /// The marks over the thumb ([`Frame::set_scrollbar`]): the matches',
    /// then the current match's — one `selection` draw each, in that order,
    /// so the current one sits on top. The instance's `rgba` is the
    /// selection pipeline's corner mask (all four round); the colour is the
    /// draw's, in `scrollbar_mark_rgba`. Written and emptied with the thumb.
    scrollbar_marks: [Vec<Instance>; 2],
    /// The two marks' colours, the bar's visibility in their alpha.
    scrollbar_mark_rgba: [[f32; 4]; 2],
    /// The command blocks' marks in the wide form's block lane
    /// ([`Frame::set_scrollbar`]), one list per colour in draw order — a
    /// success's, a running command's, an error's — one `selection` draw
    /// each. Written and emptied with the thumb.
    scrollbar_blocks: [Vec<Instance>; 3],
    /// Their colours, the bar's visibility and its width in their alpha.
    scrollbar_block_rgba: [[f32; 4]; 3],
    /// The marks' corner radius, pixels.
    scrollbar_mark_radius: f32,
    /// The number of **background** instances drawn; the caret is not counted.
    ///
    /// `make smoke`'s `cells=K` token reads this: the proof that the sink
    /// produced cells. Had the caret entered the count, K would be 1 even on
    /// an empty grid and defeat the claim. Note: this is a **CPU** counter; it
    /// does not prove the GPU painted those cells — the `renderer` offscreen
    /// read test does that.
    bg_count: usize,
}

// All of it is `pub(crate)`: the only place that fills `Frame` is `link.rs`,
// i.e. this crate. The frame list is a GPU detail; `bt-shell` has no reason
// to see it and, if it does not, it cannot fill it with a wrong cell size.
impl Frame {
    /// Empties the buffers and sets up this frame's grid geometry. Allocated
    /// space is kept: no per-frame reallocation.
    ///
    /// [`CellMetrics`] rather than a tuple: the cell size and the left margin
    /// come from the same call and are written together here. With two
    /// separate parameters one could be refreshed and the other forgotten, and
    /// the symptom would be "the glyphs are shifted by the margin".
    pub(crate) fn clear(&mut self, metrics: CellMetrics, caret: CaretStyle) {
        self.caret_style = caret;
        let cell_px = metrics.cell_px();
        self.stripes.clear();
        self.bg.clear();
        self.selection.clear();
        self.dock_selection.clear();
        self.search_match.clear();
        self.search_current.clear();
        self.glyphs.clear();
        self.rules.clear();
        self.bg_count = 0;
        self.row_edges.clear();
        // The dock is in the content frame's contract too: its surface is
        // **reopened every frame** (`Frame::open_dock`). Had it been kept, in
        // a session with no dock the last frame's surface would hang on
        // screen.
        self.dock = None;
        self.dock_bg.clear();
        self.leads.grid.clear();
        self.leads.fill.clear();
        self.leads.dock.clear();
        self.dock_memory.clear();
        self.dock_memory
            .extend(self.dock_glyphs.iter().filter_map(|cell| {
                Some(Remembered {
                    row: cell.row,
                    col: cell.col,
                    ch: cell.ch,
                    glyph: cell.glyph?,
                })
            }));
        self.dock_glyphs.clear();
        self.dock_rules.clear();
        self.clusters.clear();
        self.dock_clusters.clear();
        // The pictures are restated by every content frame too: one that does
        // not (a screen without any) must not keep the last frame's.
        self.pictures.clear();
        // The effects too: in a frame with no dock (alternate screen) the
        // previous frame's ghost must not hang on.
        self.dock_ghosts.clear();
        self.dock_arrivals.clear();
        self.dock_shown.clear();
        self.dock_shown_active = false;
        // The scene is a content frame's statement like the surface itself: a
        // frame that does not say (no dock) draws none.
        self.dock_scene = None;
        self.dock_rise_px = 0.0;
        self.dock_letters.clear();
        self.context_trailing = None;
        self.context_marks.clear();
        self.dock_sigil = None;
        self.dock_rules_shown.clear();
        self.dock_rules_hidden = false;
        self.dock_fx_written = false;
        self.fill_bg.clear();
        self.fill_glyphs.clear();
        self.fill_rules.clear();
        self.fill_search_match.clear();
        self.fill_search_current.clear();
        // **The band is restated every frame too** and zeroing it carries
        // the same rationale as the dock's surface: had it been kept, on the
        // first frame that turns the fill off (Ctrl-L, entering the alternate
        // screen, a window with no dock) the previous frame's band would hang
        // above the grid. Zero is at the same time the rollback strip's gate —
        // `Renderer::plan` never sets up the third viewport.
        self.fill_rows = 0;
        // The rectangle is zeroed too ([`Frame::clear_caret`]): had it stayed,
        // the caret going dark (`\e[?25l`) or scrolling into history would
        // remove the block from the screen but leave **the colour of the text
        // beneath it** in its old place — a ground-coloured letter, i.e. an
        // invisible cell.
        self.clear_caret();
        // Not in `clear_caret`: a caret gliding over the same frame keeps it.
        self.composing = None;
        self.home = None;
        self.cell_px = (f32::from(cell_px.0), f32::from(cell_px.1));
        self.context_cell_px = f32::from(metrics.context_cell_px());
        self.rule_px = f32::from(metrics.rule_px());
        self.gutter_px = f32::from(metrics.gutter_px());
        self.side_left_px = f32::from(metrics.side_left_px());
        self.grid_left_px = f32::from(metrics.grid_inset().left);
        self.scale = metrics.scale() as f32;
        // At least a pixel: a degenerate scale must not erase the lines.
        self.separator_px = metrics.pt_px(SEPARATOR_PT).max(1.0);
        // **Infinity**, not zero: zero would mean "the dock band is at the
        // top of the window" and every caret would fall into the dock slot.
        // The caller overwrites it in every dock frame
        // ([`Frame::set_dock_band`]) — the motion frame too, because the band
        // advances in its frame as well and the caret's slot decision must
        // look at the band's current top.
        self.dock_top_px = f32::INFINITY;
        // The layout returns to a single input row and the band to "not
        // said": the content frame restates both, and a frame that does not
        // (no dock) never adds the band to the grid.
        self.dock_rows = DOCK_ROWS;
        self.dock_context = true;
        self.dock_band = None;
        self.dock_bottom_px = 0.0;
        // The origin is **zeroed**, not derived from geometry: its source is
        // this frame's fill count and that is known only when the sink loop
        // ends. Leaving it at zero means "this frame has not said yet" and a
        // frame that does not say draws today's (ceiling-glued) layout — better
        // than a silent wrong offset.
        self.origin_px = 0.0;
        // The fraction is under the same contract: a frame that does not say
        // draws on a whole row.
        self.frac_px = 0.0;
        // And the top edge's fade: a frame that does not say draws none.
        self.edge_px = 0.0;
        self.scrollbar = None;
        self.scrollbar_track = None;
        self.scrollbar_marks.iter_mut().for_each(Vec::clear);
        self.scrollbar_blocks.iter_mut().for_each(Vec::clear);
    }

    /// This frame's vertical origin, in **rows**: the content starts this much
    /// lower.
    ///
    /// It takes rows and stores pixels, because the conversion needs the cell
    /// height and that is only here (`cell_px`, written by `clear`). Having the
    /// caller (`link.rs`) deal with pixels would have made it a second reader of
    /// the cell size.
    ///
    /// **A fractional row is legitimate, a fractional pixel is not.** The slide
    /// rests between two rows but the pixel is **rounded to the device grid**,
    /// because where the slide stops is permanent on screen: the link's "no
    /// damage" branch sleeps without ever drawing the frame in which the
    /// animation *settled*, so the last frame left on screen is one step
    /// before settling. For the caret that is a difference below half a pixel
    /// (`crate::motion::POS_EPSILON`), but for **all the text** it is a grid
    /// shifted by half a pixel — a screen that blurs after every Enter.
    /// Rounding closes that and also sharpens the slide itself: the text
    /// advances in whole-pixel steps.
    ///
    /// The second consequence of taking rows and storing pixels: rounding can
    /// only be done where the cell height is known.
    ///
    /// **The scroll fraction is rounded separately**
    /// ([`Frame::set_scroll_frac`]) and [`Frame::origin_px`] adds the two: the
    /// sum differs from a single rounding by at most one pixel — and that only
    /// while the offset is sliding and the fraction is also above zero, i.e. in
    /// a frame where two movements overlap. The gain is in the settled state:
    /// the caret's share comes from the fraction itself, not from the sum, and
    /// it stays at bit-for-bit the same pixel as its letter.
    pub(crate) fn set_origin_rows(&mut self, rows: f32) {
        debug_assert!(self.cell_px.1 > 0.0, "clear(metrics) was not called");
        self.origin_px = (rows * self.cell_px.1).round();
    }

    /// This frame's scroll fraction, in **rows** (`[0, 1)`,
    /// `bt_core::Cursor::scroll_frac`): the grid will be drawn this much lower.
    ///
    /// Called **before** the caret ([`Frame::push_caret`] adds the fraction to
    /// the grid's caret); its order relative to the offset is free. A zero
    /// fraction leaves the frame bit for bit the same as today's: a rounded
    /// zero, an added zero.
    ///
    /// The pixel is clipped to **shorter than a cell**: the `[0, 1)` row
    /// contract must still hold after rounding — a full cell would draw a grid
    /// whose offset has not changed a row lower, make the top row wholly
    /// unselectable and bury the last row's caret under the dock.
    pub(crate) fn set_scroll_frac(&mut self, frac: f32) {
        debug_assert!(self.cell_px.1 > 0.0, "clear(metrics) was not called");
        self.frac_px = (frac * self.cell_px.1)
            .round()
            .clamp(0.0, (self.cell_px.1 - 1.0).max(0.0));
    }

    /// This frame's vertical origin, in pixels; `setViewport`'s `originY` —
    /// the offset plus the scroll fraction **plus the top edge's fade, minus
    /// the band's excess**.
    ///
    /// As the band's drawn height exceeds the PTY share, the grid is drawn
    /// that much higher: the full grid's top is clipped, and the fill band and
    /// the mouse mapping read the same value ([`Frame::dock_band`]). If there
    /// is no band or it is the share's height, the term is zero and the frame
    /// is bit for bit the same as today's.
    ///
    /// **The fade is the fraction's static twin** ([`Frame::edge_px`]): it
    /// lowers the grid's whole world by the leftover the rows leave at the
    /// pane's top, so the grid sits its foot above the dock's share and a row
    /// at rest never enters the fade. Like the fraction it moves the caret with the
    /// grid — the caret's target carries it and its rectangle gives the
    /// origin back ([`Frame::grid_caret`]) — and unlike the fraction it never
    /// changes between content frames, so a motion frame keeps it. Being a
    /// term here is what makes the fill band ([`Frame::fill_origin_px`]), the
    /// mouse's publication and the caret follow it with no second reader.
    /// Zero (`Cut`, `Line`) is today's frame.
    ///
    /// **The grid's foot needs no term of its own**: the rows were cut with
    /// it kept free ([`crate::CellMetrics::grid_inset`]), so it is in the fade's
    /// height in `Fade` and in the leftover under the grid in `Cut` and
    /// `Line`. A band shorter than its share — the remote shape, or none at
    /// all — lowers the grid by the excess alone and the foot comes down with
    /// it: the bottom row keeps the same room above the band's top line, or
    /// above the window's bottom, as above the share at rest.
    pub(crate) fn origin_px(&self) -> f32 {
        self.origin_px + self.frac_px + self.edge_px - self.band_excess().unwrap_or(0.0)
    }

    /// The height of the content's top fade, pixels from the window's top;
    /// zero → none. Which surfaces fade is the plan's decision
    /// ([`crate::Renderer`]).
    pub(crate) fn edge_px(&self) -> f32 {
        self.edge_px
    }

    /// Sets the content's top fade for this frame, pixels from the window's
    /// top — and with it the grid's place: [`Frame::origin_px`] adds it.
    ///
    /// The content frame's one writer is `link.rs`'s `place_edge`, after the
    /// scan and **before** the caret and the origin: the caret's rectangle
    /// and the grid's viewport both read it.
    pub(crate) fn set_edge(&mut self, px: f32) {
        self.edge_px = px;
    }

    /// The band's excess as both consumers read it ([`Frame::dock_band`]):
    /// **never below minus the share**. A band sliding to no band at all can
    /// overshoot its target on a spring; a deeper excess would draw a negative
    /// band and push the grid's bottom row out of the window while the band's
    /// top stays at its bottom. Clamped once, here, so the grid's bottom edge
    /// and the band's top still meet in the overshooting frames.
    fn band_excess(&self) -> Option<f32> {
        let share = dock_height(
            self.dock_share.unwrap_or(DOCK_ROWS),
            self.cell_px.1,
            self.gutter_px,
        );
        self.dock_band.map(|extra| extra.max(-share))
    }

    /// The sink's single entry: if the cell has a background it is painted,
    /// if it has ink it is drawn, if it has a rule it is drawn — if it has all
    /// three, all three.
    ///
    /// A cell produces **up to two** rules: underline and strikeout. They are
    /// separate fields in `bt-core` because they are separate in SGR; when they
    /// meet in the same cell both are drawn.
    pub(crate) fn push(&mut self, cell: Cell) {
        // The arithmetic common to the four branches (background, glyph,
        // underline, strikeout) once: calling `pos()` four times per cell has
        // no gain and would mean four copies that could diverge.
        let pos = self.pos(cell.col, cell.row);
        self.note_edge(&cell);
        if let Some(bg) = cell.bg {
            // The counter and the list having the **same** length is the
            // proof that nothing not counted, like the caret, leaked into
            // `bg`; the caret has its own slot
            // ([`Frame::grid_caret`]) and never enters here.
            debug_assert_eq!(
                self.bg.len(),
                self.bg_count,
                "an instance that is not counted leaked into `bg`"
            );
            self.bg.push(Instance {
                pos,
                size: [self.cell_px.0, self.cell_px.1],
                rgba: bg.to_array(),
            });
            self.bg_count += 1;
        }
        // A cell with no ink produces no glyph: it would spend a slot in the
        // atlas, an instance in the buffer and a fully transparent quad on the
        // GPU. `bt-core` makes the distinction (a space, hidden text and the
        // second cell of a wide character are all `None`); there is no flag to
        // ask here. The rule branches do **not depend** on it: an underlined
        // space has no ink but gets its line (there are seven in the smoke
        // recipe).
        if let Some(ch) = cell.ch {
            self.glyphs.push(GlyphCell {
                pos,
                ch,
                face: face(cell.bold, cell.italic),
                // The grid is **always** in the display font: the only place
                // for the small class is the dock's context row
                // ([`Frame::push_dock`]).
                size: SizeClass::Normal,
                rgba: cell.fg.to_array(),
                wide: cell.wide,
                cluster: cell.cluster,
                col: cell.col,
                row: cell.row,
                glyph: None,
                continues: cell.continues,
            });
        }
        if let Some(kind) = rule_kind(cell.underline) {
            self.rules.push(RuleCell {
                pos,
                kind,
                // SGR 58 if present, otherwise the foreground (`bt-core`).
                rgba: cell.underline_color.unwrap_or(cell.fg).to_array(),
            });
        }
        if cell.strikeout {
            self.rules.push(RuleCell {
                pos,
                kind: RuleKind::Strike,
                // Strikeout does **not** use SGR 58: in SGR strikeout has no
                // colour of its own and `underline_color` is, by name, the
                // underline's.
                rgba: cell.fg.to_array(),
            });
        }
    }

    /// The selection's row runs: **one** quad per run, as the pieces of a
    /// single rounded-corner shape.
    ///
    /// One instance per run, not per cell: the bridged gaps have no cell of
    /// their own (they never reach the sink) and the seam between neighbouring
    /// quads could leave a translucent line at a fractional cell width.
    ///
    /// **The whole slice at once**, not run by run: a corner's decision
    /// depends on the neighbouring row's run (`pencere_view::bands`). The
    /// instance's `rgba` slot here is not a colour but a **corner mask** —
    /// per corner `1` convex, `0` square; the concave fill is a separate `r×r`
    /// instance and its mask has `-1` at the corner that is the circle's
    /// centre (`selection_fragment`). The colour and the radius are a single
    /// uniform per frame ([`Frame::selection_rgba`],
    /// [`Frame::selection_radius`]), the same path as the caret's alignment
    /// escape.
    ///
    /// The colour is the caller's choice by focus
    /// (`bt_core::SelectionRuns::color`): the focus does not enter `bt-core`
    /// and is not asked here either.
    pub(crate) fn push_selection(&mut self, runs: &[SelectionRun], rgba: LinearRgba) {
        debug_assert!(self.cell_px.0 > 0.0, "clear(metrics) was not called");
        self.selection_rgba = rgba.to_array();
        let mut out = std::mem::take(&mut self.selection);
        self.selection_parts(runs, |frame, col, row| frame.pos(col, row), &mut out);
        self.selection = out;
    }

    /// The dock's selection runs: one run per visual row of the input block
    /// (`bt_core::Session::dock`'s `runs`; a long line wraps). By the
    /// **same** path as the grid's shape ([`Frame::selection_parts`]) — the
    /// corner decision looks at the neighbouring row's run, so a selection
    /// across rows is a single-piece shape; the position is dock-local
    /// ([`Frame::dock_pos`]). The colour and radius are the same uniform as the
    /// grid's — there is a single selection in a window and its colour is
    /// written by [`Frame::push_selection`] in every content frame.
    pub(crate) fn push_dock_selection(&mut self, runs: &[SelectionRun]) {
        debug_assert!(self.cell_px.0 > 0.0, "clear(metrics) was not called");
        let mut out = std::mem::take(&mut self.dock_selection);
        self.selection_parts(runs, |frame, col, row| frame.dock_pos(col, row), &mut out);
        self.dock_selection = out;
    }

    /// The quads and concave fills of the selection runs, in `pos`'s
    /// coordinate space — the **single** shape decision of the two surfaces
    /// (grid, dock); only the cell's position differs.
    ///
    /// The shape itself is pencere's (`pencere_view::bands`, the one every
    /// host and the kit's editor draw a selection by): the runs go in as boxes, the
    /// pieces come out as boxes, and this turns them into the shader's
    /// instances — a body's corner mask is `1` where its radius is not
    /// zero and `0` where it is, and a fillet is an `r×r` quad with `-1` at
    /// the corner that is the circle's centre. The radius is one uniform per
    /// frame ([`Frame::selection_radius`]); `bands` holds a corner to what the
    /// shape can take, which on a cell grid is that radius (a step is at least
    /// a cell wide, a band at least a cell).
    fn selection_parts(
        &self,
        runs: &[SelectionRun],
        pos: impl Fn(&Self, u16, u16) -> [f32; 2],
        out: &mut Vec<Instance>,
    ) {
        let (cw, ch) = self.cell_px;
        let bands: Vec<bands::Band> = runs
            .iter()
            .map(|run| {
                debug_assert!(run.first <= run.last, "reversed run: {run:?}");
                let at = pos(self, run.first, run.row);
                let width = (f32::from(run.last.saturating_sub(run.first)) + 1.0) * cw;
                bands::Band::new(at[1], at[1] + ch, at[0], at[0] + width)
            })
            .collect();
        for part in bands::rounded(&bands, self.selection_radius()) {
            out.push(match part {
                bands::Part::Body { rect, radii, .. } => Instance {
                    pos: [rect.x, rect.y],
                    size: [rect.w, rect.h],
                    rgba: radii.map(|radius| if radius > 0.0 { 1.0 } else { 0.0 }),
                },
                bands::Part::Fillet { rect, corner, .. } => {
                    // The mask's index of the quad's corner that carries the circle's centre
                    // (TL, TR, BR, BL are 0..4): the one across from the turn's corner.
                    let centre = match corner {
                        bands::Corner::TopLeft => 3,
                        bands::Corner::TopRight => 2,
                        bands::Corner::BottomRight => 1,
                        bands::Corner::BottomLeft => 0,
                    };
                    let mut mask = [0.0; 4];
                    mask[centre] = -1.0;
                    Instance {
                        pos: [rect.x, rect.y],
                        size: [rect.w, rect.h],
                        rgba: mask,
                    }
                }
            });
        }
    }

    /// The search highlight's runs on the grid: the selection's shape
    /// ([`Frame::selection_parts`], `SELECTION_RADIUS`) but the corners are
    /// **per match** — [`Frame::selection_parts`] assumes one run per row and
    /// array adjacency, whereas search puts several runs on a row and two
    /// separate matches on consecutive rows must not fuse into a single shape
    /// A single wrapped match does fuse: `SearchRun::continues`
    /// says so.
    ///
    /// The colours are the caller's choice by focus (`bt_core::SearchRuns`),
    /// the selection's rule.
    pub(crate) fn push_search(
        &mut self,
        runs: &[SearchRun],
        matched: LinearRgba,
        current: LinearRgba,
    ) {
        debug_assert!(self.cell_px.0 > 0.0, "clear(metrics) was not called");
        self.search_match_rgba = matched.to_array();
        self.search_current_rgba = current.to_array();
        let mut lists = (
            std::mem::take(&mut self.search_match),
            std::mem::take(&mut self.search_current),
        );
        self.search_parts(runs, &mut lists);
        (self.search_match, self.search_current) = lists;
    }

    /// The fill band's search runs; the rows are fill-local and drawn in the
    /// band's own viewport (the precedent of [`Frame::push_fill_block`] — the
    /// position is still [`Frame::pos`], the space is the viewport's). The
    /// colours are the uniform [`Frame::push_search`] wrote: that must be
    /// called first.
    pub(crate) fn push_fill_search(&mut self, runs: &[SearchRun]) {
        debug_assert!(
            runs.iter().all(|run| run.row < self.fill_rows),
            "fill search is outside the band: {runs:?} / {}",
            self.fill_rows
        );
        let mut lists = (
            std::mem::take(&mut self.fill_search_match),
            std::mem::take(&mut self.fill_search_current),
        );
        self.search_parts(runs, &mut lists);
        (self.fill_search_match, self.fill_search_current) = lists;
    }

    /// Splits the runs into matches and passes each match through
    /// [`Frame::selection_parts`] on its own slice; the current match goes to
    /// the second list. A match is runs adjacent by the `continues` bit:
    /// `bt-core` gives a match's runs back to back but the next match can start
    /// on a higher row (after a match wrapping onto 5–6, a second one on 5), so
    /// the list is **not sorted**, only split. Even if the list's first run is
    /// `continues` it counts as a new match — its head is on the other surface
    /// (the band) or off screen.
    fn search_parts(&mut self, runs: &[SearchRun], lists: &mut (Vec<Instance>, Vec<Instance>)) {
        let mut scratch = std::mem::take(&mut self.search_scratch);
        let mut start = 0;
        while start < runs.len() {
            let head = runs[start];
            // The continuation run is on the row **immediately below** the
            // previous run; a continuation that does not hold the row (only on
            // malformed input) splits the shape, it does not fuse it.
            let end = runs
                .windows(2)
                .skip(start)
                .position(|pair| {
                    !pair[1].continues || Some(pair[1].row) != pair[0].row.checked_add(1)
                })
                .map_or(runs.len(), |i| start + 1 + i);
            scratch.clear();
            scratch.extend(runs[start..end].iter().map(|run| SelectionRun {
                row: run.row,
                first: run.first,
                last: run.last,
            }));
            let out = if head.current {
                &mut lists.1
            } else {
                &mut lists.0
            };
            self.selection_parts(&scratch, |frame, col, row| frame.pos(col, row), out);
            start = end;
        }
        self.search_scratch = scratch;
    }

    /// This frame's match-highlight pieces ([`Frame::push_search`]).
    pub(crate) fn search_match_instances(&self) -> &[Instance] {
        &self.search_match
    }

    /// This frame's current-match pieces ([`Frame::push_search`]).
    pub(crate) fn search_current_instances(&self) -> &[Instance] {
        &self.search_current
    }

    /// The band's match-highlight pieces, fill-local.
    pub(crate) fn fill_search_match_instances(&self) -> &[Instance] {
        &self.fill_search_match
    }

    /// The band's current-match pieces, fill-local.
    pub(crate) fn fill_search_current_instances(&self) -> &[Instance] {
        &self.fill_search_current
    }

    /// The `search_match` colour, linear — `selection_fragment`'s colour uniform.
    pub(crate) fn search_match_rgba(&self) -> [f32; 4] {
        self.search_match_rgba
    }

    /// The `search_current` colour, linear.
    pub(crate) fn search_current_rgba(&self) -> [f32; 4] {
        self.search_current_rgba
    }

    /// This frame's selection pieces; [`Frame::push_selection`]'s quads.
    pub(crate) fn selection_instances(&self) -> &[Instance] {
        &self.selection
    }

    /// The dock's selection pieces, dock-local ([`Frame::push_dock_selection`]).
    pub(crate) fn dock_selection_instances(&self) -> &[Instance] {
        &self.dock_selection
    }

    /// The selection's colour, linear — `selection_fragment`'s colour uniform.
    pub(crate) fn selection_rgba(&self) -> [f32; 4] {
        self.selection_rgba
    }

    /// The selection's corner radius, in pixels: the selection's own ratio
    /// ([`SELECTION_RADIUS`]), not the user's `cursor_radius` (the
    /// key is the caret's). Its clamp is from [`caret_radius_px`], i.e. half
    /// the width on a one-cell run.
    pub(crate) fn selection_radius(&self) -> f32 {
        caret_radius_px(self.cell_px, SELECTION_RADIUS)
    }

    /// A command block's mark: the chevron drawn at **column 0**, on the
    /// command's own row.
    ///
    /// **The colour is carried, not produced.** `bt-core` hands over the
    /// "which rows, which colour" question already resolved ([`Block`]); a
    /// branch here that recognises exit codes would be in the wrong place
    /// (the decision is here, the painting there).
    ///
    /// It **goes through** [`Frame::pos`] and must: the dock's prompt mark
    /// goes through the same row (`dock::render`, column 0), so the alignment
    /// of the two marks is not something computed but the result of a single
    /// formula. As long as it was placed with a separate arithmetic — in the
    /// middle of the margin — it stood half a margin to the left of the
    /// dock's.
    ///
    /// The column the mark sits in is **empty**, because the prompt really is
    /// two columns wide (`assets/shell/zsh/dock.zsh` → `__bateri_ps1`, the
    /// same number as `dock::TEXT_COL`). The mark does not cover the command's
    /// letter and the drawing does not lie to the terminal — the alternative
    /// was shifting the command line while drawing it, which would have broken
    /// the mouse mapping and the line wrapping.
    ///
    /// The sprite is exactly one cell tall (the `cell` pipeline's fixed slot)
    /// but its ink is gathered in the middle of the cell
    /// (`bt_atlas::raster::chevron`).
    pub(crate) fn push_block(&mut self, block: Block) {
        let h = self.cell_px.1;
        debug_assert!(h > 0.0, "clear(metrics) was not called");
        // **The mark is no longer a rectangle, it is the dock's chevron
        // itself** (the user: "in the grid part the result colour
        // boxes will be this new > too, their colours staying the same"). The
        // two already said the same thing — a prompt mark in the phase colour —
        // and drawing them with separate shapes was not a design decision but
        // a leftover.
        //
        // The sprite is exactly one cell tall (the `cell` pipeline's fixed
        // slot) but its ink is gathered in the middle of the cell
        // (`bt_atlas::raster::chevron`), so it stays within the left margin.
        //
        // **AT COLUMN 0, not inside the margin.** The dock's prompt mark is
        // there too (`dock::render`, column 0), so the alignment of the two
        // marks is not computed — both go through `Frame::pos` and come from
        // the same formula. As long as it was put in the middle of the margin
        // it stood half a margin to the left of the dock's mark and the user
        // saw this.
        //
        // The column does not collide with the command, because the prompt is
        // now **really** two columns wide (`assets/shell/zsh/dock.zsh` →
        // `__bateri_ps1`): the command text starts at column 2 and the mark
        // falls on top of the gap at 0. The drawing does not lie to the
        // terminal, so the mouse mapping and the line wrapping are left
        // untouched.
        //
        // The height is exactly one cell: the mark shows the command's row,
        // not a range (`bt_core::Block`). The row range does not cross the
        // boundary, so there is no "reversed range" left to validate here.
        self.stripes.push(RuleCell {
            pos: self.pos(0, block.row),
            kind: RuleKind::Chevron,
            rgba: block.stripe.to_array(),
        });
    }

    /// The fill band's block mark — [`Frame::push_block`]'s band twin.
    ///
    /// A separate call, because it is a separate **coordinate space**: the row
    /// is fill-local (`0..fill`) and the list is drawn in the band's own
    /// `setViewport` (`fill_rules`, the third surface). Had it been written to
    /// the grid's `stripes`, the mark would have appeared beside the grid row
    /// with the same number, not beside the row the band shows.
    ///
    /// The shape, column and colour source are the **same** as the grid's: the
    /// same chevron sprite, column 0, the phase colour `bt-core` gives. There
    /// is no second design decision — all the band gained is access to the
    /// list.
    pub(crate) fn push_fill_block(&mut self, block: Block) {
        debug_assert!(
            block.row < self.fill_rows,
            "fill mark is outside the band: {} / {}",
            block.row,
            self.fill_rows
        );
        self.fill_rules.push(RuleCell {
            pos: self.pos(0, block.row),
            kind: RuleKind::Chevron,
            rgba: block.stripe.to_array(),
        });
    }

    /// The caret block; it does **not** enter `bg_count` and an invisible
    /// caret is not drawn.
    ///
    /// It writes two things at once, deliberately in a single call: the block
    /// itself into the background list as a rectangle (`rgba` — the theme's
    /// accent), and the colour of **the text under the block** into the `cell`
    /// pipeline's uniform (`cursor.text` — `bt-core`'s decision). Had they been
    /// separate calls one could be called and the other forgotten, and the
    /// symptom would be silent: the caret in the right place, the letter under
    /// it unreadable.
    ///
    /// **The position comes from `at`, not from `cursor`**, and in cell units
    /// as `f32`: a gliding caret is not an integer while between two cells.
    /// `cursor` is still needed, because the others (`visible`, `text`) are
    /// `bt-core`'s decision and do not depend on position — the intermediate
    /// position is the drawer's, the target the boundary's.
    ///
    /// **`at` is a screen row, not a grid row** (`crate::motion`): the
    /// caret is exempt from the offset, because on Enter the grid row goes up
    /// by one while the offset goes down by one and the caret's place on
    /// screen never changes. While the content flows up behind it, the caret
    /// stays on its bottom row.
    ///
    /// **`alpha` is written to both** (`crate::motion::Motion::alpha`): while
    /// Reduce Motion is on the caret fades in at its new cell and the block
    /// and the colour of the text under it must fade in **together**. Had they
    /// been separate the letter would be painted in the colour of a block not
    /// yet visible — a ground-coloured letter on the ground, i.e. an unreadable
    /// cell. Outside the fade it is `1.0`, so this path carries the same two
    /// values every frame.
    pub(crate) fn push_caret(
        &mut self,
        at: [f32; 2],
        text: LinearRgba,
        rgba: LinearRgba,
        alpha: f32,
        shape: CaretShape,
        focused: bool,
    ) {
        // **Hollowing out is only for the block.** The underline and the
        // vertical bar are already thin strips; their "hollow" state is a
        // one-pixel frame, i.e. nothing — moreover the edge thickness is
        // `rule_px` and so is the strip's own, so the subtraction would swallow
        // the body entirely. For those shapes the unfocused signal is the
        // blink stopping.
        //
        // **The third term is the user's** (`[terminal] cursor_unfocused`):
        // `"solid"` turns hollowing off and does **not touch** the blink —
        // the blink stopping when unfocused is a separate decision, the two
        // being separate signals.
        let hollow = !focused
            && matches!(shape, CaretShape::Block)
            && self.caret_style.unfocused == UnfocusedCaret::Hollow;
        self.caret_hollow = hollow;
        let mut pos = self.pos_at(at);
        // **The slot is chosen before the shift** and the fraction is added
        // to the caret in the grid's slot ([`Frame::frac_px`]): the grid is
        // that much lower, and the caret must stay on top of its letter. The
        // dock slot is exempt from the shift — the dock is a separate surface
        // and a caret standing there is not part of the scrolled screen. The
        // choice looks at the unshifted position, because the fraction is not
        // a handover: had it pushed the caret on the grid's last row into the
        // dock's slot, it would be drawn not **under** the dock's ground but on
        // top of it, detached from its letter — whereas the dock also covers
        // the grid's overflowing letter.
        //
        // **Known limit:** in a grid-to-dock handover slide the fraction drops
        // in the frame that crosses the threshold, so the caret jumps by the
        // fraction in that frame. The fraction is above zero only during a
        // gesture in progress and the handover is at the end of a command, so
        // the two coinciding in the same frame is narrow; closing it would mean
        // moving the fraction into the caret's animator.
        //
        // **An overlap below half a pixel is not a handover**: in a
        // remote session the band's excess is fractional
        // (`(band_px − dock_px) / cell_h`) and not exactly representable in
        // `f32`; the bottom edge of the caret on the last row would exceed the
        // band's top by an epsilon, pass into the dock slot, paint its letter
        // and lose the fraction. A real overlap is at least one pixel.
        let in_dock = pos[1] + self.cell_px.1 > self.dock_top_px + 0.5;
        if !in_dock {
            pos[1] += self.frac_px;
        }
        // **The shape lives in `Frame`**, not carried in a signature and
        // forgotten: a motion frame ([`Frame::move_caret`]) never goes to
        // `bt-core` and does not know the shape. Without the field a beam
        // would turn back into a block on the first motion frame and the
        // symptom would be "the caret sometimes changes shape".
        self.caret_shape = shape;
        // **The rectangle is in window space and goes to both glyph
        // encodes.** It is compared with the fragment's `[[position]]`, and
        // that coordinate is **after** the viewport transform, i.e. the same
        // space for both the grid's and the dock's glyphs. Since `at` is a
        // screen row no translation is needed — formerly the dock had its own
        // rectangle and the encode moved it with `shifted_y`; the single caret
        // removed that translation altogether.
        let rects = caret_rect(pos, self.cell_px, shape, self.rule_px, hollow);
        let (opaque_pos, opaque_size) = rects.opaque;
        let mut bottom = opaque_pos[1] + opaque_size[1];
        // **The grid's caret does not invert in the dock band.** The caret on
        // the last row, shifted by the fraction, can enter the band and there,
        // together with its letter, stay under the dock's opaque ground; the
        // rectangle, however, goes to both glyph encodes and, had it not been
        // clipped, the dock's letters in that column would be drawn in the
        // ground colour, i.e. invisible. In a frame with no dock the limit is
        // infinite and the clipping is the identity.
        if !in_dock {
            bottom = bottom.min(self.dock_top_px);
        }
        self.cursor = CursorBlock {
            rect: [
                opaque_pos[0],
                opaque_pos[1],
                opaque_pos[0] + opaque_size[0],
                bottom.max(opaque_pos[1]),
            ],
            rgba: with_alpha(text, alpha),
        };
        // **The painted rectangle is kept separate**, not derived from
        // `CursorBlock`'s: today they are equal, but on a hollow caret
        // the inversion area empties while the painted area
        // stays. This is the fragment SDF's core; in screen space, i.e. the
        // same space as `[[position]]`.
        let (painted_pos, painted_size) = rects.painted;
        self.caret_core = [
            painted_pos[0],
            painted_pos[1],
            painted_pos[0] + painted_size[0],
            painted_pos[1] + painted_size[1],
        ];
        // **Slot selection is a necessity of the painter's algorithm.** The
        // block must be drawn **after** the ground of the surface it will stand
        // on but **before** its glyphs: had it stayed in the grid's slot the
        // dock's opaque ground would cover it, and had it stayed in the dock's
        // slot it would paint the grid's letter. The criterion is overlap: if
        // the caret has entered the dock band by even one pixel it moves to the
        // dock's slot and stays **on top** there — so that no half-clipped
        // block is seen in the handover frames.
        //
        // One caret, one rectangle, one instance; what changes is only which
        // encode it enters.
        let caret = Caret {
            at: pos,
            rgba: with_alpha(rgba, alpha),
        };
        if in_dock {
            self.dock_caret = Some(caret);
        } else {
            self.grid_caret = Some(caret);
        }
    }

    /// **The motion frame's single end**: moves the caret while keeping the
    /// lists.
    ///
    /// The grid is not dirty, so the glyph and rule lists are still valid —
    /// rebuilding them would mean taking the `Term` lock 120 times a second
    /// and fighting "the render path does not block" right there. The background list is trimmed to `bg_count`: the only thing
    /// trimmed is the previous frame's caret, because [`Frame::push`] must add
    /// backgrounds **before** the caret and a `debug_assert` holds that. The
    /// trimming keeps that guard valid — the list stays in "backgrounds first,
    /// then caret" order in any case.
    ///
    /// **It does not touch the stripe list**, which is part of the same
    /// sentence: if the grid did not change, the blocks' row ranges did not
    /// change either, so the stripe must not change. Had the stripe not been
    /// in a separate list, this trimming would have erased it.
    pub(crate) fn move_caret(
        &mut self,
        at: [f32; 2],
        text: LinearRgba,
        rgba: LinearRgba,
        alpha: f32,
        focused: bool,
    ) {
        // **The shape is kept, the focus is not** and the distinction is at
        // the source: the shape comes from `bt-core` and this path has no
        // access to it, whereas the focus is `bt-gpu`'s own bit
        // (`DisplayLink::set_focused`) and can be read every frame. Keeping a
        // stored copy would make it **stale**: if an animation is in flight
        // while the focus turns, the caret would keep being drawn hollow and
        // fill in only at the next **content** frame — the user saw this as
        // "the frame stays, the inside fills in later" (2026-09-20).
        let shape = self.caret_shape;
        self.clear_caret();
        self.push_caret(at, text, rgba, alpha, shape, focused);
    }

    /// Empties all three of the caret's slots: the two instances and the
    /// rectangle.
    ///
    /// A separate function, because it has two callers and both **must**
    /// empty **everything**: [`Frame::clear`] (new frame) and
    /// [`Frame::move_caret`] (motion frame). Had one been forgotten, in a
    /// handover frame the caret would be drawn in two places at once — the
    /// slot changes but the old one is not cleared.
    fn clear_caret(&mut self) {
        self.grid_caret = None;
        self.dock_caret = None;
        self.cursor = CursorBlock::default();
        self.caret_core = [0.0; 4];
        self.hidden_caret = None;
    }

    /// Records where the grid's cursor stands while the frame does not draw
    /// it — the program hid it (`\e[?25l`) — in screen cells, the same space
    /// as [`Frame::push_caret`]'s `at`.
    ///
    /// Programs that draw their own caret hide the terminal's and leave it on
    /// their input line, and the text input system anchors its surfaces to
    /// that cell, as other terminals do. The caller passes only a real
    /// place: a cursor scrolled out of the window has none (its row is
    /// clamped to the window's edge).
    pub(crate) fn set_hidden_caret(&mut self, at: [f32; 2]) {
        self.hidden_caret = Some(at);
    }

    /// Records where the text an input method is composing starts, in the
    /// space of [`Frame::push_caret`]'s `at`, on either surface. The caret is
    /// drawn inside or after that text; a candidate window belongs at its
    /// start, and stays there while the text grows.
    pub(crate) fn set_composing(&mut self, at: [f32; 2]) {
        self.composing = Some(at);
    }

    /// The cell at `at`, `[x0, y0, x1, y1]`, placed as [`Frame::push_caret`]
    /// places a caret: the grid's lowered by the scroll fraction, the dock's
    /// not.
    fn cell_px_at(&self, at: [f32; 2]) -> [f32; 4] {
        let [x, mut y] = self.pos_at(at);
        if y + self.cell_px.1 <= self.dock_top_px + 0.5 {
            y += self.frac_px;
        }
        [x, y, x + self.cell_px.0, y + self.cell_px.1]
    }

    /// Records the cell the caret belongs in, in the space of
    /// [`Frame::push_caret`]'s `at`: the drawn one glides there.
    pub(crate) fn set_home(&mut self, at: [f32; 2]) {
        self.home = Some(at);
    }

    /// The cell the caret belongs in, `[x0, y0, x1, y1]` in the space of
    /// [`Frame::insertion_px`]; `None` when the frame has no caret. Whole, and
    /// where the glide ends: a surface that is placed once and stays is placed
    /// by this and not by the rectangle of one moment.
    pub(crate) fn home_px(&self) -> Option<[f32; 4]> {
        self.home.map(|at| self.cell_px_at(at))
    }

    /// The insertion point the text input system anchors its surfaces to —
    /// the input source indicator, the accent popover, a candidate window —
    /// `[x0, y0, x1, y1]` in window space, physical pixels from the top-left;
    /// `None` when the frame has none.
    ///
    /// **The drawn caret's own rectangle** ([`Frame::caret_core`]), so the
    /// surface stands where the eye sees the caret, in either surface (grid
    /// or dock) and through its glide. A hidden cursor gives its cell, placed
    /// as [`Frame::push_caret`] places a grid caret: lowered by the scroll
    /// fraction. While text is composed it is the cell that text starts in
    /// ([`Frame::set_composing`]).
    pub(crate) fn insertion_px(&self) -> Option<[f32; 4]> {
        if let Some(at) = self.composing {
            return Some(self.cell_px_at(at));
        }
        let [x0, y0, x1, y1] = self.caret_core;
        if x1 > x0 && y1 > y0 {
            return Some(self.caret_core);
        }
        self.hidden_caret.map(|at| self.cell_px_at(at))
    }

    /// Overrides the SDF uniform — test only; its limit is in the field's doc.
    #[cfg(test)]
    pub(crate) fn force_caret_sdf(&mut self, shape: [f32; 4]) {
        self.caret_sdf_override = Some(shape);
    }

    /// One cell of the dock; [`Frame::push`]'s twin but in **dock-local**
    /// coordinates and without entering the counters.
    ///
    /// The row comes from `bt-core` dock-local (0 = the input row) and stays
    /// so here: what carries the dock onto the screen is the second
    /// `setViewport` ([`crate::Renderer`]), not arithmetic. That it never sees
    /// the offset (`origin_px`) follows from this — the exemption is
    /// **structural**, not by subtraction.
    ///
    /// It shares the left margin with the grid ([`Frame::pos_at`]): the dock's
    /// columns are aligned with the grid's and the margin reserved for the
    /// stripe stays empty in the dock too.
    pub(crate) fn push_dock(&mut self, cell: Cell) {
        let pos = self.dock_pos(cell.col, cell.row);
        if let Some(glyph) = self.dock_glyph(cell) {
            // The context row's letters are what the arrival scene types out;
            // the column is kept because the glyph itself carries only pixels.
            if self.is_context_row(cell.row) {
                self.dock_letters.push((self.dock_glyphs.len(), cell.col));
            }
            self.dock_glyphs.push(glyph);
        }
        // The context row's entries are remembered by list and column: the
        // trailing zone's start is only known after the cells are in
        // ([`Frame::set_context_trailing`]), and it moves them then. The
        // glyphs are remembered above (`dock_letters`).
        let context = self.is_context_row(cell.row);
        if let Some(bg) = cell.bg {
            // The caret is **no longer in this list**: it has its own slot and
            // the encode draws it after the dock's backgrounds
            // ([`Frame::push_caret`]), so the "no background after the caret"
            // guard is no longer needed either — the order is in the encode,
            // not in the list.
            if context {
                self.context_marks.push(ContextMark {
                    list: ContextList::Bg,
                    index: self.dock_bg.len(),
                    col: cell.col,
                });
            }
            self.dock_bg.push(Instance {
                pos,
                size: [self.cell_px.0, self.cell_px.1],
                rgba: bg.to_array(),
            });
        }
        if let Some(kind) = rule_kind(cell.underline) {
            if context {
                self.context_marks.push(ContextMark {
                    list: ContextList::Rules,
                    index: self.dock_rules.len(),
                    col: cell.col,
                });
            }
            self.dock_rules.push(RuleCell {
                pos,
                kind,
                rgba: cell.underline_color.unwrap_or(cell.fg).to_array(),
            });
        }
        if cell.strikeout {
            if context {
                self.context_marks.push(ContextMark {
                    list: ContextList::Rules,
                    index: self.dock_rules.len(),
                    col: cell.col,
                });
            }
            self.dock_rules.push(RuleCell {
                pos,
                kind: RuleKind::Strike,
                rgba: cell.fg.to_array(),
            });
        }
    }

    /// A dock cell's glyph — the **common** translation of [`Frame::push_dock`]
    /// and the typing effects ([`Frame::set_dock_fx`]).
    ///
    /// A single place, because the effect's drawing at `t = 1` must be pixel
    /// for pixel the same as the static glyph: had the
    /// position, face, size class or colour been computed in two places, the
    /// letter would jump for a moment in the handover frame.
    fn dock_glyph(&self, cell: Cell) -> Option<GlyphCell> {
        cell.ch.map(|ch| GlyphCell {
            pos: self.dock_pos(cell.col, cell.row),
            ch,
            face: face(cell.bold, cell.italic),
            // The **same threshold** as the position ([`Frame::column_px`]):
            // had they diverged the letter would be in one measure and its step
            // in another.
            size: if self.is_context_row(cell.row) {
                SizeClass::Small
            } else {
                SizeClass::Normal
            },
            // **The boundary can now also give `true` here**: the
            // dock's column accumulates from width, not from the character
            // index, so the head cell of a wide character arrives marked and a
            // glyphless ground cell falls on the spacer column. Earlier the
            // comment on this line said "the boundary always gives `false`" and
            // that was exactly the rationale for reading the field from the
            // cell — "if `bt-core` ever removed it this line would silently
            // stay old". It did; the line did not silently stay old, because
            // the constant was not written.
            wide: cell.wide,
            rgba: cell.fg.to_array(),
            // The context row (small class) carries no clusters: the
            // boundary pushes no clustered cell there.
            cluster: cell.cluster,
            col: cell.col,
            row: cell.row,
            glyph: None,
            continues: cell.continues,
        })
    }

    /// Lets `shape` decide, for the grid's and the fill band's cells, which
    /// ones the font's own rules draw as another glyph ([`GlyphCell::glyph`]).
    ///
    /// The cells are complete here and the atlas is not in `Frame` (the
    /// reason is [`GlyphCell`]'s doc), so the caller that holds both brings
    /// the shaper. Each list is its own surface: a row of the band is never the
    /// continuation of a row of the grid.
    pub(crate) fn shape_grid(&mut self, mut shape: impl FnMut(&mut [GlyphCell], Above<'_>)) {
        let above = |lead| Above { lead, margin: 0 };
        shape(&mut self.glyphs, above(&self.leads.grid));
        shape(&mut self.fill_glyphs, above(&self.leads.fill));
    }

    /// The dock's twin of [`Frame::shape_grid`], run **before** the typing
    /// effects are written: an arrival is a copy of the dock's glyph and
    /// carries the answer from here. It shapes the whole list, arrivals
    /// included — [`Frame::set_dock_fx`] takes the in-flight ones out of the
    /// list to be drawn, and a letter's neighbours must not be shaped as if
    /// it had not been typed.
    pub(crate) fn shape_dock(&mut self, shape: impl FnOnce(&mut [GlyphCell], Above<'_>)) {
        // The rows of the input start after the mark: that indent is the
        // dock's, not text.
        let above = Above {
            lead: &self.leads.dock,
            margin: bt_core::DOCK_TEXT_COL,
        };
        shape(&mut self.dock_glyphs, above);
    }

    /// Draws the ligature the grid's cursor is in as the characters it
    /// stands for: while the cursor is on a cell of a joined shape, every
    /// cell of that shape is shown as itself, so the cursor lands on one
    /// character and the user sees what they are editing. The font's other
    /// answers are not touched, and the row is not shaped again.
    pub(crate) fn unjoin_grid(&mut self, row: u16, col: u16) {
        unjoin(&mut self.glyphs, row, col);
    }

    /// The dock's twin of [`Frame::unjoin_grid`], for the dock's caret (a
    /// cell of the dock's own rows and columns). The band has no cursor.
    pub(crate) fn unjoin_dock(&mut self, row: u16, col: u16) {
        unjoin(&mut self.dock_glyphs, row, col);
    }

    /// The glyph the previous dock drew at `cell`'s place for its character:
    /// what a ghost born of that cell keeps drawing as. A slice of a joined
    /// shape is not remembered: the ghost is one cell, and one slice of a
    /// ligature alone is half a glyph, so it fades as its character.
    pub(crate) fn recalled(&self, cell: &Cell) -> Option<Shaped> {
        let ch = cell.ch?;
        self.dock_memory
            .iter()
            .find(|held| (held.row, held.col, held.ch) == (cell.row, cell.col, ch))
            .map(|held| held.glyph)
            .filter(|glyph| glyph.cells == 1)
    }

    /// Finishes the in-flight arrivals **whose static glyph cannot be found**
    /// — in the content frame, after the dock has been pushed.
    ///
    /// The match is position (row and column; the pixel passing through the
    /// same [`Frame::dock_pos`], i.e. exact equality) and character. An
    /// arrival that cannot be found either fell outside the window or that
    /// character is no longer there — on a wrapped input the letter that
    /// slides behind the edit also ends here; had it been drawn,
    /// a letter not on the line would appear. Ghosts are not asked: they have
    /// no static glyph to begin with.
    pub(crate) fn suppress_dock(&self, fx: &mut GlyphFx) {
        fx.retain(|fx| fx.kind == Kind::Ghost || self.static_arrival(fx).is_some());
    }

    /// The arrival's static glyph, in `dock_glyphs`.
    fn static_arrival(&self, fx: &Fx) -> Option<usize> {
        let pos = self.dock_pos(fx.cell.col, fx.cell.row);
        self.dock_glyphs
            .iter()
            .position(|glyph| glyph.pos == pos && Some(glyph.ch) == fx.cell.ch)
    }

    /// Writes the typing effects for this frame; both the content frame and
    /// the motion frame pass through here (the dock's static lists are kept
    /// in the motion frame, only the effects advance). The dock's arrival
    /// scene ([`Frame::set_dock_scene`]) is turned into effects here too, from
    /// the same lists.
    ///
    /// The static glyph of an in-flight arrival is **removed** from the list to
    /// be drawn (`dock_shown`), otherwise `fade` would fade in on top of the
    /// static glyph and nothing would be visible. `dock_glyphs` is not
    /// touched: when the effect finishes the static glyph must come back
    /// without the dock being pushed again.
    ///
    /// `heat` is the theme's `cursor` colour (the `heat` effect's hot colour);
    /// both writers hold the theme.
    ///
    /// `table` is the effects' cluster table ([`GlyphFx::clusters`]); the
    /// ghosts' clusters are copied into [`Frame::fx_clusters`], while the
    /// arrivals, being copies of the static glyph, are in the dock's table.
    pub(crate) fn set_dock_fx(
        &mut self,
        fx: impl IntoIterator<Item = Fx>,
        table: &Clusters,
        heat: LinearRgba,
    ) {
        self.dock_fx_heat = heat.to_array();
        self.dock_ghosts.clear();
        self.fx_clusters.clear();
        self.dock_arrivals.clear();
        self.dock_shown.clear();
        self.dock_rules_shown.clear();
        self.dock_rules_hidden = false;
        self.dock_shown_active = false;
        self.dock_fx_written = true;
        let mut hidden = std::mem::take(&mut self.dock_hidden);
        hidden.clear();
        for fx in fx {
            let fx_cell = |glyph| FxCell {
                glyph,
                rule: None,
                t: fx.t,
                effect: fx.effect,
                seed: fx.seed,
            };
            match fx.kind {
                Kind::Ghost => {
                    if let Some(glyph) = self.dock_glyph(fx.cell) {
                        let cluster = copy_cluster(glyph.cluster, table, &mut self.fx_clusters);
                        // The glyph the cell was drawn as when it was born
                        // ([`GlyphFx::recall`]): without it a masked
                        // character would fade out as the open letter.
                        self.dock_ghosts.push(fx_cell(GlyphCell {
                            cluster,
                            glyph: fx.glyph,
                            ..glyph
                        }));
                    }
                }
                Kind::Arrival => {
                    // If it has no static glyph the arrival is not drawn (see
                    // [`Frame::suppress_dock`]; the content frame already
                    // finished it, this is the motion frame's defence).
                    let Some(index) = self.static_arrival(&fx) else {
                        continue;
                    };
                    hidden.push(index);
                    // **The glyph is the hidden static glyph itself**, not the
                    // cell from the moment it was written: the highlight can
                    // change afterwards (`zsh-syntax-highlighting` paints `l`
                    // red and `ls` green) and the effect would end in the old
                    // colour and jump to the new — the `t = 1` equality would
                    // break.
                    self.dock_arrivals.push(fx_cell(self.dock_glyphs[index]));
                }
            }
        }
        self.scene_arrivals(&mut hidden);
        if !hidden.is_empty() {
            hidden.sort_unstable();
            self.dock_shown.extend(
                self.dock_glyphs
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| hidden.binary_search(index).is_err())
                    .map(|(_, glyph)| *glyph),
            );
            self.dock_shown_active = true;
        }
        self.dock_hidden = hidden;
    }

    /// The dock's arrival scene for this frame and how far below its place the
    /// dock is drawn, in pixels; `None` clears it. Both frame paths call it
    /// **before** [`Frame::set_dock_fx`], which turns the scene's letters and
    /// › into effects.
    pub(crate) fn set_dock_scene(&mut self, scene: Option<Scene>, rise_px: f32) {
        self.dock_scene = scene;
        self.dock_rise_px = if scene.is_some() {
            rise_px.max(0.0)
        } else {
            0.0
        };
    }

    /// How far below its place the dock is drawn in this frame, pixels: the
    /// scene's climb. The plan moves the dock's whole viewport by it.
    pub(crate) fn dock_rise_px(&self) -> f32 {
        self.dock_rise_px
    }

    /// The tone the dock's wave line starts in (`bt_core::Theme::quiet_linear`,
    /// the context row's own); it moves to the line's colour as the line goes
    /// flat. Written with the scene, by both frame paths.
    pub(crate) fn set_dock_quiet(&mut self, quiet: LinearRgba) {
        self.dock_quiet = quiet.to_array();
    }

    /// The dock's top line as a wave, when the scene gives it one: the quad
    /// and the numbers `wave_fragment` draws it from. `band_y` is the top of
    /// the drawn band in window space, rise included — the line's centre is
    /// the middle of the row the dock's own line occupies.
    ///
    /// **Window space, not the band's**: the line leaves its row on both
    /// sides, and a viewport at the band's top would clip what rises above
    /// it. The quad reaches [`WAVE_REACH_PT`] past the row and a pixel or two
    /// more for the edge's softness.
    ///
    /// The scene gives lengths in points; the ring's front starts at the
    /// middle of the ›'s cell and the line's colour is the dock's own top
    /// line by the time it is flat — the one the dock draws when the scene
    /// ends ([`DockSurface::top_line`], one copy).
    pub(crate) fn dock_wave(&self, band_y: f32, width_px: f32) -> Option<WaveDraw> {
        let dock = self.dock?;
        let wave = self.dock_scene?.wave?;
        let scale = self.scale.max(1.0);
        let [qr, qg, qb, qa] = self.dock_quiet;
        let [er, eg, eb, ea] = dock.top_line();
        let tone = wave.tone.clamp(0.0, 1.0);
        // Exact at both ends: a flat line is the dock's own colour to the bit.
        let mix = |from: f32, to: f32| from * (1.0 - tone) + to * tone;
        let alpha = mix(qa, ea) * wave.alpha;
        if alpha <= 0.0 || width_px <= 0.0 {
            return None;
        }
        let reach = self.wave_reach_px();
        Some(WaveDraw {
            instance: Instance {
                pos: [0.0, band_y - reach],
                size: [width_px, reach * 2.0 + self.separator_px],
                rgba: [mix(qr, er), mix(qg, eg), mix(qb, eb), alpha],
            },
            core: [
                band_y + self.separator_px * 0.5,
                scale,
                0.0,
                self.separator_px,
            ],
            shape: self.dock_curve(),
        })
    }

    /// While the top line is a wave, the plate under it: `wave_fragment`'s
    /// fill mode from the curve down to where the ground's own quad starts
    /// ([`Frame::dock_ground`] lowers it by the wave's reach meanwhile), in
    /// the ground's colour at the plate's opacity
    /// ([`Frame::dock_plate_alpha`]). So the plate's top edge is the wave, and
    /// while the shell starts the rippling line has the input row's colour
    /// under it and nothing else of the dock yet. Window space, like the line
    /// it is drawn under.
    pub(crate) fn dock_wave_fill(&self, band_y: f32, width_px: f32) -> Option<WaveDraw> {
        let dock = self.dock?;
        if !self.dock_waves() || width_px <= 0.0 {
            return None;
        }
        let rgba = faded(dock.ground, self.dock_plate_alpha());
        if rgba[3] <= 0.0 {
            return None;
        }
        let reach = self.wave_reach_px();
        Some(WaveDraw {
            instance: Instance {
                pos: [0.0, band_y - reach],
                size: [width_px, reach * 2.0],
                rgba,
            },
            core: [band_y, self.scale.max(1.0), WAVE_FILL, 0.0],
            shape: self.dock_curve(),
        })
    }

    /// The shadow the dock casts on the content above its top edge, and the
    /// glow the edge's meaning casts into it: `wave_fragment`'s shadow mode in
    /// window space, along the curve the top line follows
    /// ([`Frame::dock_curve`]) — flat at rest, the wave while the scene
    /// ripples — falling off to nothing [`SHADOW_PT`] above it.
    ///
    /// **Drawn under the grid's text**: the plan puts them after the grid's
    /// grounds and before its glyphs, so the shadow lies on the content the
    /// plate stands above and the last line of output stays as crisp as the
    /// rest. Faded with the plate ([`Frame::dock_plate_alpha`]). The glow is
    /// as wide as an upload's filled share, the whole width otherwise.
    ///
    /// **None at all when the dock has no input row** (a remote session, a
    /// program's guide bar): the line being typed is then the grid's own, the
    /// last one, right above the edge — a shadow or a glow there lies on the
    /// cursor's line and pulls the eye to the edge instead of the text. The
    /// plate and its edge in the meaning's colour still tell the dock apart.
    /// The one exception is the glow of the first connection's row ([`Frame::set_dock_glow_alone`]):
    /// the row asks and waits there, and its light is how it says so.
    pub(crate) fn dock_shadows(&self, band_y: f32, width_px: f32) -> [Option<WaveDraw>; 2] {
        let Some(dock) = self
            .dock
            .filter(|dock| self.dock_rows >= 2 || dock.glow_alone)
        else {
            return [None, None];
        };
        // On a dock with no input row only the glow, and only where it is asked for: the
        // shadow there lies on the line being typed.
        let shadowed = self.dock_rows >= 2;
        let scale = self.scale.max(1.0);
        let reach = (SHADOW_PT * scale).round();
        // Room for the curve below the edge too, while it waves.
        let below = if self.dock_waves() {
            self.wave_reach_px()
        } else {
            0.0
        };
        let alpha = self.dock_plate_alpha();
        let curve = self.dock_curve();
        let draw = |rgba: [f32; 4], width: f32| {
            let rgba = faded(rgba, alpha);
            (rgba[3] > INVISIBLE && width > 0.0 && reach > 0.0).then_some(WaveDraw {
                instance: Instance {
                    pos: [0.0, band_y - reach - below],
                    size: [width, reach + below * 2.0],
                    rgba,
                },
                core: [band_y, scale, WAVE_SHADOW, reach],
                shape: curve,
            })
        };
        let glow_width = dock
            .progress
            .map_or(width_px, |p| (width_px * p.clamp(0.0, 1.0)).round());
        [
            draw(dock.shadow, width_px).filter(|_| shadowed),
            dock.glow.and_then(|glow| draw(glow, glow_width)),
        ]
    }

    /// Whether the scene gives the top line a wave this frame.
    fn dock_waves(&self) -> bool {
        self.dock_scene.and_then(|scene| scene.wave).is_some()
    }

    /// The top edge's curve as `wave_fragment` reads it — `(resting peak,
    /// phase, the ring's front x, the ring's peak)`, pixels but the phase:
    /// the scene's wave while it has one, flat (all zero) otherwise. One curve
    /// for the line, the plate's fill under it and the shadow above it. The
    /// ring's front starts at the middle of the ›'s cell, where the dock's one
    /// column-and-margin sum puts it.
    fn dock_curve(&self) -> [f32; 4] {
        let Some(wave) = self.dock_scene.and_then(|scene| scene.wave) else {
            return [0.0; 4];
        };
        let scale = self.scale.max(1.0);
        let origin = self.dock_pos(0, 0)[0] + self.cell_px.0 * 0.5;
        [
            wave.amp * scale,
            wave.phase,
            origin + wave.travel * scale,
            wave.kick * scale,
        ]
    }

    /// How far the wave may leave its row, pixels: [`WAVE_REACH_PT`] and a
    /// pixel or two more for the edge's softness.
    fn wave_reach_px(&self) -> f32 {
        (WAVE_REACH_PT * self.scale.max(1.0)).ceil() + 2.0
    }

    /// The plate's opacity this frame: the scene's fade-in, or — while its top
    /// line is a wave — the wave's own when that is further along, so the
    /// plate fills in under the rippling line while the shell starts. Without
    /// a scene it is whole.
    fn dock_plate_alpha(&self) -> f32 {
        self.dock_scene.map_or(1.0, |scene| {
            scene
                .wave
                .map_or(scene.band, |wave| scene.band.max(wave.alpha))
        })
    }

    /// The colours of the dust scene: the motes' and the accent, and the
    /// window's ground they are drawn over (written with the scene, like
    /// [`Frame::set_dock_quiet`]).
    pub(crate) fn set_dock_dust_tones(
        &mut self,
        text: LinearRgba,
        accent: LinearRgba,
        ground: LinearRgba,
    ) {
        self.dock_dust_tones = DustTones {
            text: text.to_array(),
            accent: accent.to_array(),
            text_luminance: text.luminance(),
            accent_luminance: accent.luminance(),
            ground_luminance: ground.luminance(),
        };
    }

    /// The dust scene's motes, pushed to `motes` as soft dots (`pos` the
    /// centre, `size` the diameter and blur, pixels) in window space. `band_y`
    /// is the top of the drawn band in window space — the motes live from
    /// `dust::ABOVE_PT` above it to the band's floor. Nothing when the scene
    /// has no dust.
    ///
    /// The scene gives points, the dock's top and how far each mote stands
    /// out; the pixels are made here, where the scale and the width are known,
    /// and the opacity, where the ground is ([`dust::opacity_over`]).
    pub(crate) fn dock_dust(&self, band_y: f32, width_px: f32, motes: &mut Vec<Instance>) {
        let Some(dust) = self.dock.and(self.dock_scene).and_then(|scene| scene.dust) else {
            return;
        };
        let scale = self.scale.max(1.0);
        let tones = self.dock_dust_tones;
        let zone = Zone::for_dock(width_px / scale, self.dock_band_px() / scale);
        motes.extend(
            dust.motes(zone)
                .map(|mote| {
                    let mix = |from: f32, to: f32| from * (1.0 - mote.tint) + to * mote.tint;
                    // Luminance is linear in linear light: the mix's is the
                    // mix of the two.
                    let ink = mix(tones.text_luminance, tones.accent_luminance);
                    Instance {
                        pos: [mote.x * scale, band_y + mote.y * scale],
                        size: [mote.size * scale, mote.blur * scale],
                        rgba: [
                            mix(tones.text[0], tones.accent[0]),
                            mix(tones.text[1], tones.accent[1]),
                            mix(tones.text[2], tones.accent[2]),
                            dust::opacity_over(mote.alpha, ink, tones.ground_luminance),
                        ],
                    }
                })
                .filter(|mote| mote.rgba[3] > INVISIBLE),
        );
    }

    /// The lit tip of the line the dust weaves: a ramp (returned) trailing the
    /// front, and the spark at the front (two soft dots pushed to `dots`).
    /// Window space, drawn over the dock's ground; nothing unless the scene
    /// has dust that has begun to land.
    pub(crate) fn dock_weld_tip(
        &self,
        band_y: f32,
        width_px: f32,
        dots: &mut Vec<Instance>,
    ) -> Option<WaveDraw> {
        self.dock?;
        let dust = self.dock_scene?.dust?;
        let hot = dust.hot();
        if hot <= INVISIBLE || width_px <= 0.0 {
            return None;
        }
        let scale = self.scale.max(1.0);
        let [ar, ag, ab, _] = self.dock_dust_tones.accent;
        let [tr, tg, tb, _] = self.dock_dust_tones.text;
        let front = (dust.front() * width_px).min(width_px);
        let length = (HOT_LENGTH_PT * scale).min(front);
        let row = band_y + self.separator_px * 0.5;
        // The core is the accent a little toward the text: a spark, not a
        // second halo.
        let core = |accent: f32, text: f32| accent * 0.65 + text * 0.35;
        dots.push(Instance {
            pos: [front, row],
            size: [SPARK_HALO_PT.0 * scale, SPARK_HALO_PT.1 * scale],
            rgba: [ar, ag, ab, 0.6 * hot],
        });
        dots.push(Instance {
            pos: [front, row],
            size: [SPARK_CORE_PT.0 * scale, SPARK_CORE_PT.1 * scale],
            rgba: [core(ar, tr), core(ag, tg), core(ab, tb), 0.95 * hot],
        });
        (length > 0.0).then_some(WaveDraw {
            instance: Instance {
                pos: [front - length, band_y],
                size: [length, self.separator_px],
                rgba: [ar, ag, ab, hot],
            },
            core: [front - length, 0.0, 1.0, front],
            shape: [0.0; 4],
        })
    }

    /// How many columns of context text the dock holds: one past the last
    /// letter's column. The scene sizes its typing by it.
    pub(crate) fn dock_letter_span(&self) -> u16 {
        self.dock_letters
            .iter()
            .map(|&(_, col)| col.saturating_add(1))
            .max()
            .unwrap_or(0)
    }

    /// Hides what the scene has not brought in yet and adds the pieces
    /// coming in as effects: the context row's letters and the ›.
    ///
    /// **Through the same lists as the typing effects**, not a path of its own:
    /// a hidden static glyph is left out of `dock_shown` and its effect is an
    /// arrival that equals the static glyph at `t = 1`, so the frame the scene
    /// finishes in has nothing to hand over. Letters whose time has come and
    /// gone are simply the static glyph; the scene itself is gone from the
    /// frame once it ends.
    fn scene_arrivals(&mut self, hidden: &mut Vec<usize>) {
        let Some(scene) = self.dock_scene else {
            return;
        };
        let letter_effect = scene.letter_entrance.fx_id();
        for &(index, col) in &self.dock_letters {
            let t = scene.letter(col);
            if t >= 1.0 {
                continue;
            }
            hidden.push(index);
            if t > 0.0 {
                self.dock_arrivals.push(FxCell {
                    glyph: self.dock_glyphs[index],
                    rule: None,
                    t,
                    effect: letter_effect,
                    seed: 0.0,
                });
            }
        }
        let Some(sigil) = self.dock_sigil.filter(|_| scene.mark < 1.0) else {
            return;
        };
        let rule = self.dock_rules[sigil];
        self.dock_rules_shown.extend(
            self.dock_rules
                .iter()
                .enumerate()
                .filter(|&(index, _)| index != sigil)
                .map(|(_, rule)| *rule),
        );
        self.dock_rules_hidden = true;
        if scene.mark > 0.0 {
            self.dock_arrivals.push(FxCell {
                // A rule has no character: the cell only carries where it is
                // and what colour, and `rule` says what to draw there.
                glyph: GlyphCell {
                    pos: rule.pos,
                    ch: ' ',
                    face: Face::Regular,
                    size: SizeClass::Normal,
                    rgba: rule.rgba,
                    wide: false,
                    cluster: None,
                    col: 0,
                    row: 0,
                    glyph: None,
                    continues: false,
                },
                rule: Some(rule.kind),
                t: scene.mark,
                effect: scene.entrance.fx_id(),
                seed: 0.0,
            });
        }
    }

    /// The dock's prompt mark: in the first row's first column, in the phase
    /// colour.
    ///
    /// A separate call, because the mark is **not a cell** — `bt-core` gives
    /// only its colour across the boundary (`bt_core::Dock::sigil`) and the
    /// shape is this layer's decision. Had it gone through as a character, the
    /// user's font's `>` would be drawn; but the mark is the terminal itself
    /// and is the **same** sprite as the grid's block mark
    /// ([`Frame::push_block`]).
    ///
    /// **Before [`Frame::set_dock_fx`] in a content frame**: the arrival scene
    /// hides this mark and draws it as an effect there, and it finds only a
    /// mark that has been pushed. A mark pushed after the effects would stay
    /// on screen through the whole wait.
    pub(crate) fn push_dock_sigil(&mut self, rgba: LinearRgba) {
        debug_assert!(
            !self.dock_fx_written,
            "the dock's › must be pushed before the effects are written"
        );
        self.dock_sigil = Some(self.dock_rules.len());
        self.dock_rules.push(RuleCell {
            pos: self.dock_pos(0, 0),
            kind: RuleKind::Chevron,
            rgba: rgba.to_array(),
        });
    }

    /// The dock's **layout** rows in this frame, context row included
    /// ([`Frame::dock_rows`]); called **before** the cells, because the cell's
    /// position depends on it.
    ///
    /// The presence of the context row comes from the row count: two or more →
    /// the last row is context, a single row → an input row without context.
    /// The production path is [`Frame::set_dock_input_rows`]; this state remains
    /// for the tests' one-row dock — compiled only in tests.
    #[cfg(test)]
    pub(crate) fn set_dock_rows(&mut self, rows: u16) {
        self.dock_rows = rows;
        self.dock_context = rows >= 2;
    }

    /// The frame path's layout: `input_rows` input rows
    /// (`bt_core::Cursor::band_rows`) and **always** a context row below.
    ///
    /// Zero input rows is legitimate (remote session): the
    /// layout is the context row alone, in the small face and with no row gap
    /// above it — there is no input row to separate.
    ///
    /// `None` is **no band**: zero layout rows and no context row, so the
    /// layout's height is zero and the mouse's input block has zero rows
    /// ([`Frame::dock_hit`]) — the surface stays open, a click falls to the
    /// grid.
    pub(crate) fn set_dock_input_rows(&mut self, input_rows: Option<u16>) {
        self.dock_rows = input_rows.map_or(0, |rows| rows.saturating_add(1));
        self.dock_context = input_rows.is_some();
    }

    /// The band's **drawn** height in this frame: the window's bottom and the
    /// excess over the PTY share, in rows (`crate::motion::Motion::band`,
    /// fractional).
    ///
    /// Both frame paths call it ([`Frame::dock_band`]); the band's top, which
    /// selects the caret's slot ([`Frame::dock_top_px`]), is written in the
    /// same call — had they been written separately the caret could look at
    /// one top of the surface and the band at another.
    ///
    /// The excess's pixels are **rounded to the device grid** (the rationale
    /// of `set_origin_rows`): the grid's origin subtracts the same rounded
    /// number too.
    /// The window's current PTY share (rows) the band's excess is added to —
    /// the same number `band_target` subtracted, so the band's drawn height is
    /// `band_px(input_rows)` whatever the share.
    pub(crate) fn set_dock_share(&mut self, rows: u16) {
        self.dock_share = Some(rows);
    }

    pub(crate) fn set_dock_band(&mut self, bottom_px: f32, extra_rows: f32) {
        debug_assert!(self.cell_px.1 > 0.0, "clear(metrics) was not called");
        self.dock_band = Some((extra_rows * self.cell_px.1).round());
        self.dock_bottom_px = bottom_px;
        self.dock_top_px = bottom_px - self.band_height();
    }

    /// Opens the dock surface for this frame: its ground, the colours of the
    /// top hairline and the theme's hairline, and the context row's tone.
    ///
    /// It is called **after** the cells and this is not an order preference but
    /// a necessity: the colours come back from `bt-core`'s dock call and that
    /// call produces them while pushing the cells into the sink. `Frame`
    /// therefore keeps the surface independent of the cells — while the lists
    /// are full `dock` can still be `None` and in that state nothing is drawn,
    /// so a "half-opened dock" cannot be represented.
    pub(crate) fn open_dock(
        &mut self,
        ground: LinearRgba,
        edge: LinearRgba,
        separator: LinearRgba,
        band: LinearRgba,
    ) {
        self.dock = Some(DockSurface {
            ground: ground.to_array(),
            edge: edge.to_array(),
            separator: separator.to_array(),
            band: band.to_array(),
            progress: None,
            track: separator.to_array(),
            buttons: [None; 2],
            shadow: [0.0; 4],
            glow: None,
            glow_alone: false,
        });
    }

    /// The shadow the dock casts on the content above it and, while its top
    /// edge says something (a host, a program, an upload), the glow of that
    /// colour (`bt_core::Dock::{shadow, glow}`), each at its strength at the
    /// edge. After [`Frame::open_dock`], which clears both every frame; a
    /// no-op if the dock is not open.
    pub(crate) fn set_dock_depth(
        &mut self,
        shadow: LinearRgba,
        shadow_strength: f32,
        glow: Option<LinearRgba>,
        glow_strength: f32,
    ) {
        if let Some(dock) = &mut self.dock {
            dock.shadow = with_alpha(shadow, shadow_strength);
            dock.glow = glow.map(|glow| with_alpha(glow, glow_strength));
        }
    }

    /// Lets the glow show on a dock with no input row (`bt_core::Dock::glow_alone`): after
    /// [`Frame::open_dock`]; a no-op if the dock is not open.
    pub(crate) fn set_dock_glow_alone(&mut self, alone: bool) {
        if let Some(dock) = &mut self.dock {
            dock.glow_alone = alone;
        }
    }

    /// The upload row's buttons (`bt_core::Dock::buttons`): after
    /// [`Frame::open_dock`]; a no-op if the dock is not open.
    pub(crate) fn set_dock_buttons(&mut self, buttons: [Option<DockButton>; 2]) {
        if let Some(dock) = &mut self.dock {
            dock.buttons = buttons;
        }
    }

    /// Says where the context row's trailing zone starts and what the
    /// strip's leftover moves it by, and moves the context row's entries that
    /// are already in.
    ///
    /// It comes **after** the cells for the same reason [`Frame::open_dock`]
    /// does: the start is the plan `bt-core`'s dock call places the cells by
    /// ([`bt_core::Dock::trailing`]), and that call is the one pushing them —
    /// a second plan here would be the second copy of the row's layout. The
    /// entries are therefore pushed where the small grid puts them and
    /// positioned again from their columns, through [`Frame::dock_pos`]: the
    /// same function that placed them, so a later reader (the arrival's
    /// letters, the effects' static match, the buttons' fills) lands on the
    /// same pixel. Call it before any of them.
    ///
    /// `offset_px` is the strip's ([`ContextStrip::offset_px`]); no zone or no
    /// leftover leaves the row where it is, and costs nothing.
    pub(crate) fn set_context_trailing(&mut self, trailing: Option<u16>, offset_px: u16) {
        self.context_trailing = ContextTrailing::new(trailing, offset_px);
        if self.context_trailing.is_none() {
            return;
        }
        let row = self.dock_rows.saturating_sub(1);
        // Taken and put back: positioning borrows the whole frame.
        let letters = std::mem::take(&mut self.dock_letters);
        for &(index, col) in &letters {
            let pos = self.dock_pos(col, row);
            self.dock_glyphs[index].pos = pos;
        }
        self.dock_letters = letters;
        let marks = std::mem::take(&mut self.context_marks);
        for mark in &marks {
            let pos = self.dock_pos(mark.col, row);
            match mark.list {
                ContextList::Bg => self.dock_bg[mark.index].pos = pos,
                ContextList::Rules => self.dock_rules[mark.index].pos = pos,
            }
        }
        self.context_marks = marks;
    }

    /// The upload buttons' draws: per button **fill, then border** — both
    /// from `caret_fragment` (the rounded rectangle's SDF and edge band are
    /// already there; no new pipeline or shader). The quad is dock-local and
    /// the core is in window space (lower by `origin_y`): the fragment
    /// compares it with `[[position]]` ([`Frame::dock_caret`]'s same
    /// translation in the opposite direction).
    ///
    /// The rectangle is the context row's cell band: horizontally the
    /// button's column span ([`Frame::dock_pos`], the small class's step),
    /// vertically the row's height. **Exactly the click area** — the mouse
    /// reads the same column span from `bt_core::transfer_button_at`. The
    /// edges are rounded to the device pixel: the border is hairline
    /// thickness and an edge that does not land would spread over two pixels
    /// and fade.
    ///
    /// The radius is the selection's ([`Frame::selection_radius`]), the
    /// thickness the font's own rule metric — no second number was made up.
    pub(crate) fn dock_button_draws(
        &self,
        origin_y: f32,
    ) -> impl Iterator<Item = RoundedDraw> + '_ {
        let buttons = self.dock.map_or([None; 2], |dock| dock.buttons);
        let row = self.dock_rows.saturating_sub(1);
        let radius = self.selection_radius();
        let stroke = self.rule_px.max(1.0);
        buttons.into_iter().flatten().flat_map(move |button| {
            let [x0, y0] = self.dock_pos(button.start, row);
            let [x1, _] = self.dock_pos(button.end, row);
            let (x0, x1) = (x0.round(), x1.round());
            let (y0, y1) = (y0.round(), (y0 + self.cell_px.1).round());
            let (fill, edge) = button_alpha(button.state);
            let instance = |alpha: f32| Instance {
                pos: [x0, y0],
                size: [x1 - x0, y1 - y0],
                rgba: with_alpha(button.color, alpha),
            };
            let core = [x0, y0 + origin_y, x1, y1 + origin_y];
            [
                RoundedDraw {
                    instance: instance(fill),
                    core,
                    shape: [radius, 0.0, 0.0, 0.0],
                },
                RoundedDraw {
                    instance: instance(edge),
                    core,
                    shape: [radius, stroke, 0.0, 0.0],
                },
            ]
        })
    }

    /// The scroll bar for this frame, as `look` paints it
    /// ([`crate::scrollbar::Scrollbar::look`]): the thumb is `layout`'s
    /// rectangle at the look's width, in the theme's foreground at the
    /// thumb's opacity times the bar's visibility; a widened bar adds its
    /// track and the track's hairline under it, in proportion to the width.
    /// Nothing when the layout has no bar or the look is fully transparent —
    /// a hidden bar costs not one op.
    ///
    /// The thumb is a pill: `caret_fragment`'s rounded rectangle with the
    /// radius half its width, so the ends are round and the edges
    /// anti-aliased (the dock buttons' precedent — no new pipeline). The quad
    /// and the core are the same rectangle, because the bar is drawn in a
    /// viewport at the window's origin ([`crate::Renderer`]'s plan). The
    /// track and hairline are square quads (`cell_bg`, the dock ground's
    /// road), side by side so each reads at its own opacity.
    ///
    /// **The marks** (`bt_core::TrackMarks`: the list and its two colours,
    /// a match's and the current match's) go over the thumb, opaque but for
    /// the bar's visibility: in the thin form in the thumb's own column, in
    /// the wide form in the strip's search lane, moving between the two with
    /// the width. They are the last content frame's — a motion frame redraws
    /// them from the same list as the bar fades — and a hidden bar has none.
    ///
    /// **The command blocks' marks** (`bt_core::TrackMarks::blocks` and its
    /// three colours) only in the wide form, in its block lane, appearing
    /// with the width like the track; each colour is one list, drawn in the
    /// order given, so an error's mark lies over its neighbours'.
    // The bar's look, its two lanes and their colours: gathering them in a
    // struct would create a type only for this call (`Session::frame`'s
    // precedent), and `bt-gpu`'s tests cannot build `bt_core::TrackMarks`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_scrollbar(
        &mut self,
        layout: ScrollbarLayout,
        look: Look,
        foreground: LinearRgba,
        marks: &[TrackMark],
        mark_colors: [LinearRgba; 2],
        blocks: &[TrackBlock],
        block_colors: [LinearRgba; 3],
    ) {
        let shown = layout.drawable() && look.alpha > 0.0;
        let mark = |[x0, y0, x1, y1]: [f32; 4]| Instance {
            pos: [x0, y0],
            size: [x1 - x0, y1 - y0],
            rgba: [1.0; 4],
        };
        let [matched, current] = &mut self.scrollbar_marks;
        matched.clear();
        current.clear();
        if shown {
            for each in marks {
                let instance = mark(layout.search_mark(each.position, look.wide));
                if each.current {
                    current.push(instance);
                } else {
                    matched.push(instance);
                }
            }
        }
        self.scrollbar_mark_rgba = mark_colors.map(|color| with_alpha(color, look.alpha));
        self.scrollbar_blocks.iter_mut().for_each(Vec::clear);
        if shown && look.wide > 0.0 {
            for block in blocks {
                if let Some(list) = self.scrollbar_blocks.get_mut(block.color) {
                    list.push(mark(layout.block_mark(block.position)));
                }
            }
        }
        self.scrollbar_block_rgba =
            block_colors.map(|color| with_alpha(color, look.alpha * look.wide));
        self.scrollbar_mark_radius = layout.mark_radius();
        self.scrollbar = shown.then(|| {
            let core = layout.thumb(look.wide);
            let [x0, y0, x1, y1] = core;
            RoundedDraw {
                instance: Instance {
                    pos: [x0, y0],
                    size: [x1 - x0, y1 - y0],
                    rgba: with_alpha(foreground, look.thumb * look.alpha),
                },
                core,
                shape: [(x1 - x0) * 0.5, 0.0, 0.0, 0.0],
            }
        });
        self.scrollbar_track = (shown && look.wide > 0.0).then(|| {
            let quad = |[x0, y0, x1, y1]: [f32; 4], alpha: f32| Instance {
                pos: [x0, y0],
                size: [x1 - x0, y1 - y0],
                rgba: with_alpha(foreground, alpha * look.wide * look.alpha),
            };
            let [track, hairline] = layout.track_parts();
            [quad(track, TRACK_ALPHA), quad(hairline, HAIRLINE_ALPHA)]
        });
    }

    /// This frame's scroll bar thumb; `None` → no bar.
    pub(crate) fn scrollbar(&self) -> Option<RoundedDraw> {
        self.scrollbar
    }

    /// This frame's scroll bar track and hairline, drawn under the thumb;
    /// empty → a thin bar, or none.
    pub(crate) fn scrollbar_track(&self) -> &[Instance] {
        self.scrollbar_track
            .as_ref()
            .map_or(&[], |parts| parts.as_slice())
    }

    /// This frame's marks over the thumb, in draw order — the matches', then
    /// the current match's — each with its colour; empty lists when there
    /// is no bar or nothing to mark.
    pub(crate) fn scrollbar_marks(&self) -> [(&[Instance], [f32; 4]); 2] {
        let [matched, current] = &self.scrollbar_marks;
        let [matched_rgba, current_rgba] = self.scrollbar_mark_rgba;
        [(matched, matched_rgba), (current, current_rgba)]
    }

    /// This frame's block marks in the wide form's lane, in draw order, each
    /// list with its colour; empty lists when the bar is thin, hidden or has
    /// nothing to mark.
    pub(crate) fn scrollbar_block_marks(&self) -> [(&[Instance], [f32; 4]); 3] {
        let [success, running, error] = &self.scrollbar_blocks;
        let [a, b, c] = self.scrollbar_block_rgba;
        [(success, a), (running, b), (error, c)]
    }

    /// The marks' corner radius, pixels.
    pub(crate) fn scrollbar_mark_radius(&self) -> f32 {
        self.scrollbar_mark_radius
    }

    /// The top of the dock's **drawn** band in window space — the floor of
    /// everything drawn above the dock; the window's bottom without a dock.
    /// The dock's ground viewport reads it ([`crate::Renderer`]'s plan).
    pub(crate) fn band_top_px(&self, height_px: f32) -> f32 {
        band_top(height_px, self.dock_band_px())
    }

    /// Turns the top hairline into a **progress bar** for this frame
    /// (`bt_core::Dock::progress`, in ten-thousandths): the filled
    /// part in `edge`'s colour, the rest in `track`'s (`bt_core::Dock::track`).
    /// After [`Frame::open_dock`]; opening resets it to `None`
    /// every frame, so the bar exists only in the frame it is told. A no-op if
    /// the dock is not open.
    pub(crate) fn set_dock_progress(&mut self, progress: Option<u16>, track: LinearRgba) {
        if let Some(dock) = &mut self.dock {
            dock.progress = progress.map(|p| f32::from(p.min(10_000)) / 10_000.0);
            dock.track = track.to_array();
        }
    }

    /// This frame's dock surface; `None` → no dock, the second viewport is not set up.
    pub(crate) fn dock(&self) -> Option<DockSurface> {
        self.dock
    }

    /// The height of the dock's **layout**, in pixels: the number that gives
    /// the origin of the cells' viewport and the caret's shift. Zero if there
    /// is no dock.
    ///
    /// The band's drawn height ([`Frame::dock_band_px`]) diverges from this
    /// during the animation; since the cells are bottom-anchored (the context
    /// row is at the bottom) the divergence moves only the place of the ground
    /// and the top hairline.
    pub(crate) fn dock_layout_px(&self) -> f32 {
        if self.dock.is_none() {
            return 0.0;
        }
        dock_height(self.dock_rows, self.cell_px.1, self.gutter_px)
    }

    /// The band's **drawn** height in this frame, in pixels: the number that
    /// gives the viewport of the ground and the top hairline. Zero if there is
    /// no dock; if the band was not told, the layout's height.
    pub(crate) fn dock_band_px(&self) -> f32 {
        if self.dock.is_none() {
            return 0.0;
        }
        self.band_height()
    }

    /// The dock-independent body of [`Frame::dock_band_px`]: if the band was
    /// told, the PTY share plus the excess, otherwise the layout's height.
    /// The excess is the clamped one ([`Frame::band_excess`]), so the height
    /// never goes below zero.
    fn band_height(&self) -> f32 {
        match self.band_excess() {
            Some(extra) => {
                dock_height(
                    self.dock_share.unwrap_or(DOCK_ROWS),
                    self.cell_px.1,
                    self.gutter_px,
                ) + extra
            }
            None => dock_height(self.dock_rows, self.cell_px.1, self.gutter_px),
        }
    }

    /// The mouse mapping's dock geometry: the top of the input block (in
    /// pixels in window space, from the top) and the number of input rows.
    /// `None` if there is no dock or this frame did not tell the window's
    /// bottom.
    ///
    /// If there is no input row (remote session) the row count is
    /// **zero**, not `None`: `None` goes, on the mouse side, to the one-row
    /// fallback of "no frame yet" and a phantom input block would be born on
    /// the context row. With no band at all, the same zero — a click on the
    /// lowered grid's bottom row is the grid's, not a phantom dock row's.
    ///
    /// **From the layout**, not from the drawn band: the text is
    /// bottom-anchored and stays in place throughout the animation, so the
    /// letter that is clicked is the layout's letter.
    pub(crate) fn dock_hit(&self) -> Option<(f32, u16)> {
        Some((
            self.dock_plate_px()? + self.dock_pad(),
            self.dock_rows - u16::from(self.dock_context),
        ))
    }

    /// The top of the dock's plate, in the space and by the layout of
    /// [`Frame::dock_hit`]: its line, over the room above the input block.
    pub(crate) fn dock_plate_px(&self) -> Option<f32> {
        self.dock_band?;
        self.dock?;
        Some(self.dock_bottom_px - self.dock_layout_px())
    }

    /// Whether this row is the context row: the layout's **last** row, in a
    /// dock of two or more rows. The single decision point for the point-size
    /// class, the column step and the row gap — had they looked at separate
    /// thresholds the letter would be in one measure and its step in another.
    ///
    /// It looks at the row number and no flag crosses the boundary: "which row
    /// is small" is the drawing's decision, `bt-core` gives the cell (placing
    /// the context row under the input block, at row `input_rows`), and this
    /// layer chooses the point-size class.
    fn is_context_row(&self, row: u16) -> bool {
        self.dock_context && row.saturating_add(1) == self.dock_rows
    }

    /// The dock contents' dock-local vertical shift: the **breathing room**.
    ///
    /// The hairline stays at the top of the viewport (y = 0) and the margin
    /// starts **below** it; putting the margin above would push the line into
    /// the grid.
    fn dock_pad(&self) -> f32 {
        self.gutter_px
    }

    /// The dock's ground, its top hairline (with the upload's fill on it) and
    /// the context row's tone, **at the given width**.
    ///
    /// The width is an argument, because `Frame` does not know the width of
    /// the touch and must not: the lists are born from the cell grid, whereas
    /// the surface must cover the **whole** window. Keeping the arithmetic
    /// here prevents the rectangle from being built by hand in `renderer.rs` —
    /// built there it would be a second writer of the `Instance` layout.
    ///
    /// The ground is **opaque** and full width: during the slide the grid's
    /// overflowing bottom row falls onto the dock (the overflow written by
    /// `LinkDelegate::set_origin`) and this rectangle is the only thing that
    /// covers it.
    ///
    /// **In the band's space**: all of them are drawn from the drawn
    /// band's viewport (`Renderer::encode_dock`, `height − band`), so the
    /// ground and the top hairline rise and fall with the animation; the
    /// tone is **bottom-anchored** — it starts in the middle of the gap above
    /// the context row and its place comes from the difference between the
    /// band's height and the layout's.
    pub(crate) fn dock_ground(&self, width_px: f32) -> [Instance; 4] {
        let dock = self.dock.unwrap_or(DockSurface {
            ground: [0.0; 4],
            edge: [0.0; 4],
            separator: [0.0; 4],
            band: [0.0; 4],
            progress: None,
            track: [0.0; 4],
            buttons: [None; 2],
            shadow: [0.0; 4],
            glow: None,
            glow_alone: false,
        });
        // **The arrival scene shapes the surface here and nowhere else**: the
        // ground, the line and the tone fade in together and the line and the
        // tone are drawn from the left. Without a scene both factors are the
        // identity, bit for bit (`drawn`, `faded`).
        let (band_alpha, lines) = self
            .dock_scene
            .map_or((1.0, [1.0; 2]), |scene| (scene.band, scene.lines));
        // **While the top line is a wave the plate's top is the wave**: the
        // ground starts the wave's reach lower and the wave's fill
        // ([`Frame::dock_wave_fill`]) covers the rest up to the curve, at the
        // plate's opacity — which is there while the shell starts, before
        // the rest of the dock.
        let (plate_top, plate_alpha) = if self.dock_waves() {
            (self.wave_reach_px(), self.dock_plate_alpha())
        } else {
            (0.0, band_alpha)
        };
        let width = |share: f32, px: f32| drawn(px, share);
        // While progress is present the line's ground is the empty track and
        // the filled part on top is in the edge's colour; when absent the
        // ground is the edge itself and the fill has zero width (the array's
        // length is fixed, so the caller does not branch).
        let edge_base = dock.top_line();
        let fill = dock.progress.map_or(0.0, |p| width_px * p.clamp(0.0, 1.0));
        let band = self.dock_band_px();
        let rows = if self.dock.is_some() {
            self.dock_rows
        } else {
            0
        };
        // Where the tone starts: the middle of the gap between the rows
        // ([`Frame::dock_band_top_y`], bottom-anchored like the layout); with
        // no input row to part from (a remote session, a program's guide bar)
        // nowhere — the plate itself is the row's ground. Never above the top
        // hairline: the tone is drawn last and is opaque, and during the slide
        // the drawn band is shorter than the layout, so the edge would
        // otherwise climb over the line.
        let band_top = if rows < 2 {
            band
        } else {
            (band - self.dock_layout_px() + self.dock_band_top_y(rows)).max(self.separator_px)
        };
        [
            Instance {
                // The ground covers the whole surface **margins included**: a
                // rectangle short by the margin would, during the slide, show
                // the overflowing grid row exactly where the breathing room is.
                pos: [0.0, plate_top],
                size: [width_px, (band - plate_top).max(0.0)],
                rgba: faded(dock.ground, plate_alpha),
            },
            // The separator is **above** the ground and in the dock's topmost
            // pixel: that is the boundary between the grid and the dock. Its
            // colour is from its own field: in a remote session the surface's
            // edge says the distance, it is not a divider.
            Instance {
                pos: [0.0, 0.0],
                size: [width(lines[0], width_px), self.separator_px],
                rgba: faded(edge_base, band_alpha),
            },
            // While an upload runs, the part of the line that
            // fills from the left: by the bytes of the whole queue, in the
            // host's colour. It is rounded (the hairline's rationale: an edge
            // that does not land on the device grid would fade).
            Instance {
                pos: [0.0, 0.0],
                size: [width(lines[0], fill.round()), self.separator_px],
                rgba: faded(dock.edge, band_alpha),
            },
            // **The context row's tone**, in place of the line that used to
            // part the rows: the ground a step toward the foreground, from
            // the middle of the gap above the row down to the surface's
            // bottom edge, so the rows read as two surfaces without a line.
            // The middle of the gap, not the row's own top: placed at an edge
            // it would stick to one row and look as if it belonged to it; in
            // the middle both rows are equidistant from it.
            //
            // It is the **last** instance and drawn over the ground only: the
            // top hairline stays clear of it, and with no input row to part
            // from (`rows < 2`) it has no height. Its width opens with the
            // scene's second share, the way the line it replaces did.
            Instance {
                pos: [0.0, band_top],
                size: [width(lines[1], width_px), (band - band_top).max(0.0)],
                rgba: faded(dock.band, band_alpha),
            },
        ]
    }

    /// The **top** edge of the context row's tone, in pixels in the layout's
    /// space.
    ///
    /// The rows' layout is in [`Frame::dock_pos`]: the input rows are adjacent
    /// at `pad + r·cell_h`, the context row is below the gap — i.e. the gap is
    /// between `pad + (rows − 1)·cell_h` and its `gap` excess. The edge sits
    /// in the middle of that interval, so both rows are equally far from it.
    fn dock_band_top_y(&self, rows: u16) -> f32 {
        if rows < 2 {
            return 0.0;
        }
        let pad = self.dock_pad();
        let gap = dock_row_gap(pad);
        // Rounded: an edge that does not land on the device grid would
        // spread over two pixels and fade. The gap is `2·pad` rounded, an
        // even whole number of pixels, so its middle is whole at every scale;
        // the rounding only guards a fractional cell.
        (pad + f32::from(rows - 1) * self.cell_px.1 + gap * 0.5).round()
    }

    pub(crate) fn dock_bg(&self) -> &[Instance] {
        &self.dock_bg
    }

    /// The dock's glyphs to draw: if an arrival is in flight, the list with
    /// their static glyph removed ([`Frame::set_dock_fx`]).
    pub(crate) fn dock_glyphs(&self) -> &[GlyphCell] {
        if self.dock_shown_active {
            &self.dock_shown
        } else {
            &self.dock_glyphs
        }
    }

    /// The ghosts of deleted glyphs; drawn **before** the dock's glyphs.
    pub(crate) fn dock_ghosts(&self) -> &[FxCell] {
        &self.dock_ghosts
    }

    /// The arriving glyphs; drawn **after** the dock's glyphs.
    pub(crate) fn dock_arrivals(&self) -> &[FxCell] {
        &self.dock_arrivals
    }

    /// The `heat` effect's hot colour ([`Frame::set_dock_fx`]).
    pub(crate) fn dock_fx_heat(&self) -> &[f32; 4] {
        &self.dock_fx_heat
    }

    /// The dock's rules to draw: without the › while the arrival scene draws it
    /// as an effect ([`Frame::set_dock_scene`]).
    pub(crate) fn dock_rules(&self) -> &[RuleCell] {
        if self.dock_rules_hidden {
            &self.dock_rules_shown
        } else {
            &self.dock_rules
        }
    }

    /// The caret's grid slot; `None` → the caret is not on the grid in this frame.
    pub(crate) fn grid_caret(&self) -> Option<Instance> {
        self.grid_caret.map(|caret| {
            let mut instance =
                caret.instance(self.cell_px, self.caret_shape, self.rule_px, self.glow_px());
            // **It gives the offset back** and this is not an asymmetry: this
            // slot goes through the grid's viewport, which applies
            // `+ origin_px`. The rectangle, however, is compared with the
            // fragment's `[[position]]`, and that coordinate is **after** the
            // transform, i.e. window space — there is no subtraction there. The
            // dock slot's twin does the same job with `origin_y`
            // ([`Frame::dock_caret`]).
            //
            // If the subtraction is forgotten the caret is drawn lower by the
            // offset; if the addition is forgotten (the offset put into the
            // rectangle) the colour of the letter under it falls on another
            // row — a ground-coloured letter, i.e. an invisible cell. It is
            // done at read time, because `origin_px` can still change between
            // `push_caret` and the encode (`set_origin_rows` is called after
            // the sink).
            instance.pos[1] -= self.origin_px();
            instance
        })
    }

    /// The caret's dock slot, in **dock-local** coordinates; `None` → the
    /// caret is not in the dock band in this frame.
    ///
    /// The instance is born in window space ([`Frame::push_caret`]) and the
    /// dock viewport starts `origin_y` lower: we give the difference back
    /// here. `Frame` doing the translation is the same discipline as
    /// `dock_ground` taking the width as an argument — so that no second writer
    /// of the `Instance` layout is born.
    pub(crate) fn dock_caret(&self, origin_y: f32) -> Option<Instance> {
        self.dock_caret.map(|caret| {
            let mut instance =
                caret.instance(self.cell_px, self.caret_shape, self.rule_px, self.glow_px());
            instance.pos[1] -= origin_y;
            instance
        })
    }

    /// Writes the dock band's top directly — **a shortcut for the tests**.
    /// In production the top is written in the same call as the band's height
    /// ([`Frame::set_dock_band`]) and the two cannot diverge.
    #[cfg(test)]
    pub(crate) fn set_dock_top(&mut self, top_px: f32) {
        self.dock_top_px = top_px;
    }

    /// The height of the fill **channel** in this frame, in rows: the band's
    /// (`bt_core::Cursor::fill`) plus the fraction's top row
    /// (`bt_core::Cursor::top_row`), i.e. `top_row + fill`.
    ///
    /// The top row is not a separate surface but the channel's topmost row:
    /// fill-local `0`, with the band's rows below it. The band's origin
    /// ([`Frame::fill_origin_px`]) is derived from the length, so the top row
    /// slides together with the band and the grid and no second arithmetic is
    /// born.
    ///
    /// It is called **before** the cells and that is the opposite order from
    /// the dock's: the dock's colours come back from the call that pushes the
    /// cells ([`Frame::open_dock`]), whereas the band's length is ready on
    /// `frame()`'s return and [`Frame::push_fill`]'s guard reads it. In the
    /// reverse order the guard would look at its own zero every frame.
    pub(crate) fn set_fill_rows(&mut self, rows: u16) {
        self.fill_rows = rows;
    }

    /// The height of the fill channel, in rows (top row included); zero → no
    /// channel.
    pub(crate) fn fill_rows(&self) -> u16 {
        self.fill_rows
    }

    /// The cell of a row being filled; [`Frame::push`]'s twin but in a
    /// **fill-local** row and without entering the counters.
    ///
    /// **The geometry is the grid's own** ([`Frame::pos`]), not a separate
    /// surface with a margin of its own like the dock's: the rows being filled
    /// are the grid's rows, only standing **above** the offset. Had a separate
    /// arithmetic been written the band's and the content's columns could
    /// diverge.
    ///
    /// **The position is not baked at push time** and could not be: a
    /// motion frame keeps the lists and rewrites only `origin_px`
    /// (`LinkDelegate::set_origin`), so a baked position would go stale in
    /// every frame of the slide — the fill would freeze in place while the grid
    /// glides. What carries the band onto the screen is the third
    /// `setViewport` ([`Frame::fill_origin_px`]) and it reads the origin **at
    /// encode time**.
    pub(crate) fn push_fill(&mut self, cell: Cell) {
        // The row is fill-local (`0..fill`): the boundary says "which rows",
        // it does not say "where". The band's length must be written before
        // this call, otherwise a cell that will not reach the screen would
        // silently enter the list.
        debug_assert!(
            cell.row < self.fill_rows,
            "fill row is outside the band: {} / {}",
            cell.row,
            self.fill_rows
        );
        let pos = self.pos(cell.col, cell.row);
        if let Some(bg) = cell.bg {
            self.fill_bg.push(Instance {
                pos,
                size: [self.cell_px.0, self.cell_px.1],
                rgba: bg.to_array(),
            });
        }
        if let Some(ch) = cell.ch {
            self.fill_glyphs.push(GlyphCell {
                pos,
                ch,
                face: face(cell.bold, cell.italic),
                // The grid's measure: the band is the grid's history, not a
                // separate class like the dock's context row.
                size: SizeClass::Normal,
                rgba: cell.fg.to_array(),
                wide: cell.wide,
                cluster: cell.cluster,
                col: cell.col,
                row: cell.row,
                glyph: None,
                continues: cell.continues,
            });
        }
        if let Some(kind) = rule_kind(cell.underline) {
            self.fill_rules.push(RuleCell {
                pos,
                kind,
                rgba: cell.underline_color.unwrap_or(cell.fg).to_array(),
            });
        }
        if cell.strikeout {
            self.fill_rules.push(RuleCell {
                pos,
                kind: RuleKind::Strike,
                rgba: cell.fg.to_array(),
            });
        }
    }

    pub(crate) fn fill_bg(&self) -> &[Instance] {
        &self.fill_bg
    }

    pub(crate) fn fill_glyphs(&self) -> &[GlyphCell] {
        &self.fill_glyphs
    }

    pub(crate) fn fill_rules(&self) -> &[RuleCell] {
        &self.fill_rules
    }

    /// The fill band's viewport origin, in pixels: `origin_px − fill_px`.
    ///
    /// **The formula's only copy**, and it stays in `Frame` because both its
    /// terms live here (`origin_px` and the band's row count × cell height);
    /// had it been built in `renderer.rs` it would have been a second reader
    /// of the cell size — the same discipline as [`Frame::dock_ground`]
    /// keeping its arithmetic inside.
    ///
    /// **Negative is legitimate** and happens in production: when `origin_px`
    /// is smaller than the band's height the band's oldest rows overflow the
    /// top of the window and Metal clips them. Measured (Apple M1
    /// Pro / macOS 26.4.1, API validation layer on); the witness is
    /// `Renderer::tests::a_negative_viewport_origin_draws_and_clips_from_the_top`.
    ///
    /// **At read time**, not at push time: between the two `set_origin_rows`
    /// runs once more (motion frame) and the band must slide **together with**
    /// it.
    pub(crate) fn fill_origin_px(&self) -> f32 {
        self.origin_px() - f32::from(self.fill_rows) * self.cell_px.1
    }

    /// The halo's margin, in pixels — derived from the left margin
    /// ([`CARET_GLOW_RATIO`]), not a second design constant.
    ///
    /// The same inner indent is used for the third time: the left margin, the
    /// dock's breathing room and now the halo — all three from a **single
    /// source**, and when the point size grows all three grow. The halo is not
    /// the whole of that source but [`CARET_GLOW_RATIO`] of it; when it was
    /// the whole, the result was neon, not a shadow.
    fn glow_px(&self) -> f32 {
        self.gutter_px * CARET_GLOW_RATIO * self.caret_style.glow as f32
    }

    /// The caret fragment's **painted** core (x0, y0, x1, y1), window space;
    /// the fragment compares it with `[[position]]`.
    pub(crate) fn caret_core(&self) -> [f32; 4] {
        self.caret_core
    }

    /// The caret fragment's shape uniform: radius, edge, halo margin, halo
    /// alpha — all in pixels, the last 0..1.
    ///
    /// **A bare `[f32; 4]`, not a struct**: in Rust `[f32; 4]` is
    /// 4-aligned, in MSL `float4` is 16-aligned, and when the two meet inside
    /// a struct the stride silently diverges. As a lone argument both are 16
    /// bytes at offset 0, so the trap is never born.
    ///
    /// **The edge is zero on a solid caret and `rule_px` on a hollow one**:
    /// zero tells the shader "fill". Hollowing comes from focus
    /// ([`Frame::push_caret`]) and applies only to the block.
    pub(crate) fn caret_sdf(&self) -> [f32; 4] {
        #[cfg(test)]
        if let Some(shape) = self.caret_sdf_override {
            return shape;
        }
        [
            caret_radius_px(self.cell_px, self.caret_style.radius_ratio as f32),
            // The edge only on a hollow caret; on a solid caret 0 = fill. The
            // thickness is again from the font's own metric (`rule_px`), no
            // second design constant.
            //
            // **The floor is the same as `caret_painted_rect`'s**
            // (`rule.max(1.0)`) and required: `CellMetrics::new` accepts a zero
            // rule, while a zero edge tells the shader "solid". In that case,
            // with the inversion long gone, the caret would be drawn **opaque**
            // and the letter under it would stay in its own colour — the very
            // combination that cannot be read. The two halves
            // of the decision must see the same floor.
            if self.caret_hollow {
                self.rule_px.max(1.0)
            } else {
                0.0
            },
            self.glow_px(),
            CARET_GLOW_ALPHA * self.caret_style.glow as f32,
        ]
    }

    pub(crate) fn bg_count(&self) -> usize {
        self.bg_count
    }

    /// This frame's caret uniform; a degenerate rectangle for an invisible caret.
    pub(crate) fn cursor_block(&self) -> &CursorBlock {
        &self.cursor
    }

    /// The number of glyphs to draw in this frame; `make smoke`'s `glyphs=G`
    /// token. Like `bg_count` a **CPU** counter: it does not prove the atlas
    /// actually rasterized those glyphs, the offscreen test does that.
    pub(crate) fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    /// The number of rule lines to draw in this frame; `make smoke`'s
    /// `rules=R` token.
    ///
    /// **This is the token's boundary's only owner** — the three readers
    /// (`app.rs`'s smoke gate, `Renderer::last_rule_count`, the offscreen
    /// tests) point here; with four copies, when the guard was renamed three
    /// would silently go stale. The boundary has two floors: (1) like
    /// `bg_count` and `glyph_count` a **CPU** counter, it does not prove the
    /// GPU painted those lines; (2) it **cannot see the style distinction** —
    /// code that draws all five varieties as plain lines prints the same R.
    /// The first is closed by `rule_band_is_not_uniform_along_x` and
    /// `sgr58_color_differs_from_foreground`, the second by that curl test and
    /// `bt-core`'s `smoke_shell_distinguishes_five_styles`.
    pub(crate) fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// This frame's cell size in pixels; the glyph quad's size.
    ///
    /// It is not carried per instance (see [`GlyphInstance`]) but goes as a
    /// uniform — a single value across the frame. The return is `[f32; 2]`:
    /// its only consumer passes it to the shader that way.
    pub(crate) fn cell_px(&self) -> [f32; 2] {
        [self.cell_px.0, self.cell_px.1]
    }

    pub(crate) fn bg_instances(&self) -> &[Instance] {
        &self.bg
    }

    /// The grid's size in this frame, from the cursor's read.
    pub(crate) fn set_grid(&mut self, cols: u16, rows: u16) {
        self.grid_cols = cols;
        self.grid_rows = rows;
    }

    /// One grid cell's part in its row's ends: a background of its own counts
    /// the column as painted and may be the first or the last one; a
    /// powerline glyph rules the row out.
    fn note_edge(&mut self, cell: &Cell) {
        let row = usize::from(cell.row);
        if self.row_edges.len() <= row {
            self.row_edges.resize(row + 1, RowEdge::default());
        }
        let edge = &mut self.row_edges[row];
        if let Some(bg) = cell.bg {
            let rgba = bg.to_array();
            edge.painted = edge.painted.saturating_add(1);
            if cell.col == 0 {
                edge.first = Some(rgba);
            }
            if edge.last.is_none_or(|(col, _)| cell.col >= col) {
                edge.last = Some((cell.col, rgba));
            }
        }
        if cell.ch.is_some_and(is_powerline) {
            edge.powerline = true;
        }
    }

    /// The pane's padding painted with the grid's edge cells, in **window
    /// space**: the grid's frame at the left, the right side and the columns'
    /// leftover at the right, the fade's strip above the grid and its foot
    /// below it ([`CellMetrics::grid_inset`]). A program that paints its own
    /// background (btop, a vim colour scheme) then reaches the card's edge on
    /// every side, instead of standing in a frame of the theme's background as
    /// wide as the frame on each side.
    ///
    /// A row lends its ends only when the program painted it to both ends —
    /// every column a background of its own, so a shell's line with the
    /// theme's background lends nothing — and it has no powerline glyph, a
    /// shape made to fit its cell that reads wrong stretched (the rule of
    /// Ghostty's `window-padding-color = extend`). Above and below, the first
    /// and the last row lend each of their cells' backgrounds the same way.
    ///
    /// **Only the grid alone:** with the dock open or the history band drawn
    /// above, the padding is theirs and stays the background — a padding
    /// derived from the grid would have to be the band's and the dock's too,
    /// and both are the shell's own surfaces, never a program's.
    pub(crate) fn padding(&self, viewport: [f32; 2]) -> Vec<Instance> {
        let mut out = Vec::new();
        let Some(Margins {
            top,
            bottom,
            left,
            right,
        }) = self.margins()
        else {
            return out;
        };
        let (cols, rows) = (self.grid_cols, self.grid_rows);
        let h = self.cell_px.1;
        let right_w = viewport[0] - right;
        let ends = |row: u16| -> Option<([f32; 4], [f32; 4])> {
            let edge = self.row_edges.get(usize::from(row))?;
            let (last_col, last) = edge.last?;
            (!edge.powerline && edge.painted >= cols && last_col + 1 == cols)
                .then_some((edge.first?, last))
        };
        let mut quad = |x: f32, y: f32, width: f32, height: f32, rgba: [f32; 4]| {
            if width > 0.0 && height > 0.0 {
                out.push(Instance {
                    pos: [x, y],
                    size: [width, height],
                    rgba,
                });
            }
        };
        for row in 0..rows {
            if let Some((first, last)) = ends(row) {
                let y = top + f32::from(row) * h;
                quad(0.0, y, left, h, first);
                quad(right, y, right_w, h, last);
            }
        }
        for (row, y, height) in [(0, 0.0, top), (rows - 1, bottom, viewport[1] - bottom)] {
            let Some((first, last)) = ends(row) else {
                continue;
            };
            let at = f32::from(row) * h;
            for cell in self.bg.iter().filter(|cell| (cell.pos[1] - at).abs() < 0.5) {
                quad(cell.pos[0], y, cell.size[0], height, cell.rgba);
            }
            quad(0.0, y, left, height, first);
            quad(right, y, right_w, height, last);
        }
        out
    }

    /// A picture's share of the padding, in **window space**: the rule of
    /// [`Frame::padding`] with the picture in the cells' place. A program
    /// that draws its whole screen as one picture (an app rendered on the GPU
    /// and shown in the terminal) leaves the cells under it with the theme's
    /// background, so the cells lend nothing and the picture would stand in a
    /// frame of the theme's colour.
    ///
    /// The picture lends only when it spans the grid from its first column to
    /// its last — a row painted to both ends. Its first and last pixel
    /// columns are stretched across the padding beside the rows it covers,
    /// and, when it reaches the grid's top or bottom, its first or last pixel
    /// row across the strip above or below, corners included. Each quad's
    /// `uv` is degenerate along the stretched axis, so the sampler (linear,
    /// clamped to the edge) gives the edge texel; a picture wider than the
    /// grid, cut at its edge, lends the texels at the cut, blended where the
    /// cut falls inside a texel.
    ///
    /// The plan draws the ground layer's share under the cells' padding and
    /// the other layers' over it, the way the layers stand over the cells'
    /// backgrounds in the grid. **Known limit:** a ground-layer picture under
    /// a row whose end cells have a background of their own, but which is not
    /// painted end to end, lends its edge to the padding while the grid's
    /// edge shows the cell.
    pub(crate) fn picture_padding(
        &self,
        viewport: [f32; 2],
        picture: &Picture,
    ) -> Vec<PictureQuad> {
        let mut out = Vec::new();
        let (Some(m), Some(quad)) = (
            self.margins(),
            self.picture_quad(PictureSurface::Grid, picture),
        ) else {
            return out;
        };
        let [x, y, width, height] = quad.rect;
        let [u0, v0, u1, v1] = quad.uv;
        if x > m.left + REACH_SLACK_PX || x + width < m.right - REACH_SLACK_PX {
            return out;
        }
        let right_w = viewport[0] - m.right;
        let mut lend = |rect: [f32; 4], uv: [f32; 4]| {
            if rect[2] > 0.0 && rect[3] > 0.0 {
                out.push(PictureQuad { rect, uv });
            }
        };
        let row_y = m.top + y;
        lend([0.0, row_y, m.left, height], [u0, v0, u0, v1]);
        lend([m.right, row_y, right_w, height], [u1, v0, u1, v1]);
        let grid_h = m.bottom - m.top;
        for (reaches, edge_y, edge_h, v) in [
            (y <= REACH_SLACK_PX, 0.0, m.top, v0),
            (
                y + height >= grid_h - REACH_SLACK_PX,
                m.bottom,
                viewport[1] - m.bottom,
                v1,
            ),
        ] {
            if reaches {
                lend([m.left, edge_y, m.right - m.left, edge_h], [u0, v, u1, v]);
                lend([0.0, edge_y, m.left, edge_h], [u0, v, u0, v]);
                lend([m.right, edge_y, right_w, edge_h], [u1, v, u1, v]);
            }
        }
        out
    }

    /// Where the padding is, for [`Frame::padding`] and
    /// [`Frame::picture_padding`] alike, or `None` when it is not the grid's
    /// to paint (the dock or the history band is drawn, or the grid is
    /// empty).
    fn margins(&self) -> Option<Margins> {
        let (cols, rows) = (self.grid_cols, self.grid_rows);
        let (w, h) = self.cell_px;
        if self.dock.is_some()
            || self.fill_rows != 0
            || cols == 0
            || rows == 0
            || w <= 0.0
            || h <= 0.0
        {
            return None;
        }
        let top = self.origin_px();
        let left = self.grid_left_px;
        Some(Margins {
            top,
            bottom: top + f32::from(rows) * h,
            left,
            right: left + f32::from(cols) * w,
        })
    }

    /// This frame's command block stripes.
    ///
    /// It has **no** counter, deliberately: its three siblings (`bg_count`,
    /// `glyph_count`, `rule_count`) are `make smoke`'s tokens and the token
    /// line is a machine contract. Had the stripe entered there it would
    /// either open a new token — its value would always be zero because the
    /// smoke recipe emits no OSC 133, i.e. a gate that says nothing — or
    /// shift the meaning of an existing token. The stripe's proof is not a
    /// counter but `renderer.rs`'s offscreen pixel read.
    pub(crate) fn stripes(&self) -> &[RuleCell] {
        &self.stripes
    }

    pub(crate) fn glyphs(&self) -> &[GlyphCell] {
        &self.glyphs
    }

    /// The cluster table of the grid and the fill band ([`GlyphCell::cluster`]).
    pub(crate) fn clusters(&self) -> &Clusters {
        &self.clusters
    }

    /// The cluster table of the dock (and of the arrivals).
    pub(crate) fn dock_clusters(&self) -> &Clusters {
        &self.dock_clusters
    }

    /// The cluster table of the ghosts ([`Frame::set_dock_fx`]).
    pub(crate) fn fx_clusters(&self) -> &Clusters {
        &self.fx_clusters
    }

    /// Takes the grid's table **out** for `frame()` to fill; after the call
    /// [`Frame::put_clusters`] puts it back. A move, not a copy: while the
    /// sinks borrow `Frame` the table cannot be the same call's second `&mut`.
    /// The clearing is in [`Frame::clear`], so the table taken is empty.
    pub(crate) fn take_clusters(&mut self) -> Clusters {
        std::mem::take(&mut self.clusters)
    }

    pub(crate) fn put_clusters(&mut self, clusters: Clusters) {
        self.clusters = clusters;
    }

    /// Takes the text above the grid's and the band's first rows **out** for
    /// `frame()` to write, for [`Frame::take_clusters`]'s reason;
    /// [`Frame::put_leads`] puts it back.
    pub(crate) fn take_leads(&mut self) -> Leads {
        std::mem::take(&mut self.leads)
    }

    pub(crate) fn put_leads(&mut self, leads: Leads) {
        // The dock's text is written by its own call, later in the frame.
        self.leads.grid = leads.grid;
        self.leads.fill = leads.fill;
    }

    /// The twin of [`Frame::take_leads`] for the text above the dock's first
    /// drawn row.
    pub(crate) fn take_dock_lead(&mut self) -> String {
        std::mem::take(&mut self.leads.dock)
    }

    pub(crate) fn put_dock_lead(&mut self, lead: String) {
        self.leads.dock = lead;
    }

    /// Takes the pictures' list **out** for `frame()` to fill, for
    /// [`Frame::take_clusters`]'s reason; [`Frame::put_pictures`] puts it
    /// back. [`Frame::clear`] emptied it, so the list taken is empty.
    pub(crate) fn take_pictures(&mut self) -> Pictures {
        std::mem::take(&mut self.pictures)
    }

    pub(crate) fn put_pictures(&mut self, pictures: Pictures) {
        self.pictures = pictures;
    }

    /// Lets go of the pixels of the pictures `drawn` says have a texture that
    /// holds them, and keeps where they go: the pictures are shared with the
    /// store, and held until the next content frame they would make the next
    /// edit of an image on screen copy all of it. A motion frame draws the same
    /// list again and finds each texture by its key; a picture with no texture
    /// (cut out of every row on screen) keeps its pixels for the motion that
    /// brings it in, and a texture that holds the only copy of the pixels stays
    /// while a motion cuts its picture out.
    pub(crate) fn release_pictures(&mut self, drawn: impl Fn(&Picture) -> bool) {
        self.pictures.release_pixels(drawn);
    }

    /// The pictures that touch a surface's rows, in drawing order (by layer,
    /// then by age). Their rows are the surface's own.
    pub(crate) fn pictures(&self, surface: PictureSurface) -> &[Picture] {
        match surface {
            PictureSurface::Grid => self.pictures.grid(),
            PictureSurface::Band => self.pictures.band(),
        }
    }

    /// Where a picture is drawn: its rectangle and the part of its texture
    /// that shows, in the pixels of the surface's own viewport (the grid's or
    /// the fill band's — the viewport carries the scroll offset, as it does
    /// for the cells), or `None` when none of it is inside the surface.
    ///
    /// The position is [`Frame::pos_at`]'s, the cell's corner, so a picture
    /// stands where the text of its cells stands. It is **cut to the
    /// surface**: its columns (the grid's left edge to its last column) and
    /// its rows (the top row to the last). A picture may start above the
    /// first row — it began in history, or the band's rows above — or run
    /// past the last row or column; the part outside is another surface's or
    /// nobody's, and the texture's uv is trimmed by the same fraction so the
    /// part inside is not stretched.
    pub(crate) fn picture_quad(
        &self,
        surface: PictureSurface,
        picture: &Picture,
    ) -> Option<PictureQuad> {
        let (width, height) = (picture.width as f32, picture.height as f32);
        let [sx, sy, sw, sh] = picture.source.map(|v| v as f32);
        let (iw, ih) = (picture.size.0 as f32, picture.size.1 as f32);
        if width <= 0.0 || height <= 0.0 || sw <= 0.0 || sh <= 0.0 || iw <= 0.0 || ih <= 0.0 {
            return None;
        }
        let rows = match surface {
            PictureSurface::Grid => self.grid_rows,
            PictureSurface::Band => self.fill_rows,
        };
        let [x, y] = self.pos_at([f32::from(picture.col), picture.row as f32]);
        let (x0, y0) = (x + picture.x_offset as f32, y + picture.y_offset as f32);
        let (x1, y1) = (x0 + width, y0 + height);
        let left = self.grid_left_px;
        let right = left + f32::from(self.grid_cols) * self.cell_px.0;
        let bottom = f32::from(rows) * self.cell_px.1;
        let (cx0, cx1) = (x0.max(left), x1.min(right));
        let (cy0, cy1) = (y0.max(0.0), y1.min(bottom));
        if cx1 <= cx0 || cy1 <= cy0 {
            return None;
        }
        // The share of the picture each cut edge leaves, in the texture's own
        // pixels.
        let u = |at: f32| (sx + sw * (at - x0) / width) / iw;
        let v = |at: f32| (sy + sh * (at - y0) / height) / ih;
        Some(PictureQuad {
            rect: [cx0, cy0, cx1 - cx0, cy1 - cy0],
            uv: [u(cx0), v(cy0), u(cx1), v(cy1)],
        })
    }

    /// The twin of [`Frame::take_clusters`] for the dock's table.
    pub(crate) fn take_dock_clusters(&mut self) -> Clusters {
        std::mem::take(&mut self.dock_clusters)
    }

    pub(crate) fn put_dock_clusters(&mut self, clusters: Clusters) {
        self.dock_clusters = clusters;
    }

    pub(crate) fn rules(&self) -> &[RuleCell] {
        &self.rules
    }

    /// The top-left corner of a grid coordinate, in pixels — **the arithmetic
    /// common to the three lists**.
    ///
    /// [`Frame::push`] calls it once per cell, so the guard now runs on
    /// **every** pushed cell: a cell pushed without `clear` being called is
    /// born zero-sized and silently vanishes from the screen. Since there is a
    /// single call, the formula can no longer be copied into the branches; the
    /// caret path ([`Frame::push_caret`]) is a second caller through the same
    /// function.
    fn pos(&self, col: u16, row: u16) -> [f32; 2] {
        self.pos_at([f32::from(col), f32::from(row)])
    }

    /// [`Frame::pos`]'s dock version: the same column arithmetic, **plus the
    /// breathing room**.
    ///
    /// This is the **only** place the margin is added and the rationale is the
    /// same as the left margin's ([`Frame::pos_at`]): background, glyph, rule
    /// and caret all four go through this line; had it been added in a second
    /// place the margin would be applied twice.
    fn dock_pos(&self, col: u16, row: u16) -> [f32; 2] {
        // The column **step** by row: on the context row, the small face's
        // advance. Had it been drawn with the large step the small letters
        // would be scattered over the large cells' left edges with gaps
        // between them for no reason — the eye reads that as "written letter
        // by letter".
        //
        // The vertical arithmetic **does not change**: both the row's height
        // and the margin are common, the small glyph stands on the large
        // cell's baseline. The band ([`dock_px`]) therefore never shortens.
        //
        // **The row gap is only above the context row**: the input rows
        // are a single editor surface, adjacent. The layout is counted from
        // the top but its viewport is bottom-anchored (`height − layout`,
        // `Renderer::encode_dock`), so the context row is always at the bottom
        // of the band and the input rows are stacked above it.
        let [_, y] = self.pos(0, row);
        let w = self.column_px(row);
        let pad = self.dock_pad();
        // The gap separates the context row from **the input row above it**:
        // in a layout that is the context row alone (remote session) there is
        // nothing to separate and the band's height does not count it either
        // ([`dock_height`]).
        let gap = if self.is_context_row(row) && self.dock_rows >= 2 {
            dock_row_gap(pad)
        } else {
            0.0
        };
        // The context row's trailing zone sits the strip's leftover further
        // right ([`context_shift_px`]); the other rows do not move.
        let shift = if self.is_context_row(row) {
            context_shift_px(col, self.context_trailing)
        } else {
            0.0
        };
        [
            self.side_left_px + f32::from(col) * w + shift,
            y + pad + gap,
        ]
    }

    /// The column step in the dock's `row`, in pixels.
    ///
    /// The single decision point: which row is small is asked **only** here
    /// and in [`Frame::push_dock`], and both look at the same constant. Had
    /// they looked at separate thresholds the position would be small and the
    /// glyph large (or the reverse).
    fn column_px(&self, row: u16) -> f32 {
        if self.is_context_row(row) {
            self.context_cell_px
        } else {
            self.cell_px.0
        }
    }

    /// [`Frame::pos`]'s fractional version — when the caret is between two
    /// cells.
    ///
    /// This is the formula's **only** copy; the integer path goes through here
    /// so that the gliding caret and a resting cell share the same arithmetic.
    /// Had they diverged, a settled caret could drift half a pixel from the
    /// letter under it.
    ///
    /// The grid's left side is also added **only here**: column 0 starts
    /// where the grid's frame ends and background, glyph, rule and caret all
    /// four go through this line. Had it been added in a second place the
    /// side would be applied twice. The dock's cells start on the ruler
    /// instead ([`Frame::dock_pos`]).
    fn pos_at(&self, at: [f32; 2]) -> [f32; 2] {
        let (w, h) = self.cell_px;
        debug_assert!(w > 0.0 && h > 0.0, "clear(metrics) was not called");
        [self.grid_left_px + at[0] * w, at[1] * h]
    }
}

#[cfg(test)]
mod tests {
    use bt_core::{CaretShape, CaretStyle, Cursor};

    use super::*;
    use crate::arrival::dust;

    // The extremes are deliberate: `0.0`/`1.0` are the fixed points of the
    // sRGB transfer function, so these tests are independent of the colour
    // space. The place that tests the space is `renderer.rs` →
    // `cell_bg_paints_pixels_on_the_gpu`.
    //
    // The embedded theme's two distinct colours; the names tell their sources,
    // not their roles. What is looked at here is layout, not colour, so there
    // is no need to make up colours (`LinearRgba::from_srgb`) — `renderer.rs`'s
    // offscreen tests use that because they need three distinct tones.
    const BG: LinearRgba = bt_core::Theme::BATERI.background_linear();
    const CURSOR: LinearRgba = bt_core::Theme::BATERI.accent_linear();
    const BAND: LinearRgba = bt_core::Theme::BATERI.band_linear();
    /// The colour of the text under the block; in production the theme's ground
    /// (`bt-core` → `Cursor::text`). Here it is enough for it to be **distinct**
    /// from the block's colour.
    const TEXT: LinearRgba = BG;
    /// The opacity of a settled caret — every frame outside the fade is this
    /// (`crate::motion::Motion::alpha`). The only place that tests the fade is
    /// `cursor_alpha_reaches_the_block_and_the_text`.
    const OPAQUE: f32 = 1.0;

    /// The shape the selection's rows come to, as the instance lists the shader draws: a quad
    /// for each run (the mask is its corners, `1` round and `0` square) and, at a step, a fill
    /// beside it (`-1` at the corner that is the circle's centre). The lists were taken from the
    /// shape's own code before it was taken over by pencere's `bands`, so that what is
    /// drawn at the selection's radius is the same list.
    #[test]
    fn the_selection_comes_to_the_same_instances_as_it_always_did() {
        type Scene = (
            &'static str,
            u16,
            u16,
            Vec<SelectionRun>,
            Vec<([f32; 2], [f32; 2], [f32; 4])>,
        );
        let scenes: Vec<Scene> = vec![
            (
                "a lone run",
                40,
                80,
                vec![run(3, 2, 9)],
                vec![([80.0, 240.0], [320.0, 80.0], [1.0, 1.0, 1.0, 1.0])],
            ),
            (
                "two equal runs",
                40,
                80,
                vec![run(3, 2, 9), run(4, 2, 9)],
                vec![
                    ([80.0, 240.0], [320.0, 80.0], [1.0, 1.0, 0.0, 0.0]),
                    ([80.0, 320.0], [320.0, 80.0], [0.0, 0.0, 1.0, 1.0]),
                ],
            ),
            (
                "a step on the left",
                40,
                80,
                vec![run(3, 4, 9), run(4, 0, 9)],
                vec![
                    ([160.0, 240.0], [240.0, 80.0], [1.0, 1.0, 0.0, 0.0]),
                    ([142.4, 302.4], [17.6, 17.6], [-1.0, 0.0, 0.0, 0.0]),
                    ([0.0, 320.0], [400.0, 80.0], [1.0, 0.0, 1.0, 1.0]),
                ],
            ),
            (
                "a step on the right",
                40,
                80,
                vec![run(3, 0, 9), run(4, 0, 5)],
                vec![
                    ([0.0, 240.0], [400.0, 80.0], [1.0, 1.0, 1.0, 0.0]),
                    ([0.0, 320.0], [240.0, 80.0], [0.0, 0.0, 1.0, 1.0]),
                    ([240.0, 320.0], [17.6, 17.6], [0.0, 0.0, -1.0, 0.0]),
                ],
            ),
            (
                "a step on both sides",
                40,
                80,
                vec![run(3, 3, 6), run(4, 0, 9)],
                vec![
                    ([120.0, 240.0], [160.0, 80.0], [1.0, 1.0, 0.0, 0.0]),
                    ([280.0, 302.4], [17.6, 17.6], [0.0, -1.0, 0.0, 0.0]),
                    ([102.4, 302.4], [17.6, 17.6], [-1.0, 0.0, 0.0, 0.0]),
                    ([0.0, 320.0], [400.0, 80.0], [1.0, 1.0, 1.0, 1.0]),
                ],
            ),
            (
                "runs that touch at a point",
                40,
                80,
                vec![run(3, 5, 9), run(4, 0, 4)],
                vec![
                    ([200.0, 240.0], [200.0, 80.0], [1.0, 1.0, 1.0, 1.0]),
                    ([0.0, 320.0], [200.0, 80.0], [1.0, 1.0, 1.0, 1.0]),
                ],
            ),
            (
                "a blank row between runs",
                40,
                80,
                vec![run(3, 0, 9), run(5, 0, 9)],
                vec![
                    ([0.0, 240.0], [400.0, 80.0], [1.0, 1.0, 1.0, 1.0]),
                    ([0.0, 400.0], [400.0, 80.0], [1.0, 1.0, 1.0, 1.0]),
                ],
            ),
            (
                "a flow selection with a narrow last row",
                40,
                80,
                vec![run(2, 4, 9), run(3, 0, 9), run(4, 0, 3), run(5, 2, 2)],
                vec![
                    ([160.0, 160.0], [240.0, 80.0], [1.0, 1.0, 0.0, 0.0]),
                    ([142.4, 222.4], [17.6, 17.6], [-1.0, 0.0, 0.0, 0.0]),
                    ([0.0, 240.0], [400.0, 80.0], [1.0, 0.0, 1.0, 0.0]),
                    ([0.0, 320.0], [160.0, 80.0], [0.0, 0.0, 1.0, 1.0]),
                    ([160.0, 320.0], [17.6, 17.6], [0.0, 0.0, -1.0, 0.0]),
                    ([80.0, 400.0], [40.0, 80.0], [0.0, 0.0, 1.0, 1.0]),
                    ([62.4, 400.0], [17.6, 17.6], [0.0, 0.0, 0.0, -1.0]),
                    ([120.0, 400.0], [17.6, 17.6], [0.0, 0.0, -1.0, 0.0]),
                ],
            ),
            (
                "a cell narrower than the radius",
                10,
                80,
                vec![run(3, 4, 9), run(4, 0, 9), run(5, 3, 5)],
                vec![
                    ([40.0, 240.0], [60.0, 80.0], [1.0, 1.0, 0.0, 0.0]),
                    ([35.0, 315.0], [5.0, 5.0], [-1.0, 0.0, 0.0, 0.0]),
                    ([0.0, 320.0], [100.0, 80.0], [1.0, 0.0, 1.0, 1.0]),
                    ([30.0, 400.0], [30.0, 80.0], [0.0, 0.0, 1.0, 1.0]),
                    ([25.0, 400.0], [5.0, 5.0], [0.0, 0.0, 0.0, -1.0]),
                    ([60.0, 400.0], [5.0, 5.0], [0.0, 0.0, -1.0, 0.0]),
                ],
            ),
            (
                "the narrower run above",
                9,
                18,
                vec![run(0, 1, 1), run(1, 0, 3)],
                vec![
                    ([9.0, 0.0], [9.0, 18.0], [1.0, 1.0, 0.0, 0.0]),
                    ([18.0, 14.04], [3.96, 3.96], [0.0, -1.0, 0.0, 0.0]),
                    ([5.04, 14.04], [3.96, 3.96], [-1.0, 0.0, 0.0, 0.0]),
                    ([0.0, 18.0], [36.0, 18.0], [1.0, 1.0, 1.0, 1.0]),
                ],
            ),
        ];
        for (name, w, h, runs, expected) in scenes {
            let mut frame = Frame::default();
            frame.clear(grid(w, h), CaretStyle::default());
            frame.push_selection(&runs, BG);
            let seen: Vec<_> = frame
                .selection_instances()
                .iter()
                .map(|i| (i.pos, i.size, i.rgba))
                .collect();
            assert_eq!(seen.len(), expected.len(), "{name}: {seen:?}");
            for (got, want) in seen.iter().zip(&expected) {
                let close =
                    |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
                assert!(
                    close(&got.0, &want.0) && close(&got.1, &want.1) && got.2 == want.2,
                    "{name}: {seen:?} != {expected:?}"
                );
            }
        }
    }

    /// A grid measure with a **zero** left margin: most of the tests in this
    /// module ask about the lists' layout, not the origin, and a zero margin
    /// keeps their expected pixels in cell arithmetic. The margin's own tests
    /// use [`GUTTER`] and name it.
    fn grid(width: u16, height: u16) -> CellMetrics {
        CellMetrics::new(width, height, width, 0, 1, 1.0).expect("non-zero cell")
    }

    /// A selection's row run; shorthand for the corner-decision tests.
    fn run(row: u16, first: u16, last: u16) -> SelectionRun {
        SelectionRun { row, first, last }
    }

    /// The measure for the tests that query the margin. The value need not be
    /// the same as production's — what is asked is "is the margin added to the
    /// origin", not its width — and it was chosen **distinct** from the cell
    /// width so that an accidental overlap of the two factors does not let the
    /// test pass silently.
    const GUTTER: u16 = 7;

    /// The test shell of the old `Frame::push_cursor` signature: it translates
    /// into the single caret API. Most tests talk to `Cursor` and that record
    /// is still `bt-core`'s boundary type; only `Frame`'s inner slot changed.
    fn push_cursor(frame: &mut Frame, cursor: Cursor, at: [f32; 2], rgba: LinearRgba, alpha: f32) {
        if cursor.visible {
            frame.push_caret(at, cursor.text, rgba, alpha, cursor.shape, true);
        }
    }

    /// The test shell of `Frame::move_cursor`; an invisible cursor deletes the caret.
    fn move_cursor(
        frame: &mut Frame,
        cursor: Cursor,
        at: [f32; 2],
        rgba: LinearRgba,
        alpha: f32,
        focused: bool,
    ) {
        frame.move_caret(at, cursor.text, rgba, alpha, focused);
        if !cursor.visible {
            frame.clear_caret();
        }
    }

    fn cursor(col: u16, row: u16, visible: bool) -> Cursor {
        Cursor {
            next_tick: None,
            col,
            row,
            composing: None,
            visible,
            // This module tests the grid's lists; the handover is `link`'s question.
            caret_in_dock: false,
            input_rows: 1,
            band_hidden: false,
            shape: CaretShape::Block,
            blink: false,
            text: TEXT,
            // The scrolling decision is motion's job (`motion.rs`); it does
            // not concern this list, because the position already comes from
            // outside.
            display_offset: 0,
            // The fill count does not concern this list either: the offset
            // is told by `set_origin_rows` and these two fields are its
            // **input**, i.e. where `link.rs` reads. A full grid, i.e. offset
            // zero.
            content_rows: 1,
            // Drawing the fill is a separate path; this list does not
            // consume it.
            fill: 0,
            // Fractional scrolling does not concern this list either:
            // at a whole row, no top row.
            top_row: 0,
            scrolled: 0,
            scroll_frac: 0.0,
            scroll_generation: 0,
            rows: 1,
            cols: 1,
            // No scrollback: the scroll bar is a separate list and this
            // module's cursor tests do not draw it.
            history: 0,
            resting_fill: 0,
            // The shell's first mark is the dock arrival's question, not this
            // list's.
            shell_ready: true,
        }
    }

    /// Draws the cursor in **its own** cell: the settled (unanimated) state.
    /// The only place that tests the in-between position is
    /// `cursor_slides_between_cells`.
    fn push_settled(frame: &mut Frame, cursor: Cursor) {
        push_cursor(
            frame,
            cursor,
            [f32::from(cursor.col), f32::from(cursor.row)],
            CURSOR,
            OPAQUE,
        );
    }

    fn bg_cell(col: u16, row: u16) -> Cell {
        Cell {
            col,
            row,
            fg: CURSOR,
            bg: Some(BG),
            ..Default::default()
        }
    }

    /// Row `row` painted end to end, `cols` wide, in `rgba`.
    fn painted_row(frame: &mut Frame, row: u16, cols: u16, rgba: LinearRgba) {
        for col in 0..cols {
            frame.push(Cell {
                col,
                row,
                fg: CURSOR,
                bg: Some(rgba),
                ..Default::default()
            });
        }
    }

    /// 10×20 cells after a 10-pixel gutter.
    fn gutted() -> CellMetrics {
        CellMetrics::new(10, 20, 10, 10, 1, 1.0).expect("non-zero cell")
    }

    fn quads(padding: &[Instance]) -> Vec<([f32; 2], [f32; 2])> {
        padding.iter().map(|quad| (quad.pos, quad.size)).collect()
    }

    #[test]
    fn a_grid_painted_to_its_ends_lends_them_to_the_padding() {
        // A 3×2 grid of 10×20 cells after a 10-pixel gutter, in a window of
        // 100×80: 60 pixels are left at the right and 40 below.
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 2);
        painted_row(&mut frame, 0, 3, BG);
        painted_row(&mut frame, 1, 3, BG);
        let padding = frame.padding([100.0, 80.0]);
        assert_eq!(
            quads(&padding),
            vec![
                ([0.0, 0.0], [10.0, 20.0]),
                ([40.0, 0.0], [60.0, 20.0]),
                ([0.0, 20.0], [10.0, 20.0]),
                ([40.0, 20.0], [60.0, 20.0]),
                // Below: the last row's three cells, then its two ends.
                ([10.0, 40.0], [10.0, 40.0]),
                ([20.0, 40.0], [10.0, 40.0]),
                ([30.0, 40.0], [10.0, 40.0]),
                ([0.0, 40.0], [10.0, 40.0]),
                ([40.0, 40.0], [60.0, 40.0]),
            ]
        );
        assert!(padding.iter().all(|quad| quad.rgba == BG.to_array()));
    }

    #[test]
    fn a_row_with_the_themes_background_lends_nothing() {
        // The second row stops a column short (a shell's line: the rest is
        // the theme's background): only the first row lends its ends, and the
        // last row lends nothing below.
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 2);
        painted_row(&mut frame, 0, 3, BG);
        painted_row(&mut frame, 1, 2, BG);
        assert_eq!(
            quads(&frame.padding([100.0, 80.0])),
            vec![([0.0, 0.0], [10.0, 20.0]), ([40.0, 0.0], [60.0, 20.0])]
        );
    }

    #[test]
    fn a_powerline_glyph_keeps_its_row_from_lending() {
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 1);
        painted_row(&mut frame, 0, 3, BG);
        frame.push(Cell {
            col: 2,
            row: 0,
            ch: Some('\u{e0b0}'),
            fg: CURSOR,
            bg: Some(BG),
            ..Default::default()
        });
        assert!(frame.padding([100.0, 80.0]).is_empty());
    }

    /// A picture of 2 × 2 texels drawn `width` × `height` pixels big from the
    /// cell at (`col`, `row`).
    fn picture_at((col, row): (u16, i32), (width, height): (u32, u32)) -> Picture {
        Picture {
            col,
            row,
            x_offset: 0,
            y_offset: 0,
            width,
            height,
            source: [0, 0, 2, 2],
            z: 0,
            image: 1,
            key: 1,
            edits: std::sync::Arc::new(bt_core::Edits::default()),
            size: (2, 2),
            pixels: std::sync::Arc::new(vec![0; 16]),
        }
    }

    fn lent(quads: &[PictureQuad]) -> Vec<([f32; 4], [f32; 4])> {
        quads.iter().map(|quad| (quad.rect, quad.uv)).collect()
    }

    #[test]
    fn a_picture_across_the_grid_lends_its_edges_to_the_padding() {
        // A 3×2 grid of 10×20 cells after a 10-pixel gutter, half a row down,
        // in a window of 100×80: the grid spans x 10..40 and y 10..50.
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 2);
        frame.set_origin_rows(0.5);
        let picture = picture_at((0, 0), (30, 40));
        assert_eq!(
            lent(&frame.picture_padding([100.0, 80.0], &picture)),
            vec![
                // Beside the rows: the first and the last texel column.
                ([0.0, 10.0, 10.0, 40.0], [0.0, 0.0, 0.0, 1.0]),
                ([40.0, 10.0, 60.0, 40.0], [1.0, 0.0, 1.0, 1.0]),
                // Above: the first texel row, then its corners.
                ([10.0, 0.0, 30.0, 10.0], [0.0, 0.0, 1.0, 0.0]),
                ([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 0.0, 0.0]),
                ([40.0, 0.0, 60.0, 10.0], [1.0, 0.0, 1.0, 0.0]),
                // Below: the last.
                ([10.0, 50.0, 30.0, 30.0], [0.0, 1.0, 1.0, 1.0]),
                ([0.0, 50.0, 10.0, 30.0], [0.0, 1.0, 0.0, 1.0]),
                ([40.0, 50.0, 60.0, 30.0], [1.0, 1.0, 1.0, 1.0]),
            ]
        );
    }

    #[test]
    fn a_picture_short_of_either_end_lends_nothing() {
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 2);
        // Two columns of three, from the first and from the second.
        for picture in [picture_at((0, 0), (20, 40)), picture_at((1, 0), (20, 40))] {
            assert!(frame.picture_padding([100.0, 80.0], &picture).is_empty());
        }
    }

    #[test]
    fn a_picture_between_the_top_and_the_bottom_lends_only_beside_its_rows() {
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 3);
        let picture = picture_at((0, 1), (30, 20));
        assert_eq!(
            lent(&frame.picture_padding([100.0, 80.0], &picture)),
            vec![
                ([0.0, 20.0, 10.0, 20.0], [0.0, 0.0, 0.0, 1.0]),
                ([40.0, 20.0, 60.0, 20.0], [1.0, 0.0, 1.0, 1.0]),
            ]
        );
    }

    #[test]
    fn the_band_keeps_the_padding_from_the_pictures_as_from_the_cells() {
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        frame.set_grid(3, 2);
        frame.set_fill_rows(1);
        let picture = picture_at((0, 0), (30, 40));
        assert!(frame.picture_padding([100.0, 80.0], &picture).is_empty());
    }

    #[test]
    fn frame_bg_count_excludes_cursor() {
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());

        frame.push(bg_cell(0, 0));
        frame.push(bg_cell(1, 0));
        push_settled(&mut frame, cursor(5, 2, true));

        // The caret **never enters** the background list any more: it has its
        // own slot and the encode draws it separately. So the list's length is
        // now the same number as `cells=K` — the counter excluding the caret
        // used to be a subtraction, now it is structural.
        assert_eq!(frame.bg_instances().len(), 2);
        assert_eq!(frame.bg_count(), 2);
        assert!(frame.grid_caret().is_some(), "caret is not drawn");

        frame.clear(grid(9, 18), CaretStyle::default());
        assert_eq!(frame.bg_count(), 0);
        assert!(frame.bg_instances().is_empty());
    }

    #[test]
    fn invisible_cursor_is_not_drawn() {
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        push_settled(&mut frame, cursor(0, 0, false));
        assert!(frame.bg_instances().is_empty());
        // The uniform is also left untouched: a degenerate rectangle is the
        // only way to say "no block", there is no second flag in the shader.
        assert_eq!(frame.cursor_block(), &CursorBlock::default());
    }

    #[test]
    fn an_unfocused_block_is_hollow_and_stops_inverting() {
        // **The two marks of an unfocused window** and both from a single
        // decision (`push_caret`'s `focused`): the caret's inside is hollowed
        // out (edge thickness `rule_px`) and the inversion **is lifted**.
        //
        // The second is required: the inversion rests on the painted ground.
        // Had the letter in the middle of the frame been drawn in the ground
        // colour, since nothing is painted under it it would become
        // **invisible** — a hollow caret would swallow the text.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, false);

        assert_eq!(
            frame.cursor_block().rect,
            [0.0; 4],
            "unfocused caret still inverts: the letter under it vanishes"
        );
        assert!(
            frame.caret_sdf()[1] > 0.0,
            "hollow caret's edge is not drawn"
        );

        // The painted area is **in the same place**: a hollow caret occupies the same cell.
        let hollow = frame.grid_caret().expect("caret");
        let mut lit = Frame::default();
        lit.clear(grid(9, 18), CaretStyle::default());
        lit.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        let solid = lit.grid_caret().expect("caret");
        assert_eq!(hollow.pos, solid.pos, "footprint moved when hollowed");
        assert_eq!(hollow.size, solid.size);
        assert_eq!(lit.caret_sdf()[1], 0.0, "focused caret is hollow");
    }

    #[test]
    fn the_insertion_point_is_the_drawn_caret_or_the_hidden_cursors_cell() {
        // The text input system anchors its surfaces (the input source
        // indicator, the accent popover) to this rectangle; the view's own
        // rectangle put the indicator in the pane's corner.
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        assert_eq!(frame.insertion_px(), None, "no cursor, yet a point");

        // A drawn caret gives its painted rectangle — a beam's, not a cell.
        frame.push_caret([2.0, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Beam, true);
        let beam = frame.caret_core();
        assert_eq!(frame.insertion_px(), Some(beam));
        assert!(beam[2] - beam[0] < 10.0, "the beam's point is a whole cell");

        // A cursor the program hid gives the cell a block caret would cover
        // there, scroll fraction included.
        let mut drawn = Frame::default();
        drawn.clear(gutted(), CaretStyle::default());
        drawn.set_scroll_frac(0.25);
        drawn.push_caret([2.0, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        frame.clear(gutted(), CaretStyle::default());
        frame.set_scroll_frac(0.25);
        frame.set_hidden_caret([2.0, 3.0]);
        assert_eq!(frame.insertion_px(), Some(drawn.caret_core()));

        // A new frame says it again or has none.
        frame.clear(gutted(), CaretStyle::default());
        assert_eq!(
            frame.insertion_px(),
            None,
            "a hidden cursor outlived its frame"
        );

        // While text is composed it is where the text starts, not where the
        // caret after it stands, and it stays through the caret's glide.
        frame.set_scroll_frac(0.25);
        frame.set_composing([2.0, 3.0]);
        frame.push_caret([4.0, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        assert_eq!(frame.insertion_px(), Some(drawn.caret_core()));
        frame.move_caret([5.0, 3.0], TEXT, CURSOR, OPAQUE, true);
        assert_eq!(frame.insertion_px(), Some(drawn.caret_core()));
        frame.clear(gutted(), CaretStyle::default());
        assert_eq!(
            frame.insertion_px(),
            None,
            "a composition outlived its frame"
        );
    }

    /// A surface placed by the caret stands by where it is going, whole cell and
    /// all, while the caret itself is still on its way there.
    #[test]
    fn the_carets_home_is_its_cell_and_not_the_place_it_glides_through() {
        let mut frame = Frame::default();
        frame.clear(gutted(), CaretStyle::default());
        assert_eq!(frame.home_px(), None);
        frame.set_home([5.0, 3.0]);
        frame.push_caret([2.5, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Beam, true);
        let mut there = Frame::default();
        there.clear(gutted(), CaretStyle::default());
        there.push_caret([5.0, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        assert_eq!(frame.home_px(), Some(there.caret_core()));
        frame.move_caret([3.5, 3.0], TEXT, CURSOR, OPAQUE, true);
        assert_eq!(frame.home_px(), Some(there.caret_core()));
        frame.clear(gutted(), CaretStyle::default());
        assert_eq!(frame.home_px(), None, "a caret's home outlived its frame");
    }

    #[test]
    fn a_hollow_caret_survives_a_zero_rule_metric() {
        // **The two halves of the decision must see the same floor**.
        // `CellMetrics::new` accepts a zero rule; had the
        // edge been left without a floor the hollow caret's `stroke` would be
        // 0, the shader would read it as "solid" and the caret would be drawn
        // **opaque** — and since the inversion is already lifted, the letter
        // under it would stay in its own colour and the unreadable combination
        // would appear.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(10, 20, 10, 0, 0, 1.0).expect("non-zero cell"),
            CaretStyle::default(),
        );
        frame.push_caret([0.0, 0.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, false);
        assert!(
            frame.caret_sdf()[1] > 0.0,
            "hollow caret filled in under a zero rule metric"
        );
        assert_eq!(
            frame.cursor_block().rect,
            [0.0; 4],
            "the inversion should have been lifted"
        );
    }

    #[test]
    fn the_unfocused_setting_keeps_the_caret_solid() {
        // `[terminal] cursor_unfocused = "solid"`: even when focus is gone it
        // is not hollowed out and **the inversion stays** — both from one decision.
        let mut frame = Frame::default();
        frame.clear(
            grid(9, 18),
            CaretStyle {
                unfocused: UnfocusedCaret::Solid,
                ..CaretStyle::default()
            },
        );
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, false);
        assert_eq!(frame.caret_sdf()[1], 0.0, "hollowed out while solid");
        assert_ne!(
            frame.cursor_block().rect,
            [0.0; 4],
            "inversion was lifted while solid"
        );

        // The default (`hollow`) hollows it on the same input: the distinction
        // really comes from the key, not from anything else.
        let mut lit = Frame::default();
        lit.clear(grid(9, 18), CaretStyle::default());
        lit.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, false);
        assert!(lit.caret_sdf()[1] > 0.0, "stayed filled while hollow");
    }

    #[test]
    fn thin_carets_never_go_hollow() {
        // **Hollowing is only for the block.** The underline and the vertical
        // bar are already thin strips and the edge thickness is `rule_px` too,
        // so the subtraction would swallow the body entirely and the caret
        // would become invisible. For those shapes the unfocused signal is the
        // blink stopping.
        for shape in [CaretShape::Underline, CaretShape::Beam] {
            let mut frame = Frame::default();
            frame.clear(grid(9, 18), CaretStyle::default());
            frame.push_caret([0.0, 0.0], TEXT, CURSOR, OPAQUE, shape, false);
            assert_eq!(frame.caret_sdf()[1], 0.0, "{shape:?} went hollow");
            assert_ne!(
                frame.cursor_block().rect,
                [0.0; 4],
                "{shape:?} stopped inverting"
            );
        }
    }

    #[test]
    fn a_motion_frame_follows_the_live_focus() {
        // **The focus is fresh in a motion frame too** and this came with a
        // user report (2026-09-20): "when I return to the window the frame
        // stays but the inside is empty, it fills in later". The cause was a
        // stored copy being kept — the focus is `bt-gpu`'s own bit and the
        // motion frame **has access** to it, so keeping it made it stale.
        // Keeping is right for the shape: that comes from `bt-core` and this
        // path has no access to it.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());

        // Pushed unfocused, the motion frame arrives **focused**: the caret must fill in.
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, false);
        assert!(frame.caret_sdf()[1] > 0.0, "should have started hollow");
        frame.move_caret([2.0, 1.0], TEXT, CURSOR, OPAQUE, true);
        assert_eq!(frame.caret_sdf()[1], 0.0, "motion frame missed focus");
        assert_ne!(frame.cursor_block().rect, [0.0; 4], "inversion not back");

        // The reverse direction: when focus leaves, the motion frame hollows it at once too.
        frame.move_caret([3.0, 1.0], TEXT, CURSOR, OPAQUE, false);
        assert!(frame.caret_sdf()[1] > 0.0);
        assert_eq!(frame.cursor_block().rect, [0.0; 4]);
    }

    #[test]
    fn cursor_block_covers_its_cell_and_clears_with_the_frame() {
        // The rectangle must sit on the same cell as the block's **own**
        // instance: had they diverged the block would be in one place and the
        // colour of the text under it in another, and both would be drawn
        // silently wrong.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        push_settled(&mut frame, cursor(3, 2, true));

        let block = *frame.cursor_block();
        assert_eq!(block.rect, [27.0, 36.0, 36.0, 54.0]);
        assert_eq!(
            block.rgba,
            TEXT.to_array(),
            "the text colour comes from `Cursor`"
        );
        let instance = frame.grid_caret().expect("block instance");
        assert_eq!(
            [
                instance.pos[0],
                instance.pos[1],
                instance.pos[0] + instance.size[0],
                instance.pos[1] + instance.size[1],
            ],
            block.rect,
            "rectangle diverged from the block's instance"
        );

        // `clear` zeroes the uniform too: if a caret that has gone dark
        // (`\e[?25l`) removes the block but leaves the colour in the old
        // cell, that cell becomes invisible.
        frame.clear(grid(9, 18), CaretStyle::default());
        assert_eq!(frame.cursor_block(), &CursorBlock::default());
    }

    #[test]
    fn cursor_alpha_reaches_the_block_and_the_text() {
        // Reduce Motion's fade must be written to **two** places at once: the
        // block's instance and the `cell` pipeline's uniform. Had it been
        // written only to the block, the letter would be painted in the colour
        // of a block not yet visible — a ground-coloured letter on the ground,
        // i.e. an unreadable cell; and the symptom is confined to exactly that
        // cell, no counter sees it.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        push_cursor(&mut frame, cursor(3, 2, true), [3.0, 2.0], CURSOR, 0.25);

        let instance = frame.grid_caret().expect("block instance");
        assert_eq!(instance.rgba[3], 0.25, "block opacity was not carried");
        assert_eq!(
            frame.cursor_block().rgba[3],
            0.25,
            "text opacity diverged from the block's"
        );
        // The colour components are **unaffected** by the opacity: the GPU
        // does the blending, there is no premultiplication here
        // (`Renderer::pipeline`).
        assert_eq!(instance.rgba[..3], CURSOR.to_array()[..3]);
        assert_eq!(frame.cursor_block().rgba[..3], TEXT.to_array()[..3]);

        // A settled caret is opaque and in that case both arrays are the theme itself.
        frame.clear(grid(9, 18), CaretStyle::default());
        push_settled(&mut frame, cursor(3, 2, true));
        assert_eq!(frame.grid_caret().expect("block").rgba, CURSOR.to_array());
        assert_eq!(frame.cursor_block().rgba, TEXT.to_array());
    }

    #[test]
    fn cursor_slides_between_cells() {
        // The in-between position: while the block is between two cells the
        // rectangle too must sit on a fractional pixel. Had it been rounded to
        // an integer the slide would jump cell by cell and the whole animation
        // would be invisible.
        let mut frame = Frame::default();
        frame.clear(grid(10, 20), CaretStyle::default());
        push_cursor(&mut frame, cursor(3, 2, true), [2.5, 1.25], CURSOR, OPAQUE);
        assert_eq!(frame.cursor_block().rect, [25.0, 25.0, 35.0, 45.0]);
        assert_eq!(frame.grid_caret().expect("caret").pos, [25.0, 25.0]);
    }

    #[test]
    fn a_motion_frame_keeps_the_lists_and_moves_only_the_cursor() {
        // The motion frame's contract: the grid is not dirty, so the glyph and
        // rule lists must stay valid; the only thing trimmed is the previous
        // frame's caret. Without the trimming every motion frame would add one
        // more rectangle to the list — twenty-four ghost carets in a 200 ms
        // slide.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push(bg_cell(0, 0));
        frame.push(Cell {
            col: 1,
            row: 0,
            ch: Some('b'),
            fg: CURSOR,
            bg: Some(BG),
            underline: UnderlineStyle::Single,
            ..Default::default()
        });
        push_settled(&mut frame, cursor(0, 0, true));
        let (cells, glyphs, rules) = (frame.bg_count(), frame.glyph_count(), frame.rule_count());
        assert_eq!((cells, glyphs, rules), (2, 1, 1));

        for _ in 0..3 {
            move_cursor(
                &mut frame,
                cursor(5, 0, true),
                [4.5, 0.0],
                CURSOR,
                OPAQUE,
                true,
            );
            // All three counters stayed put: `cells=8 glyphs=6 rules=15` must
            // stay the same in the smoke run even if it ends on a motion frame.
            assert_eq!(frame.bg_count(), cells);
            assert_eq!(frame.glyph_count(), glyphs);
            assert_eq!(frame.rule_count(), rules);
            // The list is **independent of the caret**: the caret is in its own
            // slot and the motion frame writes it there, without touching the
            // backgrounds.
            assert_eq!(frame.bg_instances().len(), cells);
            assert!(frame.grid_caret().is_some(), "motion frame lost caret");
        }
        assert_eq!(frame.cursor_block().rect, [36.0, 0.0, 44.0, 16.0]);

        // A motion frame arriving with an invisible caret **removes** the
        // block: had the uniform stayed in its old place, a ground-coloured
        // letter would stand there.
        move_cursor(
            &mut frame,
            cursor(5, 0, false),
            [4.5, 0.0],
            CURSOR,
            OPAQUE,
            true,
        );
        assert_eq!(frame.bg_instances().len(), cells);
        assert!(frame.grid_caret().is_none(), "invisible caret left a block");
        assert_eq!(frame.cursor_block(), &CursorBlock::default());
    }

    #[test]
    fn clear_updates_cell_size() {
        // This is the only reason the grid measure is a parameter of `clear`:
        // had it been a field it would go stale when the screen scale changes
        // and no test would see it. The margin comes from the same call too,
        // i.e. under the same guard.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.push(bg_cell(1, 1));
        assert_eq!(frame.bg_instances()[0].pos, [9.0, 18.0]);

        frame.clear(grid(18, 36), CaretStyle::default());
        frame.push(bg_cell(1, 1));
        assert_eq!(frame.bg_instances()[0].pos, [18.0, 36.0]);
        assert_eq!(frame.bg_instances()[0].size, [18.0, 36.0]);
    }

    #[test]
    fn grid_coords_convert_to_pixels() {
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.push(bg_cell(3, 2));
        assert_eq!(
            frame.bg_instances()[0],
            Instance {
                pos: [27.0, 36.0],
                size: [9.0, 18.0],
                rgba: BG.to_array(),
            }
        );
    }

    #[test]
    fn the_gutter_offsets_every_pixel_position() {
        // The left margin is added to the drawing origin
        // **once** in `pos_at`; since all four consumers (background, glyph,
        // rule, caret) go through that line, all four shift by the same
        // amount. Had it been added in two places one would apply the margin
        // twice and the symptom would be "the glyph is shifted from its
        // background".
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push(Cell {
            col: 3,
            row: 2,
            ch: Some('x'),
            fg: CURSOR,
            bg: Some(BG),
            underline: UnderlineStyle::Single,
            ..Default::default()
        });
        push_settled(&mut frame, cursor(1, 0, true));

        let shifted = [f32::from(GUTTER) + 27.0, 36.0];
        assert_eq!(frame.bg_instances()[0].pos, shifted, "background");
        assert_eq!(frame.glyphs()[0].pos, shifted, "glyph");
        assert_eq!(frame.rules()[0].pos, shifted, "rule");
        // The caret goes through the same line: column 1 is 9 pixels to the right of the margin.
        assert_eq!(
            frame.cursor_block().rect[0],
            f32::from(GUTTER) + 9.0,
            "caret"
        );

        // **The size does not shift, only the position**: the margin pushes
        // the grid, it does not enlarge the cell.
        assert_eq!(frame.bg_instances()[0].size, [9.0, 18.0]);
    }

    #[test]
    fn the_cursor_rect_keeps_the_screen_row_and_the_instance_gives_the_origin_back() {
        // **The third symptom that was left without a guard.** The
        // caret's rectangle and its `bg` instance live in two separate spaces:
        // the instance goes through the vertex stage, i.e. `setViewport`, and
        // the GPU **gives the offset back**; the rectangle is compared with the
        // fragment's `[[position]]`, and that coordinate is **after** the
        // transform, i.e. already a screen coordinate. If the two diverge the
        // caret appears in the right place but the colour of the text beneath
        // it falls on another row — a defect that leaves `make check` green
        // and is noticed by eye as "a cell became invisible".
        //
        // Two offsets are tested and the non-zero one is the real one: at zero
        // the two sides are equal and code that deletes `origin_px`
        // altogether would pass too.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.push(bg_cell(0, 2));
        push_settled(&mut frame, cursor(0, 2, true));
        let cell_y = frame.bg_instances()[0].pos[1];
        assert_eq!(cell_y, 36.0);
        assert_eq!(
            frame.cursor_block().rect[1],
            cell_y,
            "in a frame without offset the rectangle is on the same row as the cell"
        );

        // The same frame, offset by two rows. The caret's target is a
        // **screen** row, i.e. grid row 2 + offset 2 = 4; its place on screen
        // is `cell_y + 36`, because the content slid down that much too.
        // Pushing the caret again is required: the rectangle bakes the offset
        // at `push_cursor` time and in production the order is like that too
        // (`link.rs` writes the origin **before** the caret).
        frame.set_origin_rows(2.0);
        move_cursor(
            &mut frame,
            cursor(0, 2, true),
            [0.0, 4.0],
            CURSOR,
            OPAQUE,
            true,
        );
        assert_eq!(
            frame.grid_caret().expect("caret").pos[1],
            cell_y,
            "instance did not give the offset back: the viewport adds it once more"
        );
        assert_eq!(
            frame.cursor_block().rect[1],
            cell_y + 36.0,
            "rectangle is not at the screen row: the text under the block stays on another row"
        );
        assert_eq!(
            frame.cursor_block().rect[3],
            cell_y + 36.0 + 18.0,
            "the rectangle's bottom must shift as much too: otherwise its height changes"
        );
    }

    #[test]
    fn a_sliding_origin_lands_on_whole_device_pixels() {
        // **Where the slide stops is permanent on screen:** the link's "no
        // damage" branch sleeps without ever drawing the frame in which the
        // animation *settled*, i.e. the last frame left on screen is one step
        // before settling. Had a fractional pixel frozen there all the text
        // would be shifted by up to half a pixel, i.e. blurry after every
        // Enter — no counter sees it, the eye does.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.set_origin_rows(1.51);
        assert_eq!(frame.origin_px(), 27.0, "offset was not rounded to pixels");

        // One step before settling (~0.009 rows ≈ 0.16 pixels) the offset's
        // pixel is **exactly** at the target: the screen is sharp even before
        // the slide ends.
        frame.set_origin_rows(2.0 - 0.009);
        assert_eq!(frame.origin_px(), 36.0, "frame before settling is shifted");

        // At a whole row rounding is the identity: the three origin guards and
        // the settled state in production go through here.
        frame.set_origin_rows(3.0);
        assert_eq!(frame.origin_px(), 54.0);
    }

    #[test]
    fn a_round_corner_starts_the_grid_and_the_dock_further_in_and_only_sideways() {
        // The horizontal start is the side margin, the vertical arithmetic is
        // still the gutter's: a round bottom corner moves where the columns
        // begin, not how tall the dock's breathing room is.
        let flat = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        let round = flat.with_corners(20.5, 0.0);
        let side = f32::from(round.side_left_px());
        assert!(side > f32::from(GUTTER), "the corner must move the margin");

        let drawn = |metrics: CellMetrics| {
            let mut frame = Frame::default();
            frame.clear(metrics, CaretStyle::default());
            frame.push(Cell {
                col: 3,
                row: 2,
                ch: Some('x'),
                bg: Some(BG),
                ..Default::default()
            });
            for row in 0..2 {
                frame.push_dock(Cell {
                    col: 3,
                    row,
                    ch: Some('x'),
                    ..Default::default()
                });
            }
            frame.open_dock(BG, CURSOR, CURSOR, BAND);
            frame
        };
        let (flat_frame, round_frame) = (drawn(flat), drawn(round));

        assert_eq!(
            round_frame.bg_instances()[0].pos,
            [side + 27.0, 36.0],
            "grid"
        );
        assert_eq!(
            round_frame.bg_instances()[0].pos[0] - flat_frame.bg_instances()[0].pos[0],
            side - f32::from(GUTTER),
        );
        for (round_glyph, flat_glyph) in round_frame
            .dock_glyphs()
            .iter()
            .zip(flat_frame.dock_glyphs())
        {
            assert_eq!(
                round_glyph.pos[0],
                flat_glyph.pos[0] + side - f32::from(GUTTER)
            );
            assert_eq!(
                round_glyph.pos[1], flat_glyph.pos[1],
                "dock rows stay on the gutter"
            );
        }
        assert_eq!(round_frame.dock_layout_px(), flat_frame.dock_layout_px());
        assert_eq!(dock_px(DOCK_ROWS, round), dock_px(DOCK_ROWS, flat));
    }

    #[test]
    fn a_zero_gutter_leaves_the_origin_at_the_edge() {
        // A zero margin is a legitimate answer (in a future without
        // integration, or at a degenerate scale): the grid starts at the edge
        // and the arithmetic returns bit for bit to the state where the margin
        // is not added. This is also the contract the other tests in this
        // module rest on through `grid()`.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.push(bg_cell(3, 2));
        assert_eq!(frame.bg_instances()[0].pos, [27.0, 36.0]);
    }

    /// The stripe's colour: the theme's status role, the same source as the
    /// value `frame()`'s boundary resolves and gives (`bt-core` → `Block::stripe`).
    const SUCCESS: LinearRgba = bt_core::Theme::BATERI.success_linear();

    fn block(row: u16) -> Block {
        Block {
            row,
            stripe: SUCCESS,
        }
    }

    #[test]
    fn a_mark_covers_one_row_and_lines_up_with_the_dock_sigil() {
        // All three of the mark's claims can silently break: (1) **the same
        // sprite as the dock's chevron** — both are a prompt mark in the phase
        // colour and drawing them with separate shapes was a leftover; (2) it
        // starts on its own row — it shows the command's row, not a range; (3)
        // **at column 0**, i.e. at the same x as the dock's prompt mark.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_block(block(2));

        let mark = frame.stripes()[0];
        assert_eq!(mark.kind, RuleKind::Chevron, "mark is still a rectangle");
        assert_eq!(mark.pos[1], 36.0, "mark must start on its own row");
        assert_eq!(mark.rgba, SUCCESS.to_array(), "colour from the boundary");
        // **The alignment is not computed, it comes from a single formula.**
        // The dock's mark is at column 0 too and goes through `Frame::pos` as
        // well; as long as the two were placed with separate arithmetic they
        // stood half a margin apart.
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_dock(Cell {
            col: 0,
            row: 0,
            ch: Some('>'),
            ..Cell::default()
        });
        frame.push_block(block(0));
        assert_eq!(
            frame.stripes()[0].pos[0],
            frame.dock_glyphs()[0].pos[0],
            "grid's mark is not in the same column as the dock's"
        );
        // Also the same when the margin changes: both go through the same margin.
        frame.clear(
            CellMetrics::new(4, 18, 4, 12, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_dock(Cell {
            col: 0,
            row: 0,
            ch: Some('>'),
            ..Cell::default()
        });
        frame.push_block(block(0));
        assert_eq!(frame.stripes()[0].pos[0], 12.0, "mark skipped the margin");
        assert_eq!(frame.stripes()[0].pos[0], frame.dock_glyphs()[0].pos[0]);

        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        assert!(
            frame.stripes().is_empty(),
            "`clear` must empty the marks too"
        );
    }

    #[test]
    fn the_trailing_zone_moves_by_the_leftover_and_the_lead_stays() {
        // The context row's lead keeps the grid's alignment, the zone moves the
        // strip's leftover right, and nothing else on the dock does: not the
        // input row, not a column before the zone's first. Cells are pushed
        // where the small grid puts them and the zone is said afterwards -
        // the start comes from the dock call that pushes them.
        let metrics = CellMetrics::new(10, 20, 8, GUTTER, 1, 1.0).expect("metrics");
        let side = f32::from(metrics.side_left_px());
        let at = |col, row, ch| Cell {
            col,
            row,
            ch: Some(ch),
            ..Cell::default()
        };
        let place = |trailing: Option<u16>, offset: u16| {
            let mut frame = Frame::default();
            frame.clear(metrics, CaretStyle::default());
            frame.push_dock(at(2, 0, 'i'));
            frame.push_dock(at(0, 1, 'a'));
            frame.push_dock(at(9, 1, 'b'));
            frame.push_dock(at(10, 1, 'c'));
            frame.push_dock(Cell {
                bg: Some(CURSOR),
                underline: bt_core::UnderlineStyle::Single,
                strikeout: true,
                ..at(12, 1, 'd')
            });
            frame.set_context_trailing(trailing, offset);
            frame
        };
        let still = place(None, 0);
        let moved = place(Some(10), 5);
        let (before, after) = (still.dock_glyphs(), moved.dock_glyphs());
        assert_eq!(before.len(), after.len());
        // The input row (0), the lead (1, 2) and the first zone column's
        // neighbour on the left do not move.
        for index in 0..3 {
            assert_eq!(before[index].pos, after[index].pos, "glyph {index}");
        }
        // The zone's columns move exactly the leftover, in x only.
        for index in 3..5 {
            assert_eq!(after[index].pos[0] - before[index].pos[0], 5.0, "{index}");
            assert_eq!(after[index].pos[1], before[index].pos[1]);
        }
        // Everything the cell pushed moved with it: its fill, its rules.
        assert_eq!(moved.dock_bg()[0].pos[0] - still.dock_bg()[0].pos[0], 5.0);
        assert!(
            moved
                .dock_rules()
                .iter()
                .zip(still.dock_rules())
                .all(|(after, before)| after.pos[0] - before.pos[0] == 5.0),
            "the underline and the strikeout stay under their letter"
        );
        assert_eq!(after[4].pos[0], side + 12.0 * 8.0 + 5.0);
        // No zone or no leftover is the row as the grid has it.
        for (trailing, offset) in [(None, 5), (Some(10), 0)] {
            let same = place(trailing, offset);
            assert_eq!(same.dock_glyphs(), still.dock_glyphs());
        }
        // A new frame starts from the grid again.
        let mut again = place(Some(10), 5);
        again.clear(metrics, CaretStyle::default());
        again.push_dock(at(10, 1, 'c'));
        assert_eq!(again.dock_glyphs()[0].pos[0], side + 10.0 * 8.0);
    }

    #[test]
    fn the_buttons_fill_ends_where_the_zones_last_letter_does() {
        // 20 small columns of 8 px between the margins plus 3 left over: the
        // zone's last glyph ends at the strip's right edge, and the fill that
        // is behind it ends there too - on a dock with an input row and on a
        // remote one, where the context row is the whole dock.
        let metrics = CellMetrics::new(10, 20, 8, GUTTER, 1, 1.0)
            .expect("metrics")
            .with_corners(0.0, 0.0);
        let (left, right) = (
            f32::from(metrics.side_left_px()),
            f32::from(metrics.side_right_px()),
        );
        let window = left + 20.0 * 8.0 + 3.0 + right;
        for input_rows in [1_u16, 0] {
            let mut frame = Frame::default();
            frame.clear(metrics, CaretStyle::default());
            frame.set_dock_input_rows(Some(input_rows));
            for col in 14..20 {
                frame.push_dock(Cell {
                    col,
                    row: input_rows,
                    ch: Some('x'),
                    ..Cell::default()
                });
            }
            frame.set_context_trailing(Some(14), 3);
            frame.open_dock(BG, CURSOR, CURSOR, BAND);
            frame.set_dock_buttons([
                None,
                Some(DockButton {
                    start: 14,
                    end: 20,
                    color: CURSOR,
                    state: ButtonState::Idle,
                }),
            ]);
            let fill = frame.dock_button_draws(0.0).next().expect("fill");
            assert_eq!(
                fill.instance.pos[0] + fill.instance.size[0],
                window - right,
                "{input_rows}: the fill's right edge"
            );
            let last = frame.dock_glyphs().last().expect("glyph").pos[0];
            assert_eq!(
                last + 8.0,
                window - right,
                "{input_rows}: the last letter's right edge"
            );
        }
    }

    #[test]
    fn a_context_column_and_its_pixel_agree_across_the_leftover() {
        // The mouse maps a pixel back to a column and a column to a rectangle
        // by the same function the drawing positions by: the middle of every
        // column is that column, with and without a zone, and the leftover's
        // own pixels belong to the column before the zone.
        let step = 8.0;
        let edge = |col: u16, trailing: Option<ContextTrailing>| {
            f64::from(col) * step + f64::from(context_shift_px(col, trailing))
        };
        for trailing in [
            None,
            ContextTrailing::new(Some(0), 3),
            ContextTrailing::new(Some(14), 5),
            ContextTrailing::new(Some(14), 0),
        ] {
            for col in 0..40_u16 {
                let mid = edge(col, trailing) + step / 2.0;
                assert_eq!(context_col_under(mid, step, trailing), Some(col));
            }
        }
        let zone = ContextTrailing::new(Some(14), 5);
        let gap = f64::from(14) * step + 2.0;
        assert_eq!(context_col_under(gap, step, zone), Some(13), "the leftover");
        assert_eq!(context_col_under(14.0 * step + 5.0, step, zone), Some(14));
        // A zone that fills the row has nothing before it to give the pixels to.
        let all = ContextTrailing::new(Some(0), 3);
        assert_eq!(context_col_under(1.0, step, all), None);
        assert_eq!(context_col_under(3.0, step, all), Some(0));
    }

    #[test]
    fn the_context_row_steps_by_the_small_advance() {
        // **The dock's two rows at two separate column steps.** The input row
        // is in the display font, the context row in the small face: more
        // letters fit in the same pixel strip. Since the small glyph stands on
        // the large slot's left edge the quad can stay large and no separate
        // draw call is born (`GlyphCell::size`).
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(10, 20, 8, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        let at = |col, row| Cell {
            col,
            row,
            ch: Some('x'),
            ..Cell::default()
        };
        frame.push_dock(at(0, 0));
        frame.push_dock(at(3, 0));
        frame.push_dock(at(0, 1));
        frame.push_dock(at(3, 1));

        let g = frame.dock_glyphs();
        // Both rows start from the left margin: the step is separate, **the
        // start is common**.
        assert_eq!(g[0].pos[0], g[2].pos[0], "rows start in other columns");
        // The input row advances at the display measure.
        assert_eq!(g[1].pos[0] - g[0].pos[0], 30.0, "input row's step");
        // The context row at the small measure.
        assert_eq!(g[3].pos[0] - g[2].pos[0], 24.0, "context row's step");
        // The point-size class is from **the same threshold** as the position:
        // the letter cannot be in one measure and its step in another.
        assert_eq!(g[1].size, SizeClass::Normal);
        assert_eq!(g[3].size, SizeClass::Small);

        // **The vertical arithmetic is untouched.** The band's height and the
        // rows' y both come from the large cell: the small letter stands on
        // the large row's baseline and the row does not shrink its own band.
        // So `dock_px`'s consumers (`split_into_grid`, the second viewport)
        // did not change at all.
        assert_eq!(
            g[2].pos[1] - g[0].pos[1],
            20.0 + dock_row_gap(GUTTER as f32)
        );
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(
            frame.dock_layout_px(),
            dock_px(
                DOCK_ROWS,
                CellMetrics::new(10, 20, 8, GUTTER, 1, 1.0).expect("metrics")
            ),
            "the small point size must not shorten the band"
        );

        // The grid **never** enters the small class: the only consumer is the dock's bottom row.
        frame.push(at(0, 1));
        assert_eq!(frame.glyphs()[0].size, SizeClass::Normal);
    }

    #[test]
    fn an_upload_button_fills_its_columns_on_the_context_row() {
        // The fill's edge is the button's column boundary — the
        // same columns as the mouse's hit range (`bt_core::transfer_button_at`),
        // at the context row's small step. The label's glyph is inside that range.
        let metrics = CellMetrics::new(10, 20, 8, GUTTER, 1, 1.0).expect("metrics");
        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.push_dock(Cell {
            col: 3,
            row: 1,
            ch: Some('C'),
            ..Cell::default()
        });
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(frame.dock_button_draws(0.0).count(), 0, "no button told");
        let button = DockButton {
            start: 2,
            end: 5,
            color: CURSOR,
            state: ButtonState::Hover,
        };
        frame.set_dock_buttons([None, Some(button)]);
        let draws: Vec<_> = frame.dock_button_draws(100.0).collect();
        assert_eq!(draws.len(), 2, "fill + border");
        let [fill, edge] = [draws[0], draws[1]];
        let glyph = frame.dock_glyphs()[0].pos;
        assert_eq!(
            fill.instance.pos,
            [glyph[0] - 8.0, glyph[1]],
            "left edge one column before the label"
        );
        assert_eq!(
            fill.instance.size,
            [24.0, 20.0],
            "three small columns, one row"
        );
        // The mouse's vertical range is the same band: the input block's top
        // (margin) + one input row + `context_row_offset`
        // (`BateriView::context_column`).
        assert_eq!(
            fill.instance.pos[1],
            (GUTTER as f32 + 20.0 + context_row_offset(1, metrics)).round(),
            "mouse and fill do not read the same row band"
        );
        assert_eq!(fill.instance.rgba[3], 0.34);
        assert_eq!(edge.instance.rgba[3], 0.7);
        assert_eq!(fill.shape[1], 0.0, "fill");
        assert_eq!(edge.shape[1], 1.0, "border at rule thickness");
        assert_eq!(fill.shape[0], frame.selection_radius());
        // The core is in window space: the quad is dock-local, the viewport is
        // `origin_y` lower.
        assert_eq!(fill.core[1], fill.instance.pos[1] + 100.0);
        assert_eq!(fill.core[2] - fill.core[0], 24.0);

        frame.set_dock_buttons([
            None,
            Some(DockButton {
                state: ButtonState::Idle,
                ..button
            }),
        ]);
        let idle: Vec<_> = frame.dock_button_draws(0.0).collect();
        assert!(
            idle[0].instance.rgba[3] < fill.instance.rgba[3],
            "darkens under the pointer"
        );
        // Opening clears them every frame.
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(frame.dock_button_draws(0.0).count(), 0);
    }

    #[test]
    fn stripes_stay_out_of_the_cell_count_and_survive_motion_frames() {
        // The real contract: the stripe does **not** enter
        // `bg`. Had it entered uncounted, `move_cursor`'s trimming would erase
        // it in every motion frame and the stripe would flicker as the caret
        // glides; had it been counted, the `cells=` token would also count
        // something that is not a cell and the smoke gate's meaning would drift.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(8, 16, 8, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push(bg_cell(0, 0));
        frame.push_block(block(0));
        push_settled(&mut frame, cursor(0, 0, true));

        assert_eq!(frame.bg_count(), 1, "stripe must not count as a cell");
        assert_eq!(frame.bg_instances().len(), 1, "caret leaked into bg");
        assert_eq!(frame.stripes().len(), 1);

        let stripes = frame.stripes().to_vec();
        for _ in 0..3 {
            move_cursor(
                &mut frame,
                cursor(5, 0, true),
                [4.5, 0.0],
                CURSOR,
                OPAQUE,
                true,
            );
            // The grid did not change, so the blocks' row ranges did not
            // change either: the stripe must stay as it was in a motion frame.
            assert_eq!(frame.stripes(), stripes, "motion frame moved the stripe");
            assert_eq!(frame.bg_count(), 1);
        }
    }

    /// A dock cell; the dock twin of the grid's [`bg_cell`].
    fn dock_cell(col: u16) -> Cell {
        Cell {
            col,
            row: 0,
            ch: Some('x'),
            fg: CURSOR,
            bg: Some(BG),
            ..Default::default()
        }
    }

    #[test]
    fn the_dock_keeps_its_own_lists_and_stays_out_of_the_counters() {
        // The dock's first contract: the dock lists do **not** enter `bg`.
        // Had they entered they would be tied to the grid's frame lifetime and
        // torn from their own viewport — the same rationale as the stripe
        // being a separate list, with a more visible symptom.
        // Not entering the counters is the second contract: `cells=8 glyphs=6
        // rules=15` is measured in the smoke run and its meaning must be
        // preserved bit for bit.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push(bg_cell(0, 0));
        push_settled(&mut frame, cursor(0, 0, true));
        frame.push_dock(dock_cell(0));
        frame.push_dock(Cell {
            underline: UnderlineStyle::Single,
            ..dock_cell(1)
        });
        frame.open_dock(BG, CURSOR, CURSOR, BAND);

        assert_eq!(frame.bg_count(), 1, "dock cell was counted");
        assert_eq!(frame.glyph_count(), 0, "dock glyph was counted");
        assert_eq!(frame.rule_count(), 0, "dock rule was counted");
        // The caret is **no longer in** `bg`: it has its own slot and the
        // encode draws it separately. Only the cell itself stays in the
        // background list.
        assert_eq!(frame.bg_instances().len(), 1, "caret leaked into bg");
        assert!(frame.grid_caret().is_some(), "caret not in grid slot");

        let (dock_bg, dock_glyphs, dock_rules) = (
            frame.dock_bg().to_vec(),
            frame.dock_glyphs().to_vec(),
            frame.dock_rules().to_vec(),
        );
        assert_eq!(dock_bg.len(), 2, "caret leaked into the dock background");
        assert_eq!(dock_glyphs.len(), 2);
        assert_eq!(dock_rules.len(), 1);

        for _ in 0..3 {
            move_cursor(
                &mut frame,
                cursor(5, 0, true),
                [4.5, 0.0],
                CURSOR,
                OPAQUE,
                true,
            );
            assert_eq!(frame.dock_bg(), dock_bg, "motion frame moved the dock");
            assert_eq!(frame.dock_glyphs(), dock_glyphs);
            assert_eq!(frame.dock_rules(), dock_rules);
            assert!(frame.dock().is_some(), "motion frame closed the surface");
        }

        // `clear` empties **all of it**: a preserved surface would hang in the
        // window of a session with no dock.
        frame.clear(grid(8, 16), CaretStyle::default());
        assert!(frame.dock().is_none());
        assert!(frame.dock_bg().is_empty());
        assert!(frame.dock_glyphs().is_empty());
        assert!(frame.dock_rules().is_empty());
        assert!(frame.grid_caret().is_none(), "clear kept the caret");
        assert!(frame.dock_caret(0.0).is_none());
    }

    #[test]
    fn the_dock_never_reads_the_origin() {
        // The exemption is **structural**: the dock lists are born dock-local
        // and never see the offset; what carries them onto the screen is the
        // second `setViewport`. It could not have been built with arithmetic —
        // `clear` zeroes the offset and `set_origin_rows` is called after the
        // sink, i.e. while the dock cells are being pushed the value is not yet
        // known. This test pins that independence on the CPU side; the pixel's
        // witness is in `renderer.rs`.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push_dock(dock_cell(1));
        let settled_bg = frame.dock_bg()[0];

        // The same frame, offset by two rows: the grid's cell slides, the
        // dock's does not.
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_origin_rows(2.0);
        frame.push_dock(dock_cell(1));
        assert_eq!(frame.dock_bg()[0], settled_bg, "dock took the offset");
        // The grid's caret sees the offset **in the same frame**: the claim
        // that the two are in separate spaces is proved only when both are asked.
        push_cursor(&mut frame, cursor(0, 0, true), [0.0, 2.0], CURSOR, OPAQUE);
        assert_eq!(
            frame.cursor_block().rect[1],
            2.0 * 16.0,
            "grid's caret is not at the screen row"
        );
    }

    /// A cell of a filled row; the band twin of the grid's [`bg_cell`].
    fn fill_cell(col: u16, row: u16) -> Cell {
        Cell {
            col,
            row,
            ch: Some('x'),
            fg: CURSOR,
            bg: Some(BG),
            ..Default::default()
        }
    }

    #[test]
    fn the_fill_keeps_its_own_lists_and_stays_out_of_the_counters() {
        // The sibling of the dock guard and the same two contracts: the
        // fill lists do **not** enter the grid's — had they entered they would
        // be drawn from the grid's space, i.e. on top of the content instead
        // of in the band's place — and they do not enter the counters either:
        // `cells=8 glyphs=6 rules=15` is measured in the smoke run and its
        // meaning must be preserved bit for bit.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push(bg_cell(0, 0));
        push_settled(&mut frame, cursor(0, 0, true));
        frame.set_fill_rows(2);
        frame.push_fill(fill_cell(0, 0));
        frame.push_fill(Cell {
            underline: UnderlineStyle::Single,
            ..fill_cell(1, 1)
        });

        assert_eq!(frame.bg_count(), 1, "fill cell was counted");
        assert_eq!(frame.glyph_count(), 0, "fill glyph was counted");
        assert_eq!(frame.rule_count(), 0, "fill rule was counted");
        assert_eq!(frame.bg_instances().len(), 1, "fill leaked into `bg`");

        let (fill_bg, fill_glyphs, fill_rules) = (
            frame.fill_bg().to_vec(),
            frame.fill_glyphs().to_vec(),
            frame.fill_rules().to_vec(),
        );
        assert_eq!(fill_bg.len(), 2);
        assert_eq!(fill_glyphs.len(), 2);
        assert_eq!(fill_rules.len(), 1);

        // A motion frame **keeps** the lists: the grid is not dirty, so the
        // band's cells are still valid too (the dock's precedent).
        for _ in 0..3 {
            move_cursor(
                &mut frame,
                cursor(5, 0, true),
                [4.5, 0.0],
                CURSOR,
                OPAQUE,
                true,
            );
            assert_eq!(frame.fill_bg(), fill_bg, "motion frame moved the band");
            assert_eq!(frame.fill_glyphs(), fill_glyphs);
            assert_eq!(frame.fill_rules(), fill_rules);
            assert_eq!(frame.fill_rows(), 2, "motion frame closed the band");
        }

        // `clear` empties **all of it**, the band's height included: a
        // preserved height would hang on screen in the first frame that turns
        // the fill off (Ctrl-L, a window with no dock) — and `fill_rows == 0`
        // is the very state in which the third viewport is not set up (the
        // rollback strip).
        frame.clear(grid(8, 16), CaretStyle::default());
        assert_eq!(frame.fill_rows(), 0, "clear did not release the band");
        assert!(frame.fill_bg().is_empty());
        assert!(frame.fill_glyphs().is_empty());
        assert!(frame.fill_rules().is_empty());
    }

    #[test]
    fn the_fill_band_rides_the_origin() {
        // **The CPU half.** The band stands above the offset and slides
        // **together with** the offset: the cells are born fill-local, what
        // carries them onto the screen is `origin_px − fill_px`, and that is
        // derived at read time. Had it been baked at push time the motion frame
        // — the lists are kept, only `origin_px` changes — would have frozen
        // the band in place. The pixel's witness is in `renderer.rs`.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_fill_rows(2);
        frame.push_fill(fill_cell(1, 0));
        let pushed = frame.fill_bg()[0];

        // With no offset the band's origin is negative: both rows overflow the
        // top of the window and Metal clips them (measured).
        assert_eq!(frame.fill_origin_px(), -32.0, "band did not slide");
        for rows in [3.0, 2.5, 1.0] {
            frame.set_origin_rows(rows);
            assert_eq!(
                frame.fill_origin_px(),
                rows * 16.0 - 32.0,
                "band's origin did not follow the offset"
            );
            // The cell itself does not move: what slides is the space itself.
            assert_eq!(frame.fill_bg()[0], pushed, "band took the offset");
        }
    }

    #[test]
    fn the_scroll_fraction_lowers_the_grid_by_whole_device_pixels() {
        // The scroll fraction draws the grid that much lower and,
        // like the pixel offset, lands on the **device grid** — a scroll
        // resting at half a pixel would blur all the text. The fraction is
        // rounded **separately** from the offset, because the caret is exempt
        // from the offset but not from the fraction and wants its own share on
        // its own
        // (`the_grid_caret_rides_the_fraction_and_the_dock_caret_does_not`).
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.set_scroll_frac(0.3);
        frame.set_origin_rows(0.0);
        assert_eq!(frame.origin_px(), 5.0, "fraction was not rounded to pixels");
        frame.set_origin_rows(2.0);
        assert_eq!(frame.origin_px(), 41.0, "fraction not added to offset");

        // A motion frame does not call `clear`: the fraction is kept and is
        // added again every time the offset is written.
        frame.set_origin_rows(1.0);
        assert_eq!(frame.origin_px(), 23.0, "motion frame dropped the fraction");

        // `clear` releases the fraction: the content frame restates it every
        // frame, and a frame that does not say draws on a whole row.
        frame.clear(grid(9, 18), CaretStyle::default());
        frame.set_origin_rows(2.0);
        assert_eq!(frame.origin_px(), 36.0, "clear kept the fraction");

        // The order is free: even if the fraction is written after the offset, in the sum.
        frame.set_scroll_frac(0.3);
        assert_eq!(frame.origin_px(), 41.0, "fraction depends on the order");

        // Rounding does not reach a full cell: a grid whose offset has not
        // changed cannot be drawn a row lower.
        frame.set_scroll_frac(0.99);
        assert_eq!(
            frame.origin_px(),
            36.0 + 17.0,
            "fraction was rounded up to a cell"
        );
    }

    #[test]
    fn a_grid_caret_pushed_into_the_dock_band_does_not_invert_the_dock() {
        // The caret of the last row, shifted by the fraction, can enter the
        // dock band and there, together with its letter, sits under the dock's
        // ground. The inversion rectangle goes to both glyph encodes: had it
        // not been clipped, the dock's letters in that column would be drawn in
        // the ground colour, invisible.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_top(64.0);
        frame.set_scroll_frac(0.5);
        frame.push_caret([0.0, 3.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        assert!(
            frame.grid_caret().is_some(),
            "the fraction handed the caret over to the dock"
        );
        let rect = frame.cursor_block().rect;
        assert_eq!(rect[1], 56.0);
        assert_eq!(rect[3], 64.0, "inversion overflowed into the dock band");
    }

    #[test]
    fn the_top_row_sits_above_the_band_and_rides_with_it() {
        // The row that closes the strip the fraction opens is at the
        // very top of the fill channel (fill-local `0`), with the band's rows
        // below it. The channel's height is `top_row + fill` and the band's
        // origin is derived from it, so the top row slides **together with**
        // the band and the grid. It does not enter the counters either:
        // `cells=`/`glyphs=`/`rules=` are the grid's witnesses.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_scroll_frac(0.25);
        // One top row, two band rows.
        frame.set_fill_rows(3);
        frame.push_fill(fill_cell(0, 0));
        frame.push_fill(fill_cell(0, 1));
        frame.push_fill(fill_cell(0, 2));
        frame.push_fill_block(block(0));

        assert_eq!(frame.bg_count(), 0, "top row was counted as a cell");
        assert_eq!(frame.glyph_count(), 0, "top row was counted as a glyph");
        assert_eq!(frame.rule_count(), 0, "top row was counted as a rule");

        for rows in [2.0, 1.5, 0.0] {
            frame.set_origin_rows(rows);
            let origin = frame.origin_px();
            assert_eq!(origin, (rows * 16.0).round() + 4.0);
            let band = frame.fill_origin_px();
            assert_eq!(band, origin - 48.0, "channel did not count the top row");
            // The places on screen: the top row is three rows above the grid,
            // the band's last row one row above — the gap between is zero.
            let top = band + frame.fill_bg()[0].pos[1];
            let last = band + frame.fill_bg()[2].pos[1];
            assert_eq!(top, origin - 48.0);
            assert_eq!(last + 16.0, origin, "band does not touch the grid");
        }
        // The top row's mark is also in the band's list, not in the grid's.
        assert_eq!(frame.fill_rules().len(), 1);
        assert!(
            frame.stripes().is_empty(),
            "top row's mark fell onto the grid"
        );
    }

    #[test]
    fn the_grid_caret_rides_the_fraction_and_the_dock_caret_does_not() {
        // **The fraction shifts the grid's whole world, the caret included.**
        // The caret is exempt from the offset (its target is a screen row) but
        // not from the fraction: had the caret stayed in place while the grid is
        // drawn that much lower, the block would cover part of its letter and a
        // strip of the row above, and the inversion would flip the wrong
        // pixels — the caret of `sleep 10` and half a row up on a trackpad.
        // The dock caret, however, is exempt from scrolling: the dock is a
        // separate surface.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_top(64.0);
        frame.set_scroll_frac(0.5);
        frame.set_origin_rows(0.0);
        frame.push(bg_cell(0, 2));
        frame.push_caret([0.0, 2.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        // The cell's place on screen: the position in the list + the viewport's origin.
        let cell_on_screen = frame.bg_instances()[0].pos[1] + frame.origin_px();
        assert_eq!(cell_on_screen, 40.0);
        assert_eq!(
            frame.grid_caret().expect("caret").pos[1] + frame.origin_px(),
            cell_on_screen,
            "caret detached from its letter"
        );
        assert_eq!(
            frame.cursor_block().rect[1],
            cell_on_screen,
            "inversion is not on top of the letter"
        );
        assert_eq!(frame.caret_core()[1], cell_on_screen);

        // The motion frame applies the same scroll too: the fraction stays in `Frame`.
        frame.move_caret([0.0, 2.0], TEXT, CURSOR, OPAQUE, true);
        assert_eq!(frame.cursor_block().rect[1], cell_on_screen);

        // Slot selection looks at the **unshifted** position: the fraction is
        // not a handover. The caret in the dock band does not budge.
        frame.move_caret([0.0, 4.0], TEXT, CURSOR, OPAQUE, true);
        let caret = frame.dock_caret(64.0).expect("caret not in dock slot");
        assert_eq!(caret.pos[1], 0.0, "dock caret shifted with the fraction");
        assert_eq!(frame.cursor_block().rect[1], 64.0);
    }

    /// The dock's selection in the grid's shape: a single row, all four
    /// corners rounded, a dock-local position (left margin + breathing room)
    /// and it does **not** enter the grid's list — the dock is exempt from
    /// the offset and is drawn in its own viewport.
    #[test]
    fn a_dock_selection_is_one_rounded_run_in_dock_space() {
        let mut frame = Frame::default();
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("non-zero cell");
        frame.clear(metrics, CaretStyle::default());
        frame.push_selection(&[], BG);
        frame.push_dock_selection(&[SelectionRun {
            row: 0,
            first: 3,
            last: 5,
        }]);
        assert!(frame.selection_instances().is_empty(), "leaked to grid");
        let [run] = frame.dock_selection_instances() else {
            panic!(
                "a single quad expected: {:?}",
                frame.dock_selection_instances()
            );
        };
        let pad = f32::from(GUTTER);
        assert_eq!(run.pos, [pad + 3.0 * 9.0, pad]);
        assert_eq!(run.size, [27.0, 18.0]);
        assert_eq!(run.rgba, [1.0; 4], "corners are not rounded");
        // The colour is the same uniform as the grid's.
        assert_eq!(frame.selection_rgba(), BG.to_array());
        // The content frame empties the list.
        frame.clear(metrics, CaretStyle::default());
        assert!(frame.dock_selection_instances().is_empty());
    }

    fn search_run(row: u16, first: u16, last: u16, current: bool, continues: bool) -> SearchRun {
        SearchRun {
            row,
            first,
            last,
            current,
            continues,
        }
    }

    /// A frame ready for the search drawing: 9×18 cells, the colours two distinct tones.
    fn search_frame() -> Frame {
        let mut frame = Frame::default();
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("non-zero cell");
        frame.clear(metrics, CaretStyle::default());
        frame
    }

    /// The search's corners are **per match**. Two separate matches on
    /// consecutive rows are two separate shapes — all four corners rounded, no
    /// concave fill —; when the same two runs are a single match's wrapping
    /// they fuse into one shape and the steps are closed with fills.
    #[test]
    fn search_corners_are_per_match() {
        let mut frame = search_frame();
        let red = LinearRgba::from_srgb(0xff, 0, 0);
        let green = LinearRgba::from_srgb(0, 0xff, 0);
        frame.push_search(
            &[
                search_run(0, 2, 4, false, false),
                search_run(1, 0, 6, false, false),
            ],
            red,
            green,
        );
        let separate = frame.search_match_instances();
        assert_eq!(separate.len(), 2, "a concave fill was born: {separate:?}");
        assert!(
            separate.iter().all(|part| part.rgba == [1.0; 4]),
            "two separate matches fused: {separate:?}"
        );
        assert_eq!(frame.search_match_rgba(), red.to_array());
        assert_eq!(frame.search_current_rgba(), green.to_array());

        let mut frame = search_frame();
        frame.push_search(
            &[
                search_run(0, 2, 4, false, false),
                search_run(1, 0, 6, false, true),
            ],
            red,
            green,
        );
        let wrapped = frame.search_match_instances();
        // The upper run's two bottom corners are concave: two fill pieces.
        assert_eq!(wrapped.len(), 4, "wrapped match did not fuse: {wrapped:?}");
        assert_eq!(
            wrapped[0].rgba,
            [1.0, 1.0, 0.0, 0.0],
            "the upper run's corners"
        );
        // The lower run overshoots the upper: its corners are outside the step, i.e. exposed.
        assert_eq!(wrapped[3].rgba, [1.0; 4], "the lower run's corners");
    }

    /// The next match can start on a higher row (the second on row 5 after a
    /// match wrapping onto 5–6): the list is not sorted, it is split by
    /// `continues`. The current match goes to its own list and both lists are
    /// emptied in the content frame.
    #[test]
    fn search_runs_split_by_match_and_role() {
        let mut frame = search_frame();
        let color = LinearRgba::from_srgb(0x80, 0x80, 0x80);
        frame.push_search(
            &[
                search_run(5, 3, 6, false, false),
                search_run(6, 0, 1, false, true),
                search_run(5, 8, 9, true, false),
            ],
            color,
            color,
        );
        let [upper, lower] = frame.search_match_instances() else {
            panic!("two pieces expected: {:?}", frame.search_match_instances());
        };
        // The wrapped match's two runs touch diagonally: they fuse but do not
        // overlap, all four corners exposed.
        assert_eq!((upper.rgba, lower.rgba), ([1.0; 4], [1.0; 4]));
        let [current] = frame.search_current_instances() else {
            panic!("one current piece: {:?}", frame.search_current_instances());
        };
        assert_eq!(current.pos, frame.pos(8, 5));
        assert_eq!(current.size, [18.0, 18.0]);
        assert_eq!(current.rgba, [1.0; 4]);
        assert!(frame.selection_instances().is_empty(), "selection leak");
        assert!(
            frame.fill_search_match_instances().is_empty(),
            "leaked into the band"
        );

        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("non-zero cell");
        frame.clear(metrics, CaretStyle::default());
        assert!(frame.search_match_instances().is_empty());
        assert!(frame.search_current_instances().is_empty());
    }

    /// The band's runs go to the band's lists, with a fill-local row; the
    /// grid's lists stay empty.
    #[test]
    fn fill_search_runs_stay_in_the_band() {
        let mut frame = search_frame();
        let color = LinearRgba::from_srgb(0x80, 0x80, 0x80);
        frame.set_fill_rows(2);
        frame.push_search(&[], color, color);
        frame.push_fill_search(&[
            search_run(0, 1, 2, false, false),
            search_run(1, 0, 0, true, false),
        ]);
        assert!(frame.search_match_instances().is_empty(), "leaked to grid");
        assert!(
            frame.search_current_instances().is_empty(),
            "leaked into the grid"
        );
        let [matched] = frame.fill_search_match_instances() else {
            panic!("{:?}", frame.fill_search_match_instances());
        };
        assert_eq!(matched.pos, frame.pos(1, 0));
        let [current] = frame.fill_search_current_instances() else {
            panic!("{:?}", frame.fill_search_current_instances());
        };
        assert_eq!(current.pos, frame.pos(0, 1));
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("non-zero cell");
        frame.clear(metrics, CaretStyle::default());
        assert!(frame.fill_search_match_instances().is_empty());
        assert!(frame.fill_search_current_instances().is_empty());
    }

    /// On a wrapped input the selection is one run per row: the second
    /// run is one cell lower — the input rows are adjacent, with no gap
    /// between them — and the corner decision looks at the neighbouring row
    /// like the grid's.
    #[test]
    fn a_dock_selection_across_rows_stacks_its_runs() {
        let mut frame = Frame::default();
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("non-zero cell");
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_rows(3);
        frame.push_dock_selection(&[
            SelectionRun {
                row: 0,
                first: 5,
                last: 9,
            },
            SelectionRun {
                row: 1,
                first: 2,
                last: 7,
            },
        ]);
        let runs: Vec<&Instance> = frame
            .dock_selection_instances()
            .iter()
            .filter(|part| part.size[1] == 18.0)
            .collect();
        let [top, bottom] = runs[..] else {
            panic!("two runs expected: {runs:?}");
        };
        assert_eq!(bottom.pos[1] - top.pos[1], 18.0, "rows are not adjacent");
        // A single-piece shape: the corners on the two runs' overlapping edge
        // are square (a concave step), the exposed ones are rounded.
        assert_eq!(top.rgba, [1.0, 1.0, 1.0, 0.0], "upper run");
        assert_eq!(bottom.rgba, [1.0, 0.0, 1.0, 1.0], "lower run");
    }

    #[test]
    fn the_dock_ground_spans_the_given_width() {
        // The width is an argument, because `Frame` does not know the width
        // of the touch: the lists are born from the cell grid, whereas the
        // surface must cover the **whole** window. The ground must be opaque —
        // during the slide the grid's overflowing bottom row stays under it.
        let mut frame = Frame::default();
        frame.clear(grid(9, 18), CaretStyle::default());
        // The top line's colour is a separate field: the line and the tone
        // are opened with separate colours so that if one took the other's
        // colour it would show.
        frame.open_dock(BG, SUCCESS, CURSOR, BAND);
        assert_eq!(frame.dock_layout_px(), 36.0, "rows not converted");

        let [ground, separator, _, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.pos, [0.0, 0.0], "ground not from margin");
        assert_eq!(ground.size, [500.0, 36.0]);
        assert_eq!(ground.rgba, BG.to_array());
        assert_eq!(ground.rgba[3], 1.0, "translucent ground shows overflow");
        // The separator is at the dock's **topmost** pixel: that is the boundary with the grid.
        assert_eq!(separator.pos, [0.0, 0.0]);
        assert_eq!(separator.size, [500.0, 1.0], "a point at @1x");
        assert_eq!(
            separator.rgba,
            SUCCESS.to_array(),
            "top line is the edge's colour"
        );
        // The context row's tone starts **between** the two rows and runs to
        // the surface's bottom, in its own colour — not the ground's, not the
        // edge's. Without a margin at this measure the row gap is zero, so it
        // starts exactly on the row boundary (where the line between the rows
        // used to be) and covers the context row, nothing above it.
        assert_eq!(tone.pos, [0.0, 18.0]);
        assert_eq!(tone.size, [500.0, 18.0]);
        assert_eq!(tone.rgba, BAND.to_array());
        assert_ne!(tone.rgba, ground.rgba, "the rows are not told apart");

        // While an upload runs the top line is a bar: its ground
        // in the empty track's colour, the part filling from the left
        // in the edge's colour; the tone keeps its own colour.
        frame.set_dock_progress(Some(2_500), BG);
        let [_, base, fill, tone] = frame.dock_ground(500.0);
        assert_eq!(base.size, [500.0, 1.0]);
        assert_eq!(base.rgba, BG.to_array(), "bar's ground is the empty track");
        assert_eq!(tone.rgba, BAND.to_array(), "the tone has no track");
        assert_eq!(fill.pos, [0.0, 0.0]);
        assert_eq!(fill.size, [125.0, 1.0]);
        assert_eq!(fill.rgba, SUCCESS.to_array(), "fill is the edge colour");
        // Opening resets every frame: the bar exists only in the frame it is told.
        frame.open_dock(BG, SUCCESS, CURSOR, BAND);
        let [_, base, fill, _] = frame.dock_ground(500.0);
        assert_eq!(base.rgba, SUCCESS.to_array());
        assert_eq!(fill.size[0], 0.0);

        // A frame without a dock gives no height: the second viewport is not set up.
        frame.clear(grid(9, 18), CaretStyle::default());
        assert_eq!(frame.dock_layout_px(), 0.0);
    }

    #[test]
    fn the_dock_breathes_above_and_below_its_rows() {
        // **Breathing room** (the user: "there is literally no
        // padding top"). There is margin above and below the two rows, and its
        // source is the left margin itself — no second design constant was
        // made up.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        // 2×18 + 2×GUTTER + 1×(2×GUTTER) = 36 + 14 + 14 = 64. The row gap is
        // **twice** the outer margin, because a line passes through its middle:
        // with one margin on each side of the line all four gaps come out equal.
        assert_eq!(frame.dock_layout_px(), 64.0, "margin not in height");

        // **The ground covers the margins too**: a rectangle short by the
        // margin would, during the slide, show the overflowing grid row exactly
        // in the breathing room.
        let [ground, separator, _, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.size, [500.0, 64.0]);
        // The context row's tone starts in the **middle** of the gap: margin 7,
        // cell 18, gap 14 → 7 + 18 + 14/2 = 32. Placed at a row's edge it
        // would stick to that row and look as if it belonged to it.
        assert_eq!(tone.pos, [0.0, 32.0]);
        // **The rhythm is equal — written pixel by pixel.** `pad` 7, cell 18,
        // gap 14. The boxes: top line [0,1], input [7,25], the tone's edge at
        // 32, context [39,57], bottom 64. The gaps around the rows are 7 (the
        // margin above the input), 7 (input to the edge), 7 (the edge to the
        // context row) and 7 (context row to the bottom). The old line
        // between the rows made the two middle ones 6 and 7 by its own pixel.
        assert_eq!(GUTTER, 7, "the pixel table above depends on this margin");
        let row1_top = f32::from(GUTTER) + 18.0 + dock_row_gap(f32::from(GUTTER));
        assert_eq!(row1_top, 39.0);
        assert_eq!(tone.pos[1] - (f32::from(GUTTER) + 18.0), 7.0);
        assert_eq!(row1_top - tone.pos[1], 7.0);
        assert_eq!(frame.dock_layout_px() - (row1_top + 18.0), 7.0);
        // …and the tone runs from there to the bottom edge, nothing more.
        assert_eq!(tone.size, [500.0, 64.0 - 32.0]);
        // The hairline is **above** the margin, at the top of the viewport:
        // that is the boundary with the grid, and putting the margin above it
        // would push the line into the grid.
        assert_eq!(separator.pos, [0.0, 0.0]);

        // The content starts below the margin: the first row is at y = margin.
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_dock(Cell {
            col: 0,
            row: 0,
            ch: Some('x'),
            ..Cell::default()
        });
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(
            frame.dock_glyphs()[0].pos[1],
            f32::from(GUTTER),
            "content did not go down to the margin"
        );
        // The second row is one cell lower, i.e. the margin is applied **once**.
        frame.clear(
            CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_dock(Cell {
            col: 0,
            row: 1,
            ch: Some('x'),
            ..Cell::default()
        });
        // The second row is one cell **plus the row gap** lower; the outer
        // margin is not applied to it once more.
        assert_eq!(
            frame.dock_glyphs()[0].pos[1],
            f32::from(GUTTER) + 18.0 + 2.0 * f32::from(GUTTER),
            "row gap or outer margin applied wrongly"
        );
    }

    #[test]
    fn the_dock_line_is_a_point_thick() {
        // A point, not a pixel: at @2x the line is two pixels tall — one
        // pixel read as faint on a Retina display. The wave and the woven
        // line's lit tip take the same thickness, or the swap to the resting
        // line would show.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(18, 36, 18, 14, 2, 2.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.open_dock(BG, SUCCESS, CURSOR, BAND);
        let [_, separator, _, tone] = frame.dock_ground(500.0);
        assert_eq!(separator.pos, [0.0, 0.0], "the top line left the edge");
        assert_eq!(separator.size, [500.0, 2.0]);
        // `pad` 14, cell 36, gap 28: the tone's edge is in the middle of the
        // gap, whole at @2x, so the two rows are equally far from it — 14
        // pixels each side.
        assert_eq!(tone.pos, [0.0, 64.0]);
        assert_eq!(tone.pos[1] - (14.0 + 36.0), 14.0);
        assert_eq!((14.0 + 36.0 + 28.0) - tone.pos[1], 14.0);
        // …and it runs to the bottom of the 14 + 36 + 28 + 36 + 14 layout.
        assert_eq!(tone.size[1], (14.0 + 36.0 + 28.0 + 36.0 + 14.0) - 64.0);

        frame.set_dock_progress(Some(2_500), BG);
        let [_, base, fill, _] = frame.dock_ground(500.0);
        assert_eq!(base.size[1], 2.0, "the upload bar's track");
        assert_eq!(fill.size[1], 2.0, "the upload bar's fill");
    }

    #[test]
    fn a_remote_dock_is_only_its_context_row() {
        // **Zero input rows**: the layout is only the context
        // row — small face, small step, no row gap above it (there is no input
        // row to separate) and the band is one row plus two outer margins. The
        // top line is at the top of the band and in the edge's colour; the
        // plate is the row's ground, and it casts nothing on the line being
        // typed right above it.
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_input_rows(Some(0));
        for col in 0..2 {
            frame.push_dock(Cell {
                col,
                row: 0,
                ch: Some('x'),
                ..Cell::default()
            });
        }
        let edge = bt_core::Theme::BATERI.info_linear();
        frame.open_dock(BG, edge, CURSOR, BAND);
        let band = 18.0 + 2.0 * f32::from(GUTTER);
        assert_eq!(frame.dock_layout_px(), band);
        assert_eq!(band_px(Some(0), metrics), band);
        let glyphs = frame.dock_glyphs();
        assert_eq!(glyphs[0].pos[1], f32::from(GUTTER), "gap was applied");
        assert_eq!(
            glyphs[0].size,
            SizeClass::Small,
            "context row was drawn large"
        );
        assert_eq!(
            glyphs[1].pos[0] - glyphs[0].pos[0],
            f32::from(metrics.context_cell_px()),
            "context row's step is the small face's advance"
        );
        let [ground, separator, _, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.size, [500.0, band]);
        assert_eq!(separator.pos, [0.0, 0.0]);
        assert_eq!(separator.rgba, edge.to_array());
        // No input row to part from: the plate itself is the row's ground —
        // the tone has no height — under the top line, which keeps its pixel
        // and its colour.
        assert_eq!(tone.size, [500.0, 0.0]);
        assert_eq!(ground.rgba, BG.to_array());
        frame.set_dock_depth(CURSOR, 0.5, Some(edge), 0.3);
        assert_eq!(
            frame.dock_shadows(100.0, 500.0),
            [None, None],
            "no shadow or glow on the grid's own input line"
        );
        // The first connection's row asks and waits on that row: its glow alone shows there,
        // never the shadow.
        frame.set_dock_glow_alone(true);
        let [shadow, glow] = frame.dock_shadows(100.0, 500.0);
        assert!(shadow.is_none(), "the shadow lies on the line being typed");
        assert_eq!(
            glow.expect("the row's light").instance.rgba,
            with_alpha(edge, 0.3)
        );
        // The tests' one-row dock without context stays under its old rule.
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_rows(1);
        frame.push_dock(Cell {
            col: 0,
            row: 0,
            ch: Some('x'),
            ..Cell::default()
        });
        assert_eq!(frame.dock_glyphs()[0].size, SizeClass::Normal);
    }

    #[test]
    fn no_band_opens_a_surface_of_zero_rows() {
        // **No band** (a program reading the keyboard itself): the layout has
        // no row, the settled band has no height, so neither the ground nor
        // the hairline nor the tone covers a pixel of the window; the surface
        // is still open and the mouse reads a zero-row input block, so a click
        // on the grid's bottom row is the grid's.
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        assert_eq!(band_px(None, metrics), 0.0);
        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_input_rows(None);
        let share = dock_px(DOCK_ROWS, metrics);
        // Settled: the excess is the whole share, negative.
        frame.set_dock_band(600.0, -share / 18.0);
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(frame.dock_layout_px(), 0.0);
        assert_eq!(frame.dock_band_px(), 0.0);
        let [ground, separator, fill, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.size, [500.0, 0.0]);
        // The top hairline sits on the band's top, i.e. at the window's bottom:
        // the band's viewport starts there, so it is below every pixel.
        assert_eq!(separator.pos, [0.0, 0.0]);
        assert_eq!(fill.size[0], 0.0, "no progress");
        assert_eq!(tone.size[1], 0.0, "the tone covers no pixel either");
        assert_eq!(frame.dock_hit(), Some((600.0 + f32::from(GUTTER), 0)));
        // The grid's origin is lower by the whole share.
        frame.set_origin_rows(5.0);
        assert_eq!(frame.origin_px(), 5.0 * 18.0 + share);
        // A spring overshooting past zero does not draw a negative band, and
        // the grid stops with it: its bottom does not leave the window.
        frame.set_dock_band(600.0, -share / 18.0 - 0.5);
        assert_eq!(frame.dock_band_px(), 0.0);
        assert_eq!(frame.dock_top_px, 600.0);
        assert_eq!(frame.origin_px(), 5.0 * 18.0 + share);
    }

    #[test]
    fn a_short_band_lowers_the_grid_by_its_excess_alone() {
        // @1x, 18 px cell: the share is two cells and four margins, the remote
        // band's drop one cell plus the row gap (two margins).
        let pad = f32::from(GUTTER);
        let share = dock_height(DOCK_ROWS, 18.0, pad);
        let remote = dock_height(2, 18.0, pad) - dock_height(1, 18.0, pad);
        assert_eq!((share, remote), (36.0 + 4.0 * pad, 18.0 + 2.0 * pad));
        // The grid's foot is not a term of the origin: a settled remote band
        // lowers the grid by its drop and nothing else, so the foot the rows
        // kept free under the grid comes down with it.
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_input_rows(Some(0));
        frame.set_dock_band(600.0, -remote / 18.0);
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        frame.set_origin_rows(5.0);
        assert_eq!(frame.origin_px(), 5.0 * 18.0 + remote);
        // The fade is where the foot is: what the rows leave above them once
        // the grid sits its foot above the share — `⌊(600 − 64 − 7 − 7) / 18⌋
        // = 29` rows, `600 − 64 − 7 − 29·18 = 7` px of fade.
        let foot = f32::from(metrics.grid_inset().foot);
        assert_eq!(foot, pad);
        let rows = ((600.0 - share - pad - foot) / 18.0) as u16;
        assert_eq!(rows, 29);
        assert_eq!(
            edge_drawn_px(ContentEdge::Fade, 600.0, DOCK_ROWS, rows, metrics),
            600.0 - share - foot - f32::from(rows) * 18.0
        );
        // A frame of its own moves the fade with it: no foot, a taller fade.
        let flush = metrics.with_grid_inset(crate::GridInset::ZERO);
        assert_eq!(
            edge_drawn_px(ContentEdge::Fade, 600.0, DOCK_ROWS, rows, flush),
            600.0 - share - f32::from(rows) * 18.0
        );
    }

    /// A cell of a dock with three input rows: `row` 0..3 input, 3 context.
    fn dock_row(row: u16) -> Cell {
        Cell {
            col: 0,
            row,
            ch: Some('x'),
            ..Cell::default()
        }
    }

    #[test]
    fn a_three_row_band_stacks_its_input_above_the_context_row() {
        // **The multi-row test hook** (`n = 3`): the band is `n` input rows
        // plus the context row; the input rows are adjacent, the gap and the
        // tone's edge only between the input block and the context row.
        // At @1x, 9×18 cells, margin 7: `4·18 + 2·7 + 14 = 100` px.
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        assert_eq!(band_px(Some(3), metrics), 100.0);
        // With one row it is the PTY share itself — the screen is bit for bit the same.
        assert_eq!(band_px(Some(1), metrics), dock_px(DOCK_ROWS, metrics));

        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_rows(4);
        for row in 0..4 {
            frame.push_dock(dock_row(row));
        }
        frame.set_dock_band(600.0, 2.0);
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        assert_eq!(frame.dock_layout_px(), 100.0);
        assert_eq!(
            frame.dock_band_px(),
            100.0,
            "the resting band diverged from the layout"
        );

        // The input rows are adjacent from below the margin; the context row
        // is below the gap and only it is in the small class.
        let ys: Vec<f32> = frame.dock_glyphs().iter().map(|g| g.pos[1]).collect();
        assert_eq!(ys, [7.0, 25.0, 43.0, 75.0]);
        let small: Vec<bool> = frame
            .dock_glyphs()
            .iter()
            .map(|g| g.size == SizeClass::Small)
            .collect();
        assert_eq!(small, [false, false, false, true]);
        // The context row is at the **bottom** of the band: only the outer margin below it.
        assert_eq!(frame.dock_layout_px() - (ys[3] + 18.0), 7.0);

        // The tone's edge below the input block, in the middle of the gap:
        // 7 + 3·18 + 14/2 = 68. Nothing between the input rows.
        let [ground, separator, _, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.size, [500.0, 100.0]);
        assert_eq!(separator.pos, [0.0, 0.0]);
        assert_eq!(tone.pos, [0.0, 68.0]);
        assert_eq!(tone.size, [500.0, 100.0 - 68.0]);
        assert!(tone.pos[1] > ys[2] + 18.0 && tone.pos[1] < ys[3]);

        // The geometry that goes to the mouse: the input block's top
        // (600 − 100 + 7) and three rows.
        assert_eq!(frame.dock_hit(), Some((507.0, 3)));
        assert_eq!(
            frame.dock_plate_px(),
            Some(507.0 - f32::from(GUTTER)),
            "the plate begins over the room above the text"
        );
    }

    #[test]
    fn a_growing_band_keeps_its_rows_and_tone_on_the_bottom() {
        // **Bottom-anchored**: while the band is halfway (excess
        // targeting 2, now 0.5) the ground and the top hairline are at the
        // animation's height, the cells and the tone's edge at the
        // layout's — the text stays in place, only the band's top rises. The
        // grid's origin is higher by the band's excess.
        let metrics = CellMetrics::new(9, 18, 9, GUTTER, 1, 1.0).expect("metrics");
        let mut frame = Frame::default();
        frame.clear(metrics, CaretStyle::default());
        frame.set_dock_rows(4);
        frame.set_origin_rows(5.0);
        frame.set_dock_band(600.0, 0.5);
        frame.open_dock(BG, CURSOR, CURSOR, BAND);
        // The PTY share 64 + the rounded pixels of half a row, 9.
        assert_eq!(frame.dock_band_px(), 73.0);
        assert_eq!(frame.origin_px(), 5.0 * 18.0 - 9.0);
        let [ground, _, _, tone] = frame.dock_ground(500.0);
        assert_eq!(ground.size, [500.0, 73.0]);
        // In window space the edge is at the same pixel as in the layout: the
        // band's viewport is at `600 − 73`, the layout's at `600 − 100`.
        assert_eq!(600.0 - 73.0 + tone.pos[1], 600.0 - 100.0 + 68.0);
        // …and the tone still ends on the band's bottom, whatever the height.
        assert_eq!(tone.pos[1] + tone.size[1], 73.0);
        // A band still shorter than the gap's middle keeps the tone under the
        // top hairline instead of over it: the tone is drawn last and opaque.
        frame.set_dock_band(600.0, -3.0);
        let [ground, line, _, tone] = frame.dock_ground(500.0);
        assert_eq!(tone.pos[1], line.size[1]);
        assert_eq!(tone.size[1], ground.size[1] - line.size[1]);
    }

    #[test]
    fn the_caret_picks_its_slot_from_the_dock_band() {
        // **One caret, two slots.** The block must be drawn after the ground
        // of the surface it will stand on but before its glyphs; had it stayed
        // in the grid, the dock's opaque ground would cover it, and had it
        // stayed in the dock it would paint the grid's letter. The criterion
        // is **overlap**, not the centre: so that no half-clipped block is seen
        // in the handover frames, a caret that touches the band rounds down,
        // not up.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_top(64.0);

        // Fully above the band: the grid's slot.
        frame.push_caret([3.0, 2.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        assert!(
            frame.grid_caret().is_some(),
            "caret did not fall into the grid slot"
        );
        assert!(frame.dock_caret(64.0).is_none(), "caret is in both slots");

        // The moment it **touches** the band the dock's slot — even if half of it is still on the grid.
        frame.move_caret([3.0, 3.5], TEXT, CURSOR, OPAQUE, true);
        assert!(frame.grid_caret().is_none(), "old slot was not cleared");
        let caret = frame.dock_caret(64.0).expect("caret not in dock slot");
        // The instance is born in window space (y = 3.5 × 16 = 56) and the dock
        // viewport starts at 64: the difference is **negative**, i.e. the caret
        // is drawn above the band. The frame in the middle of the handover is
        // exactly this.
        assert_eq!(caret.pos[1], -8.0, "dock-local translation is wrong");

        // **The `f32` error of a fractional band excess is not a handover**
        // even if the last row's bottom edge exceeds the band's top by
        // an epsilon, it stays on the grid.
        frame.move_caret([3.0, 3.000_001], TEXT, CURSOR, OPAQUE, true);
        assert!(frame.grid_caret().is_some(), "epsilon moved caret");

        // `clear` zeroes the band too: in the next frame with no dock the
        // caret must again fall into the grid's slot.
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push_caret([3.0, 40.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        assert!(
            frame.grid_caret().is_some(),
            "caret fell into the dock slot in a frame without a dock"
        );
    }

    #[test]
    fn caret_shapes_narrow_both_rectangles() {
        // **The two narrow together** and this is a requirement: had the
        // painted quad and the inversion rectangle diverged, the letter under
        // a thin bar would be inverted across the whole cell — which is exactly
        // what would have happened on the first write.
        //
        // The thickness is from `CellMetrics::rule_px`; here 2.
        let mut frame = Frame::default();
        let metrics = CellMetrics::new(10, 20, 10, 0, 2, 1.0).expect("metrics");

        frame.clear(metrics, CaretStyle::default());
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Block, true);
        let block = frame.grid_caret().expect("no caret");
        assert_eq!((block.pos, block.size), ([10.0, 20.0], [10.0, 20.0]));
        assert_eq!(frame.cursor_block().rect, [10.0, 20.0, 20.0, 40.0]);

        // The underline is at the **bottom** of the cell: 20 + 20 − 2.
        frame.clear(metrics, CaretStyle::default());
        frame.push_caret(
            [1.0, 1.0],
            TEXT,
            CURSOR,
            OPAQUE,
            CaretShape::Underline,
            true,
        );
        let under = frame.grid_caret().expect("no caret");
        assert_eq!((under.pos, under.size), ([10.0, 38.0], [10.0, 2.0]));
        assert_eq!(frame.cursor_block().rect, [10.0, 38.0, 20.0, 40.0]);

        // The vertical bar is at the left of the cell and full height.
        frame.clear(metrics, CaretStyle::default());
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Beam, true);
        let beam = frame.grid_caret().expect("no caret");
        assert_eq!((beam.pos, beam.size), ([10.0, 20.0], [2.0, 20.0]));
        assert_eq!(frame.cursor_block().rect, [10.0, 20.0, 12.0, 40.0]);
    }

    #[test]
    fn caret_geometry_survives_a_zero_cell() {
        // `Frame::default()`'s cell is `(0.0, 0.0)` and the old
        // `rule.clamp(1.0, 0.0)` **panicked** because `min > max`.
        // In debug `push_caret`'s own
        // `debug_assert` fires first, but `f32::clamp`'s assert exists **in
        // release too** — i.e. in a release build it would kill a window. The
        // geometry is tested directly, because the way to reach `push_caret`
        // in that state is closed in debug.
        let (pos, size) = caret_painted_rect([0.0, 0.0], (0.0, 0.0), CaretShape::Beam, 1.0);
        assert_eq!((pos, size), ([0.0, 0.0], [0.0, 0.0]));
        let (_, size) = caret_painted_rect([0.0, 0.0], (0.0, 0.0), CaretShape::Underline, 1.0);
        assert_eq!(size, [0.0, 0.0]);
    }

    #[test]
    fn the_caret_is_at_least_one_pixel_thick() {
        // Even if the rule metric comes out zero the thin caret stays visible.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(10, 20, 10, 0, 0, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_caret([0.0, 0.0], TEXT, CURSOR, OPAQUE, CaretShape::Beam, true);
        assert_eq!(frame.grid_caret().expect("caret").size, [1.0, 20.0]);
    }

    #[test]
    fn a_motion_frame_keeps_the_caret_shape() {
        // A motion frame never goes to `bt-core`, so it does not know the
        // shape. Had the field not been in `Frame`, a beam would turn back
        // into a block on the first blink-off — blink goes
        // through exactly this path.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(10, 20, 10, 0, 2, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.push_caret([1.0, 1.0], TEXT, CURSOR, OPAQUE, CaretShape::Beam, true);
        frame.move_caret([2.0, 1.0], TEXT, CURSOR, OPAQUE, true);
        let moved = frame.grid_caret().expect("no caret");
        assert_eq!(moved.size, [2.0, 20.0], "motion frame swallowed the shape");
    }

    #[test]
    fn an_underline_caret_still_moves_to_the_dock_slot() {
        // **The place of the narrowing.** Slot selection looks at the cell's
        // **footprint**; had the narrowing been done before it, the underline
        // caret (2 pixels high) would stay above the band and fall into the
        // grid slot — the dock's opaque ground would cover it.
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(8, 16, 8, 0, 1, 1.0).expect("metrics"),
            CaretStyle::default(),
        );
        frame.set_dock_top(64.0);
        frame.push_caret(
            [3.0, 3.5],
            TEXT,
            CURSOR,
            OPAQUE,
            CaretShape::Underline,
            true,
        );
        assert!(
            frame.grid_caret().is_none(),
            "underline caret stayed in the grid slot"
        );
        assert!(
            frame.dock_caret(64.0).is_some(),
            "underline caret did not move to the dock slot"
        );
    }

    #[test]
    fn inkless_cell_yields_background_without_glyph() {
        // This is the line that separates `cells=K` from `glyphs=G`:
        // `" bateri "` is eight cells with a background but six glyphs. Had the
        // two been read from a single counter the smoke gate would never have
        // asked one of them.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push(bg_cell(0, 0)); // inkless
        frame.push(Cell {
            col: 1,
            row: 0,
            ch: Some('b'),
            fg: CURSOR,
            bg: Some(BG),
            ..Default::default()
        });
        // A cell with no background but with ink: only into the glyph list.
        frame.push(Cell {
            col: 2,
            row: 0,
            ch: Some('a'),
            fg: CURSOR,
            bg: None,
            ..Default::default()
        });

        assert_eq!(frame.bg_count(), 2);
        assert_eq!(frame.glyph_count(), 2);
        assert_eq!(
            frame.glyphs()[1],
            GlyphCell {
                pos: [16.0, 0.0],
                ch: 'a',
                face: Face::Regular,
                size: SizeClass::Normal,
                rgba: CURSOR.to_array(),
                wide: false,
                cluster: None,
                col: 2,
                row: 0,
                glyph: None,
                continues: false,
            }
        );

        frame.clear(grid(8, 16), CaretStyle::default());
        assert_eq!(frame.glyph_count(), 0);
    }

    #[test]
    fn cell_yields_up_to_two_rules() {
        // Five claims, all five can silently break: a cell with no rule
        // produces no rule, an underlined **inkless** cell does (`ch: None`
        // does not drop the rule), the underline colour comes from SGR 58, the
        // strikeout always from the foreground, the two can meet in the same
        // cell — and `clear` empties the rule list too (all three lists must
        // be zeroed in the same call).
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());

        frame.push(bg_cell(0, 0));
        assert_eq!(frame.rule_count(), 0, "cell with no rule produced a rule");

        let red = LinearRgba::from_srgb(0xff, 0x00, 0x00);
        frame.push(Cell {
            col: 1,
            row: 0,
            fg: CURSOR,
            underline: UnderlineStyle::Curl,
            underline_color: Some(red),
            strikeout: true,
            ..Default::default()
        });

        assert_eq!(frame.rule_count(), 2);
        assert_eq!(frame.glyph_count(), 0, "rule cell produced no ink");
        assert_eq!(
            frame.rules(),
            [
                RuleCell {
                    pos: [8.0, 0.0],
                    kind: RuleKind::Curl,
                    rgba: red.to_array(),
                },
                RuleCell {
                    pos: [8.0, 0.0],
                    kind: RuleKind::Strike,
                    rgba: CURSOR.to_array(),
                },
            ]
        );

        frame.clear(grid(8, 16), CaretStyle::default());
        assert_eq!(frame.rule_count(), 0);
    }

    /// A cell with a glyph on the dock's input row.
    fn typed_cell(col: u16, ch: char) -> Cell {
        Cell {
            col,
            row: 0,
            ch: Some(ch),
            fg: CURSOR,
            ..Default::default()
        }
    }

    fn fx(cell: Cell, kind: Kind) -> Fx {
        Fx {
            cell,
            kind,
            effect: 1,
            t: 0.5,
            seed: 0.0,
            glyph: None,
        }
    }

    #[test]
    fn an_arriving_glyph_is_drawn_by_its_effect_not_twice() {
        // Had `fade` faded in on top of the static glyph nothing would be
        // visible: the in-flight arrival's static glyph is removed from the
        // list to be drawn, but not from `dock_glyphs` itself — a motion frame
        // does not re-push the dock and when the effect ends the static glyph
        // must come back.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push_dock(typed_cell(2, 'l'));
        frame.push_dock(typed_cell(3, 's'));
        frame.set_dock_fx(
            [fx(typed_cell(3, 's'), Kind::Arrival)],
            &Clusters::default(),
            CURSOR,
        );
        let shown: Vec<char> = frame.dock_glyphs().iter().map(|g| g.ch).collect();
        assert_eq!(shown, ['l']);
        assert_eq!(frame.dock_arrivals().len(), 1);
        assert_eq!(frame.dock_arrivals()[0].glyph, frame.dock_glyphs[1]);
        // The effect ended (motion frame, the list empty): the static glyph
        // comes back without the dock being re-pushed.
        frame.set_dock_fx([], &Clusters::default(), CURSOR);
        let shown: Vec<char> = frame.dock_glyphs().iter().map(|g| g.ch).collect();
        assert_eq!(shown, ['l', 's']);
    }

    #[test]
    fn an_arrival_wears_the_static_glyphs_current_color() {
        // The highlight can change in flight (`l` was written red, and when
        // `s` arrived `ls` turned green): the arrival must carry the colour of
        // the static glyph it hides, not of the moment it was written,
        // otherwise the effect ends in the old colour and jumps to the new.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        let recolored = LinearRgba::from_srgb(0x20, 0xc0, 0x40);
        let now = Cell {
            fg: recolored,
            ..typed_cell(2, 'l')
        };
        frame.push_dock(now);
        frame.set_dock_fx(
            [fx(typed_cell(2, 'l'), Kind::Arrival)],
            &Clusters::default(),
            CURSOR,
        );
        assert_eq!(frame.dock_arrivals().len(), 1);
        assert_eq!(frame.dock_arrivals()[0].glyph.rgba, recolored.to_array());
    }

    #[test]
    fn a_clustered_ghost_outlives_the_dock_table() {
        // The ghost's cell points into the dock's frame table and
        // that table is cleared in the next content frame; the effect copies
        // the string into its own table, and `Frame` into the ghost list's
        // table.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        let mut dock = Clusters::default();
        let ghost = Cell {
            wide: true,
            cluster: dock.push("🇹🇷"),
            ..typed_cell(4, '🇹')
        };
        let mut glyph_fx = GlyphFx::default();
        glyph_fx.apply(
            bt_core::DockEdit::Erase {
                row: 0,
                col: 4,
                ghosts: [ghost].into_iter().collect(),
                shift: 0,
            },
            crate::motion::Motion::default(),
            1,
            &dock,
        );
        dock.clear();
        dock.push("başka");
        for _ in 0..2 {
            // The second round is a motion frame: the table is rebuilt on every write.
            frame.set_dock_fx(glyph_fx.iter(), glyph_fx.clusters(), CURSOR);
            let ghosts = frame.dock_ghosts();
            assert_eq!(ghosts.len(), 1);
            let text = ghosts[0]
                .glyph
                .cluster
                .and_then(|id| frame.fx_clusters().get(id));
            assert_eq!(text, Some("🇹🇷"));
        }
    }

    #[test]
    fn an_arrival_without_its_static_glyph_finishes() {
        // An arrival whose static glyph cannot be found finishes: a letter
        // that is not on the line must not appear. Ghosts are not asked — they
        // have no static glyph to begin with.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.push_dock(typed_cell(2, 'l'));
        let mut glyph_fx = GlyphFx::default();
        let motion = crate::motion::Motion::default();
        let rows = 1;
        for edit in [
            bt_core::DockEdit::Arrive {
                row: 0,
                col: 2,
                cells: [typed_cell(2, 'l')].into_iter().collect(),
                shift: 0,
            },
            bt_core::DockEdit::Erase {
                row: 0,
                col: 5,
                ghosts: [typed_cell(5, 'q')].into_iter().collect(),
                shift: 0,
            },
            // Wrong character: the column holds but `x` is not there.
            bt_core::DockEdit::Arrive {
                row: 0,
                col: 6,
                cells: [typed_cell(6, 'x')].into_iter().collect(),
                shift: 0,
            },
        ] {
            glyph_fx.apply(edit, motion, rows, &Clusters::default());
        }
        frame.suppress_dock(&mut glyph_fx);
        let left: Vec<(u16, Kind)> = glyph_fx.iter().map(|fx| (fx.cell.col, fx.kind)).collect();
        assert_eq!(left, [(2, Kind::Arrival), (5, Kind::Ghost)]);
        frame.set_dock_fx(glyph_fx.iter(), glyph_fx.clusters(), CURSOR);
        assert_eq!(frame.dock_ghosts().len(), 1);
        assert_eq!(frame.dock_arrivals().len(), 1);
        assert!(
            frame.dock_glyphs().is_empty(),
            "arrival's static glyph was drawn twice"
        );
    }

    #[test]
    fn the_effects_live_and_die_with_the_content_frame() {
        // In a frame with no dock (alternate screen) the previous frame's
        // ghost must not hang on.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_fx(
            [fx(typed_cell(3, 's'), Kind::Ghost)],
            &Clusters::default(),
            CURSOR,
        );
        assert_eq!(frame.dock_ghosts().len(), 1);
        frame.clear(grid(8, 16), CaretStyle::default());
        assert!(frame.dock_ghosts().is_empty() && frame.dock_arrivals().is_empty());
    }

    #[test]
    fn sgr_flags_translate_to_four_faces() {
        // This is the translation's only place, and when two of the four arms
        // get mixed the symptom is "italic text is drawn bold" — no counter
        // sees it.
        assert_eq!(face(false, false), Face::Regular);
        assert_eq!(face(true, false), Face::Bold);
        assert_eq!(face(false, true), Face::Italic);
        assert_eq!(face(true, true), Face::BoldItalic);
    }

    // **The dock's arrival scene** (`crate::arrival`): what it does to the
    // frame's lists, with the scene taken from the real calendar.

    /// The scene `since` seconds after a prompt that came with `columns` of
    /// context text; `waiting` → the scene before any prompt.
    fn scene_at(since: f64, columns: u16, waiting: bool) -> Scene {
        use crate::arrival::Arrival;
        let mut arrival = Arrival::new(bt_core::DockArrival::Type, 100.0, false);
        if !waiting {
            arrival.advance(101.2, true);
            arrival.arrive(101.2, true);
            arrival.note_letters(columns);
        }
        arrival.advance(101.2 + since, true);
        arrival.scene().expect("the scene is still armed")
    }

    fn context_cell(col: u16, ch: char) -> Cell {
        Cell {
            row: 1,
            ..typed_cell(col, ch)
        }
    }

    /// A dock of one input row (`ls` typed) and the context row `~/src|main`,
    /// with the prompt's ›.
    fn arriving_dock() -> Frame {
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_input_rows(Some(1));
        frame.push_dock(typed_cell(2, 'l'));
        frame.push_dock(typed_cell(3, 's'));
        for (col, ch) in (0u16..).zip("~/src|main".chars()) {
            frame.push_dock(context_cell(col, ch));
        }
        frame.push_dock_sigil(CURSOR);
        frame.open_dock(BG, SUCCESS, CURSOR, BAND);
        frame
    }

    fn arrive(frame: &mut Frame, scene: Option<Scene>) {
        frame.set_dock_scene(scene, 6.0);
        frame.set_dock_fx(std::iter::empty(), &Clusters::default(), CURSOR);
    }

    #[test]
    fn a_waiting_scene_hides_the_context_row_and_the_chevron() {
        let mut frame = arriving_dock();
        let chevron_free = frame.dock_rules().len() - 1;
        arrive(&mut frame, Some(scene_at(0.5, 0, true)));
        let shown: Vec<char> = frame.dock_glyphs().iter().map(|glyph| glyph.ch).collect();
        assert_eq!(shown, ['l', 's'], "only the input row is left");
        assert_eq!(frame.dock_rules().len(), chevron_free, "the › is not drawn");
        assert!(frame.dock_arrivals().is_empty(), "nothing is coming in yet");
        assert_eq!(frame.dock_letter_span(), 10);
    }

    #[test]
    fn a_playing_scene_draws_each_context_letter_once() {
        // At every moment a context letter is exactly one of: not yet there,
        // coming in as an effect, or the static glyph. Twice would be the
        // doubled letter a missing `hidden` entry makes; none would be a hole.
        // Ten columns of text: the scene is over at 0.44 s.
        for since in [0.0, 0.1, 0.2, 0.25, 0.3, 0.35, 0.4] {
            let mut frame = arriving_dock();
            arrive(&mut frame, Some(scene_at(since, 10, false)));
            let scene = scene_at(since, 10, false);
            for (col, ch) in (0u16..).zip("~/src|main".chars()) {
                let t = scene.letter(col);
                let still = frame
                    .dock_glyphs()
                    .iter()
                    .filter(|glyph| glyph.ch == ch && glyph.pos[1] > 0.0)
                    .count();
                let flying = frame
                    .dock_arrivals()
                    .iter()
                    .filter(|fx| fx.rule.is_none() && fx.glyph.ch == ch)
                    .count();
                let letters = "~/src|main".chars().filter(|&c| c == ch).count();
                assert!(
                    still + flying <= letters,
                    "{since}: '{ch}' drawn {still}+{flying} times"
                );
                if t >= 1.0 {
                    assert!(still >= 1, "{since}: '{ch}' is settled but not static");
                }
            }
            // The input row never goes anywhere.
            assert!(
                frame
                    .dock_glyphs()
                    .iter()
                    .filter(|glyph| "ls".contains(glyph.ch))
                    .count()
                    >= 2,
                "{since}: the input row was touched"
            );
            let in_effects = frame
                .dock_arrivals()
                .iter()
                .filter(|fx| fx.rule.is_none())
                .count();
            let static_context = frame.dock_glyphs().len() - 2;
            let hidden = 10 - in_effects - static_context;
            let expected_hidden = (0u16..10).filter(|&col| scene.letter(col) <= 0.0).count();
            assert_eq!(hidden, expected_hidden, "{since}");
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "before the effects")]
    fn a_chevron_pushed_after_the_effects_is_refused_where_the_scene_would_miss_it() {
        // The content frame wrote the effects first once, and the › stayed on
        // screen through the whole wait: the scene finds only a mark that is
        // already pushed. The order is now an assertion, not a convention.
        let mut frame = Frame::default();
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_input_rows(Some(1));
        frame.set_dock_scene(Some(scene_at(0.5, 0, true)), 0.0);
        frame.set_dock_fx(std::iter::empty(), &Clusters::default(), CURSOR);
        frame.push_dock_sigil(CURSOR);
    }

    #[test]
    fn a_new_content_frame_may_push_the_chevron_again() {
        let mut frame = arriving_dock();
        arrive(&mut frame, Some(scene_at(0.5, 0, true)));
        frame.clear(grid(8, 16), CaretStyle::default());
        frame.set_dock_input_rows(Some(1));
        frame.push_dock_sigil(CURSOR);
        arrive(&mut frame, None);
        assert_eq!(frame.dock_rules().len(), 1);
    }

    #[test]
    fn the_chevron_comes_in_as_a_rule_effect_and_then_is_the_static_rule() {
        let mut frame = arriving_dock();
        arrive(&mut frame, Some(scene_at(0.2, 10, false)));
        let scene = scene_at(0.2, 10, false);
        assert!(
            scene.mark > 0.0 && scene.mark < 1.0,
            "the scene was not set up"
        );
        let chevron: Vec<_> = frame
            .dock_arrivals()
            .iter()
            .filter(|fx| fx.rule.is_some())
            .collect();
        assert_eq!(chevron.len(), 1);
        assert_eq!(chevron[0].rule, Some(RuleKind::Chevron));
        assert_eq!(chevron[0].t, scene.mark);
        assert_eq!(chevron[0].effect, crate::arrival::Entrance::Pop.fx_id());
        assert_eq!(chevron[0].glyph.pos, frame.dock_pos(0, 0));
        assert!(frame.dock_rules().is_empty(), "the static › was drawn too");
        // The scene is over: the static rule is back and nothing else is.
        arrive(&mut frame, None);
        assert_eq!(frame.dock_rules().len(), 1);
        assert!(frame.dock_arrivals().is_empty());
        assert_eq!(frame.dock_glyphs().len(), 12, "every glyph is static again");
    }

    #[test]
    fn without_a_scene_the_dock_is_the_one_that_was_pushed() {
        let mut plain = arriving_dock();
        plain.set_dock_fx(std::iter::empty(), &Clusters::default(), CURSOR);
        let mut after = arriving_dock();
        arrive(&mut after, Some(scene_at(0.1, 10, false)));
        arrive(&mut after, None);
        assert_eq!(after.dock_glyphs(), plain.dock_glyphs());
        assert_eq!(after.dock_rules(), plain.dock_rules());
        assert_eq!(after.dock_ground(500.0), plain.dock_ground(500.0));
        assert_eq!(after.dock_rise_px(), 0.0);
    }

    #[test]
    fn the_scene_composes_with_a_typing_arrival_on_the_input_row() {
        // A letter typed during the scene is an effect of the same lists: both
        // hide their own static glyphs and neither takes the other's.
        let mut frame = arriving_dock();
        frame.set_dock_scene(Some(scene_at(0.3, 10, false)), 0.0);
        frame.set_dock_fx(
            [fx(typed_cell(3, 's'), Kind::Arrival)],
            &Clusters::default(),
            CURSOR,
        );
        let still: Vec<char> = frame
            .dock_glyphs()
            .iter()
            .filter(|glyph| glyph.pos[1] < frame.dock_pos(0, 1)[1])
            .map(|glyph| glyph.ch)
            .collect();
        assert_eq!(still, ['l'], "the typed letter is an effect, not both");
        assert!(
            frame
                .dock_arrivals()
                .iter()
                .any(|fx| fx.glyph.ch == 's' && fx.rule.is_none())
        );
    }

    #[test]
    fn the_scene_shapes_the_ground_and_the_lines() {
        let mut frame = arriving_dock();
        let plain = frame.dock_ground(500.0);
        // Before the prompt the surface is not there.
        arrive(&mut frame, Some(scene_at(0.5, 0, true)));
        let waiting = frame.dock_ground(500.0);
        assert_eq!(waiting[0].rgba[3], 0.0, "the ground is transparent");
        assert_eq!(waiting[1].size[0], 0.0, "no top line yet");
        assert_eq!(waiting[3].size[0], 0.0, "no tone yet");
        assert_eq!(waiting[0].size, plain[0].size, "its place does not change");
        // Part-way the line and the tone have drawn part of their width, the
        // tone later than the line, and the ground has faded in part.
        arrive(&mut frame, Some(scene_at(0.1, 10, false)));
        let partway = frame.dock_ground(500.0);
        assert!(partway[0].rgba[3] > 0.0 && partway[0].rgba[3] < 1.0);
        assert!(partway[1].size[0] > 0.0 && partway[1].size[0] < 500.0);
        assert!(
            partway[3].size[0] <= partway[1].size[0],
            "the line leads the tone"
        );
        assert_eq!(
            partway[1].size[0].fract(),
            0.0,
            "an edge on the device grid"
        );
        // Over: the surface is today's, bit for bit.
        arrive(&mut frame, None);
        assert_eq!(frame.dock_ground(500.0), plain);
    }

    /// A ripple scene: `since` seconds after a prompt at 1.2 s with ten
    /// columns of text, or — `waiting` — `since` seconds after birth.
    fn ripple_at(since: f64, waiting: bool) -> Scene {
        use crate::arrival::Arrival;
        let mut arrival = Arrival::new(bt_core::DockArrival::Ripple, 100.0, false);
        if waiting {
            arrival.advance(100.0 + since, true);
        } else {
            arrival.advance(101.2, true);
            arrival.arrive(101.2, true);
            arrival.note_letters(10);
            arrival.advance(101.2 + since, true);
        }
        arrival.scene().expect("the scene is still armed")
    }

    /// The dock at 2x with a ripple scene written, quiet tone `QUIET`.
    fn rippling_dock(scene: Option<Scene>) -> Frame {
        let mut frame = Frame::default();
        frame.clear(
            CellMetrics::new(8, 16, 8, 6, 1, 2.0).expect("non-zero cell"),
            CaretStyle::default(),
        );
        frame.set_dock_input_rows(Some(1));
        frame.push_dock(typed_cell(2, 'l'));
        for (col, ch) in (0u16..).zip("~/src|main".chars()) {
            frame.push_dock(context_cell(col, ch));
        }
        frame.push_dock_sigil(CURSOR);
        frame.open_dock(BG, SUCCESS, CURSOR, BAND);
        frame.set_dock_quiet(QUIET);
        arrive(&mut frame, scene);
        frame
    }

    const QUIET: LinearRgba = bt_core::Theme::BATERI.quiet_linear();

    #[test]
    fn the_wave_owns_the_top_line_and_gives_it_back_when_the_scene_ends() {
        let plain = rippling_dock(None);
        assert!(plain.dock_wave(100.0, 500.0).is_none(), "no scene, no wave");
        // Nothing is drawn while the hold lasts.
        let held = rippling_dock(Some(ripple_at(0.1, true)));
        assert!(held.dock_wave(100.0, 500.0).is_none());
        for (scene, what) in [
            (ripple_at(1.0, true), "waiting"),
            (ripple_at(0.0, false), "at the prompt"),
            (ripple_at(0.3, false), "partway"),
        ] {
            let frame = rippling_dock(Some(scene));
            assert_eq!(
                frame.dock_ground(500.0)[1].size[0],
                0.0,
                "{what}: the dock's own line is held back"
            );
            assert_eq!(frame.dock_ground(500.0)[2].size[0], 0.0, "{what}: fill");
            assert!(frame.dock_wave(100.0, 500.0).is_some(), "{what}");
        }
        // Over: the dock draws its own line again, in full, and there is no wave.
        let over = rippling_dock(None);
        assert_eq!(over.dock_ground(500.0)[1].size[0], 500.0);
    }

    #[test]
    fn the_wave_quad_is_centred_on_the_docks_top_row_with_room_for_both_peaks() {
        let frame = rippling_dock(Some(ripple_at(1.0, true)));
        let wave = frame.dock_wave(100.0, 500.0).expect("waving");
        let quad = wave.instance;
        assert_eq!(quad.pos[0], 0.0);
        assert_eq!(quad.size[0], 500.0, "the window's width");
        assert_eq!(
            quad.pos[1] + quad.size[1] * 0.5,
            wave.core[0],
            "centred on the line"
        );
        assert_eq!(
            wave.core[0], 101.0,
            "the middle of the two rows the line fills at 2x"
        );
        assert_eq!(wave.core[1], 2.0, "pixels per point");
        assert_eq!(
            wave.core[3],
            frame.dock_ground(500.0)[1].size[1],
            "the wave at rest is the dock's own line, its thickness too"
        );
        assert!(
            quad.size[1] * 0.5 > WAVE_REACH_PT * 2.0,
            "room above and below for both peaks at 2x"
        );
        // The resting peak reached its height by 1 s, in pixels.
        assert_eq!(wave.shape[0], 1.8 * 2.0);
        assert_eq!(wave.shape[3], 0.0, "no ring before the prompt");
    }

    #[test]
    fn while_the_shell_starts_the_plate_fills_in_under_the_wave_and_nothing_else() {
        // The ripple waits with the line's own pixel and the folder row's
        // tone held back; the plate under the rippling line is what it shows
        // — in the input row's colour, at the wave's opacity, its top the
        // curve the line follows.
        let frame = rippling_dock(Some(ripple_at(1.0, true)));
        let wave = frame.dock_wave(100.0, 500.0).expect("waving");
        let fill = frame
            .dock_wave_fill(100.0, 500.0)
            .expect("the plate under the wave");
        assert_eq!(fill.core[2], WAVE_FILL);
        assert_eq!(
            fill.core[0], 100.0,
            "the plate's top, not the line's centre"
        );
        assert_eq!(fill.shape, wave.shape, "one curve");
        assert_eq!(fill.instance.rgba, BG.to_array());
        let [ground, line, _, tone] = frame.dock_ground(500.0);
        assert_eq!(
            ground.rgba,
            BG.to_array(),
            "the plate is there while waiting"
        );
        assert_eq!(
            fill.instance.pos[1] + fill.instance.size[1],
            100.0 + ground.pos[1],
            "the fill meets the ground's own quad"
        );
        assert_eq!(line.size[0], 0.0, "the wave is the line");
        assert_eq!(tone.rgba[3], 0.0, "the folder row comes with the prompt");
        // Nothing yet while the hold lasts; at rest the plate's top is flat
        // again and the ground's own.
        let held = rippling_dock(Some(ripple_at(0.1, true)));
        assert!(held.dock_wave_fill(100.0, 500.0).is_none());
        assert_eq!(held.dock_ground(500.0)[0].rgba[3], 0.0);
        let plain = rippling_dock(None);
        assert!(plain.dock_wave_fill(100.0, 500.0).is_none());
        assert_eq!(plain.dock_ground(500.0)[0].pos, [0.0, 0.0]);
    }

    #[test]
    fn the_dock_casts_its_shadow_above_its_edge_once_told() {
        let mut frame = rippling_dock(None);
        assert_eq!(
            frame.dock_shadows(100.0, 500.0),
            [None, None],
            "not told, no shadow"
        );
        frame.set_dock_depth(QUIET, 0.5, None, 0.3);
        let [shadow, glow] = frame.dock_shadows(100.0, 500.0);
        assert!(glow.is_none(), "a plain rim casts no glow");
        let shadow = shadow.expect("told");
        let reach = SHADOW_PT * 2.0;
        assert_eq!(shadow.core, [100.0, 2.0, WAVE_SHADOW, reach]);
        assert_eq!(shadow.shape, [0.0; 4], "flat at rest");
        assert_eq!(shadow.instance.pos, [0.0, 100.0 - reach]);
        assert_eq!(
            shadow.instance.size,
            [500.0, reach],
            "above the edge, never on the plate"
        );
        assert_eq!(shadow.instance.rgba, with_alpha(QUIET, 0.5));
        // An upload's glow is as wide as its fill, in the edge's colour.
        frame.set_dock_depth(QUIET, 0.5, Some(CURSOR), 0.3);
        frame.set_dock_progress(Some(5_000), BG);
        let [_, glow] = frame.dock_shadows(100.0, 500.0);
        let glow = glow.expect("a meaning glows");
        assert_eq!(glow.instance.size[0], 250.0);
        assert_eq!(glow.instance.rgba, with_alpha(CURSOR, 0.3));
        // The shadow comes with the plate: none before it, and while the
        // line ripples it follows the wave, below the edge too.
        let told = |scene| {
            let mut frame = rippling_dock(Some(scene));
            frame.set_dock_depth(QUIET, 0.5, None, 0.3);
            frame
        };
        assert_eq!(
            told(ripple_at(0.1, true)).dock_shadows(100.0, 500.0),
            [None, None],
            "no plate yet, no shadow"
        );
        let waving = told(ripple_at(1.0, true));
        let [shadow, _] = waving.dock_shadows(100.0, 500.0);
        let shadow = shadow.expect("the plate is there");
        assert_eq!(
            shadow.shape,
            waving.dock_wave(100.0, 500.0).expect("waving").shape
        );
        assert!(shadow.instance.pos[1] + shadow.instance.size[1] > 100.0);
    }

    #[test]
    fn the_rings_front_starts_at_the_chevron_and_moves_right_in_pixels() {
        let at = |since| {
            rippling_dock(Some(ripple_at(since, false)))
                .dock_wave(100.0, 500.0)
                .expect("waving")
        };
        let (first, later) = (at(0.0), at(0.1));
        // Gutter 6 + half a cell of 8, at the prompt.
        assert_eq!(first.shape[2], 6.0 + 4.0);
        assert!(
            (later.shape[2] - first.shape[2] - 160.0 * 2.0).abs() < 0.1,
            "{} points a second, 2x: {} → {}",
            1600,
            first.shape[2],
            later.shape[2]
        );
        assert!(later.shape[3] < first.shape[3], "the ring dies away");
    }

    #[test]
    fn the_wave_goes_from_the_quiet_tone_to_the_lines_own() {
        let rgb = |wave: WaveDraw| {
            [
                wave.instance.rgba[0],
                wave.instance.rgba[1],
                wave.instance.rgba[2],
            ]
        };
        let quiet = QUIET.to_array();
        let own = SUCCESS.to_array();
        let tone = |since, waiting| {
            rippling_dock(Some(ripple_at(since, waiting)))
                .dock_wave(100.0, 500.0)
                .map(rgb)
        };
        assert_eq!(tone(1.0, true), Some([quiet[0], quiet[1], quiet[2]]));
        assert_eq!(tone(0.1, false), Some([quiet[0], quiet[1], quiet[2]]));
        let middle = tone(0.4, false).expect("waving");
        assert!(middle != [quiet[0], quiet[1], quiet[2]] && middle != [own[0], own[1], own[2]]);
        // Flat: the colour the dock draws it in when the scene ends, to the bit.
        assert_eq!(tone(0.55, false), Some([own[0], own[1], own[2]]));
        // A progress bar's line is its track while an upload fills it.
        let mut frame = rippling_dock(Some(ripple_at(0.55, false)));
        frame.set_dock_progress(Some(5_000), QUIET);
        let wave = frame.dock_wave(100.0, 500.0).expect("waving");
        assert_eq!(rgb(wave), [quiet[0], quiet[1], quiet[2]]);
    }

    #[test]
    fn the_wave_is_transparent_before_it_fades_in() {
        // At the hold's end the line has no opacity yet: nothing to draw.
        let frame = rippling_dock(Some(ripple_at(0.18, true)));
        assert!(frame.dock_wave(100.0, 500.0).is_none());
        let frame = rippling_dock(Some(ripple_at(0.29, true)));
        let alpha = frame
            .dock_wave(100.0, 500.0)
            .expect("fading in")
            .instance
            .rgba[3];
        assert!(alpha > 0.0 && alpha < 1.0, "{alpha}");
    }

    #[test]
    fn the_ripple_pops_its_chevron_and_fades_its_letters() {
        use crate::arrival::Entrance;
        let frame = rippling_dock(Some(ripple_at(0.25, false)));
        let arrivals = frame.dock_arrivals();
        let mark = arrivals
            .iter()
            .find(|fx| fx.rule.is_some())
            .expect("› in flight");
        assert_eq!(mark.effect, Entrance::Pop.fx_id());
        let letters: Vec<_> = arrivals.iter().filter(|fx| fx.rule.is_none()).collect();
        assert!(!letters.is_empty(), "the context row is coming in");
        assert!(letters.iter().all(|fx| fx.effect == Entrance::Fade.fx_id()));
        let first = letters[0].t;
        assert!(
            letters.iter().all(|fx| fx.t == first),
            "all the letters at once"
        );
    }

    /// A dust scene: `since` seconds after a prompt at 1.2 s with ten columns
    /// of text, or — `waiting` — `since` seconds after birth.
    fn dust_at(since: f64, waiting: bool) -> Scene {
        use crate::arrival::Arrival;
        let mut arrival = Arrival::new(bt_core::DockArrival::Dust, 100.0, false);
        if waiting {
            arrival.advance(100.0 + since, true);
        } else {
            arrival.advance(101.2, true);
            arrival.arrive(101.2, true);
            arrival.note_letters(10);
            arrival.advance(101.2 + since, true);
        }
        arrival.scene().expect("the scene is still armed")
    }

    const TEXT_TONE: LinearRgba = bt_core::Theme::BATERI.foreground_linear();
    const GROUND: LinearRgba = bt_core::Theme::BATERI.background_linear();

    /// The dock at 2x with a dust scene written; the dock's band 80 px high
    /// on a 400 px window.
    fn dusty_dock(scene: Option<Scene>) -> Frame {
        let mut frame = rippling_dock(None);
        frame.set_dock_band(400.0, 0.0);
        frame.set_dock_dust_tones(TEXT_TONE, CURSOR, GROUND);
        arrive(&mut frame, scene);
        frame
    }

    #[test]
    fn the_dust_is_a_field_of_soft_dots_inside_its_zone() {
        let frame = dusty_dock(Some(dust_at(1.0, true)));
        let band_y = frame.band_top_px(400.0);
        let mut motes = Vec::new();
        frame.dock_dust(band_y, 600.0, &mut motes);
        assert!(
            (40..=dust::MOTES).contains(&motes.len()),
            "{} motes",
            motes.len()
        );
        let floor = band_y + (frame.dock_band_px() - 6.0 * 2.0).max(16.0);
        for mote in &motes {
            assert!(
                (0.0..=600.0).contains(&mote.pos[0]),
                "across: {:?}",
                mote.pos
            );
            assert!(
                (band_y - dust::ABOVE_PT * 2.0..=floor).contains(&mote.pos[1]),
                "down: {:?} (band {band_y}, floor {floor})",
                mote.pos
            );
            let [diameter, blur] = mote.size;
            assert!(diameter > 0.0 && diameter <= 12.0 && blur >= 0.0);
            assert!(mote.rgba[3] > 0.0 && mote.rgba[3] <= 1.0);
        }
        // Without a scene, or with a scene that has no dust, nothing.
        for scene in [
            None,
            Some(scene_at(0.5, 0, true)),
            Some(ripple_at(1.0, true)),
        ] {
            let mut none = Vec::new();
            dusty_dock(scene).dock_dust(band_y, 600.0, &mut none);
            assert!(none.is_empty());
        }
    }

    #[test]
    fn the_dust_is_drawn_in_the_text_and_the_accent_only() {
        // Nothing but the motes: each in the text's colour or the accent.
        let frame = dusty_dock(Some(dust_at(1.0, true)));
        let mut motes = Vec::new();
        frame.dock_dust(200.0, 600.0, &mut motes);
        let text = &TEXT_TONE.to_array()[..3];
        let accent = &CURSOR.to_array()[..3];
        assert!(motes.iter().any(|mote| &mote.rgba[..3] == text));
        assert!(motes.iter().any(|mote| &mote.rgba[..3] == accent));
        assert!(
            motes
                .iter()
                .all(|mote| &mote.rgba[..3] == text || &mote.rgba[..3] == accent)
        );
    }

    #[test]
    fn a_light_ground_draws_the_motes_more_opaque_and_black_as_the_scene_says() {
        // The same scene over the dark theme's black and over the light
        // theme's ground, each in its theme's text and accent.
        let light = bt_core::Theme::BATERI_LIGHT;
        let draw = |text, accent, ground| {
            let mut frame = dusty_dock(Some(dust_at(1.0, true)));
            frame.set_dock_dust_tones(text, accent, ground);
            let mut motes = Vec::new();
            frame.dock_dust(200.0, 600.0, &mut motes);
            motes
        };
        let dark = draw(TEXT_TONE, CURSOR, GROUND);
        let lit = draw(
            light.foreground_linear(),
            light.accent_linear(),
            light.background_linear(),
        );
        // On black the opacity is the scene's own.
        let scene = dust_at(1.0, true).dust.expect("dust");
        let zone = Zone::for_dock(300.0, dusty_dock(None).dock_band_px() / 2.0);
        let model: Vec<f32> = scene
            .motes(zone)
            .map(|mote| mote.alpha)
            .filter(|&alpha| alpha > INVISIBLE)
            .collect();
        let drawn: Vec<f32> = dark.iter().map(|mote| mote.rgba[3]).collect();
        assert_eq!(drawn.len(), model.len());
        for (drawn, model) in drawn.iter().zip(&model) {
            assert!((drawn - model).abs() < 1e-4, "{drawn} vs {model}");
        }
        // Over the light ground the same motes, each more opaque.
        assert!(lit.len() >= dark.len());
        let mean = |motes: &[Instance]| {
            motes.iter().map(|mote| mote.rgba[3]).sum::<f32>() / motes.len() as f32
        };
        assert!(
            mean(&lit) > 2.0 * mean(&dark),
            "{} vs {}",
            mean(&lit),
            mean(&dark)
        );
        assert!(lit.iter().all(|mote| mote.rgba[3] <= 1.0));
    }

    #[test]
    fn the_motes_are_gone_once_they_have_glowed_out() {
        let band_y = dusty_dock(None).band_top_px(400.0);
        let mut left = Vec::new();
        dusty_dock(Some(dust_at(0.71, false))).dock_dust(band_y, 600.0, &mut left);
        assert!(left.is_empty(), "{} motes after the glow", left.len());
    }

    #[test]
    fn the_weld_tip_trails_the_front_and_the_spark_sits_on_it() {
        let band_y = dusty_dock(None).band_top_px(400.0);
        let tip = |scene| {
            let mut dots = Vec::new();
            let ramp = dusty_dock(Some(scene)).dock_weld_tip(band_y, 600.0, &mut dots);
            (ramp, dots)
        };
        // Waiting, and before the first mote lands: no line and no tip.
        for scene in [dust_at(1.0, true), dust_at(0.1, false)] {
            let (ramp, dots) = tip(scene);
            assert!(ramp.is_none() && dots.is_empty());
        }
        // Partway: the line is woven to the front and the tip is lit behind it.
        let (ramp, dots) = tip(dust_at(0.3, false));
        let front = dust::front_at(0.3) * 600.0;
        let ramp = ramp.expect("lit");
        assert!(
            (ramp.core[3] - front).abs() < 0.01,
            "the ramp ends at the front"
        );
        assert_eq!(ramp.core[2], 1.0, "the ramp's mode");
        assert_eq!(ramp.instance.pos[1], band_y, "on the line's row");
        assert!((ramp.instance.size[0] - front.min(HOT_LENGTH_PT * 2.0)).abs() < 0.01);
        assert_eq!(ramp.instance.rgba[3], 1.0);
        assert_eq!(dots.len(), 2, "a halo and a core");
        assert!(dots.iter().all(|dot| (dot.pos[0] - front).abs() < 0.01));
        assert!(dots[0].size[0] > dots[1].size[0]);
        // A long way along, the ramp is no longer than its length.
        let (ramp, _) = tip(dust_at(0.41, false));
        assert_eq!(ramp.expect("lit").instance.size[0], HOT_LENGTH_PT * 2.0);
        // Late in the fade it is faint.
        let (ramp, _) = tip(dust_at(0.7, false));
        assert!(ramp.expect("still lit").instance.rgba[3] < 0.1);
    }

    #[test]
    fn the_dust_owns_the_top_line_by_its_front() {
        // The dock's own line is the woven one: its width is the front.
        let frame = dusty_dock(Some(dust_at(0.3, false)));
        let width = frame.dock_ground(600.0)[1].size[0];
        assert_eq!(width, (dust::front_at(0.3) * 600.0).round());
        assert_eq!(
            dusty_dock(Some(dust_at(1.0, true))).dock_ground(600.0)[1].size[0],
            0.0
        );
        // The ground is there from the arrival's first instants.
        let ground = frame.dock_ground(600.0)[0].rgba[3];
        assert_eq!(ground, BG.to_array()[3]);
    }

    #[test]
    fn the_climb_belongs_to_the_scene_and_goes_with_the_frame() {
        let mut frame = arriving_dock();
        assert_eq!(frame.dock_rise_px(), 0.0);
        frame.set_dock_scene(Some(scene_at(0.0, 0, false)), 6.0);
        assert_eq!(frame.dock_rise_px(), 6.0);
        // The layout the mouse reads is the resting one.
        assert_eq!(frame.dock_hit().map(|hit| hit.1), None, "no band told");
        frame.set_dock_scene(None, 6.0);
        assert_eq!(frame.dock_rise_px(), 0.0, "no scene, no climb");
        frame.set_dock_scene(Some(scene_at(0.0, 0, false)), 6.0);
        frame.clear(grid(8, 16), CaretStyle::default());
        assert_eq!(
            frame.dock_rise_px(),
            0.0,
            "a new content frame says it again"
        );
    }
}
