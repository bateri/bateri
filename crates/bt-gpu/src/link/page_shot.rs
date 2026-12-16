//! The picture of a page as it is now, for the one who asks for it (`bateri view … shot`): built
//! from the page, drawn into a texture of its own, brought to a tile and given back.
//!
//! A pane that shows a page has two pictures. The one on screen is the list the page's last
//! frame drew ([`super::still::PageStills`]) and a still of the pane is that. A pane that is not
//! seen — on another tab, in a window that is hidden — draws no frames, so what it last drew is
//! how it was when it was last seen; a picture of it as it is now is the page laid out once, here.
//!
//! **It is a still, not a frame**, by the same rules ([`super::still`]'s header): the list is
//! built and drawn into the picture's texture and never presented; the link's frame requests, its
//! pacer, its damage, its statistics, the theme it last drew and the page's clock are not read or
//! written. What building a list moves is the page's own — it is laid out as for a frame, which
//! is also what a reading of a page that is not seen does (`PageHandle::lay_out_unseen`) — and
//! the renderer's text atlas, which a list names glyphs of.
//!
//! **A motion's picture of a pane** is the same laid-out page ([`motion_picture_of`]): the split,
//! the close and Zoom Pane play pictures of the panes while the panes' own frames wait, and a pane
//! that grows has a surface of the size it will have before any frame of that size was drawn. The
//! page is laid out once for that size and drawn at one pixel to a pixel; the list of the last frame
//! is used only when it was built for exactly that size, and never stretched to another (that is the
//! card's picture, which a tile shrinks anyway).
//!
//! The one thing it gives the link: when the text atlas filled and was cleared while the list was
//! built, the list the link kept from the last frame names glyphs that are no longer where it says,
//! so that list is replaced by this one, which is right (and kept only if there was one).

use bt_core::LinearRgba;

use super::still::PageStills;
use super::{Core, DisplayLink, Shot, Snapshot};
use crate::Renderer;
use crate::renderer::shrink::Chain;
use crate::renderer::ui::{UiContext, UiList, UiPage};

/// The list `page` builds in `cx`, as a `tile`-pixel picture over `clear`, and the list itself
/// when the text atlas was cleared on the way (`flushed`): the one built after the clear is the
/// one that is right.
pub(super) fn picture_of(
    renderer: &Renderer,
    chain: &mut Option<Chain>,
    page: &mut dyn UiPage,
    cx: &UiContext<'_>,
    clear: LinearRgba,
    tile: (u32, u32),
) -> Option<(Snapshot, Option<UiList>)> {
    let mut list = page.build(cx);
    // The text atlas filled and was cleared while the list was built: glyphs placed before the
    // clear point at texels later ones took, so it is built again, as a frame does.
    let flushed = renderer.ui_flushed();
    if flushed {
        list = page.build(cx);
        let _ = renderer.ui_flushed();
    }
    let rgba = renderer
        .snapshot_ui(chain, clear, &list, cx.size_px, tile)
        .ok()?;
    let still = Snapshot {
        width: tile.0,
        height: tile.1,
        rgba,
    };
    Some((still, flushed.then_some(list)))
}

/// What a motion plays of a pane that shows a page, as a picture of `size` pixels, one picture
/// pixel to a page pixel: the list of the page's last frame when that frame was built for a
/// surface of exactly this size (what a pane that shrinks showed, and a pane that stays), and
/// otherwise the page laid out once for it (what a pane that grows, or changes its shape, will
/// show). The last list is never stretched to another size: the pane's grid and its page are
/// laid out from the top left, and a list built for a smaller room blown up to a larger one shows
/// the page's marks and text at the wrong size, and one cut to another shape loses its top.
///
/// The list the link kept comes back too when the text atlas was cleared on the way, as
/// [`picture_of`]'s does.
pub(super) fn motion_picture_of(
    stills: &PageStills,
    renderer: &Renderer,
    chain: &mut Option<Chain>,
    page: &mut dyn UiPage,
    cx: &UiContext<'_>,
    clear: LinearRgba,
) -> Option<(Snapshot, Option<UiList>)> {
    let size = cx.size_px;
    if stills.drawn_at(size) {
        return stills
            .snapshot(renderer, chain, size)
            .map(|still| (still, None));
    }
    picture_of(renderer, chain, page, cx, clear, size)
}

impl Core {
    /// The shown page as it is now at `now` (the pacer's clock), as a `tile`-sized picture: `None`
    /// when no page is shown, the surface has no size, the tile is empty, the page is being built
    /// (a call from inside its own build) or the GPU said no.
    fn snapshot_page_now(&self, shot: &mut Shot, tile: (u32, u32), now: f64) -> Option<Snapshot> {
        if tile.0 == 0 || tile.1 == 0 {
            return None;
        }
        let size_px = self.surface.size().filter(|(w, h)| *w > 0 && *h > 0)?;
        self.page_picture(shot, size_px, now, |renderer, chain, page, cx, clear| {
            picture_of(renderer, chain, page, cx, clear, tile)
        })
    }

    /// The page for a motion that plays a picture of the pane at `size` pixels: see
    /// [`motion_picture_of`]. `None` when no page is shown, `size` is empty, the page is being
    /// built (a call from inside its own build) or the GPU said no — never the terminal under the
    /// page, never the last list stretched.
    fn snapshot_page_sized(&self, shot: &mut Shot, size: (u32, u32), now: f64) -> Option<Snapshot> {
        if size.0 == 0 || size.1 == 0 {
            return None;
        }
        self.page_picture(shot, size, now, |renderer, chain, page, cx, clear| {
            motion_picture_of(&self.page_still, renderer, chain, page, cx, clear)
        })
    }

    /// A picture of the shown page made by `make` in a context of `size_px` pixels at `now`, and
    /// the list the link kept replaced by the one `make` returns when the text atlas was cleared
    /// on the way.
    fn page_picture(
        &self,
        shot: &mut Shot,
        size_px: (u32, u32),
        now: f64,
        make: impl FnOnce(
            &Renderer,
            &mut Option<Chain>,
            &mut dyn UiPage,
            &UiContext<'_>,
            LinearRgba,
        ) -> Option<(Snapshot, Option<UiList>)>,
    ) -> Option<Snapshot> {
        let theme = self.session.theme();
        let cx = UiContext {
            renderer: &self.renderer,
            size_px,
            scale: self.cell.get().scale(),
            theme: &theme,
            now,
            reduce_motion: self.motion.get().reduce(),
            minimum_contrast: self.session.minimum_contrast(),
        };
        let clear = theme.background_linear();
        let (still, replaced) = {
            let mut slot = self.page.try_borrow_mut().ok()?;
            let page = slot.as_mut()?;
            make(&self.renderer, shot.chain_mut(), page.as_mut(), &cx, clear)?
        };
        if let Some(list) = replaced
            && self.page_still.held()
        {
            self.page_still.drew(list, size_px, clear);
        }
        Some(still)
    }

    /// A pane that shows a page: what a still of it is, for a request that wants the page as it is
    /// now (`fresh`), or as it last was on screen if it has drawn.
    fn snapshot_page(
        &self,
        shot: &mut Shot,
        tile: (u32, u32),
        fresh: bool,
        now: f64,
    ) -> Option<Snapshot> {
        if !fresh && self.page_still.held() {
            return self.snapshot(shot, tile);
        }
        self.snapshot_page_now(shot, tile, now)
    }
}

impl DisplayLink {
    /// The page the pane shows, as a picture `tile` pixels across: the page as it was when its
    /// last frame reached the screen, or — when `fresh`, or when it has not drawn — the page laid
    /// out now, at `now` on the frames' clock. The terminal under the page is never the picture.
    ///
    /// Not a frame (the module header says what that means), so it asks nothing, counts nothing and
    /// presents nothing. Main thread, like the link. `None` when no page is shown, the surface or
    /// the tile has no size, or the GPU said no.
    pub fn snapshot_page(
        &self,
        shot: &mut Shot,
        tile: (u32, u32),
        fresh: bool,
        now: f64,
    ) -> Option<Snapshot> {
        self.core.snapshot_page(shot, tile, fresh, now)
    }

    /// The page the pane shows, for a motion that plays a picture of the pane at `size` pixels
    /// (the room the pane has, or is about to have): `size` pixels across and high, one to a page
    /// pixel. What the pane showed when its last frame was built for exactly that room, and
    /// otherwise the page laid out once for it at `now` on the frames' clock — never the last
    /// frame stretched to another room (which [`DisplayLink::snapshot`], the card's picture, does
    /// on purpose: a card's tile is smaller than the pane).
    ///
    /// Not a frame, as [`DisplayLink::snapshot_page`] is not. `None` when no page is shown, `size`
    /// is empty, the page is being built or the GPU said no: a motion with no picture does not
    /// play, and the terminal under the page is not a picture of it. Main thread, like the link.
    pub fn snapshot_page_sized(
        &self,
        shot: &mut Shot,
        size: (u32, u32),
        now: f64,
    ) -> Option<Snapshot> {
        self.core.snapshot_page_sized(shot, size, now)
    }
}

#[cfg(test)]
mod tests {
    use bt_core::Theme;

    use super::*;
    use crate::renderer::tests::WHITE;
    use crate::renderer::ui::{UiQuad, UiRect, tint};

    /// A page that draws a white box where it says: what the page is now is where its box is.
    struct Boxed {
        at: f32,
        built: usize,
    }

    impl UiPage for Boxed {
        fn build(&mut self, _: &UiContext<'_>) -> UiList {
            self.built += 1;
            let mut list = UiList::new();
            list.quad(UiQuad::new(UiRect::new(self.at, 40.0, 30.0, 20.0)).fill(tint(WHITE, 1.0)));
            list
        }
    }

    fn context<'a>(renderer: &'a Renderer, theme: &'a Theme) -> UiContext<'a> {
        UiContext {
            renderer,
            size_px: (128, 128),
            scale: 1.0,
            theme,
            now: 1.0,
            reduce_motion: false,
            minimum_contrast: 1.0,
        }
    }

    fn white_at(still: &Snapshot, x: usize, y: usize) -> bool {
        let at = (y * still.width as usize + x) * 4;
        still.rgba[at..at + 3] == [255, 255, 255]
    }

    /// A page that moved while nobody looked is the picture of where it is now, not of where its
    /// last frame left it, and the picture is made with no frame: nothing counted, nothing in
    /// flight, nothing of a frame's presented.
    #[test]
    fn a_page_that_is_not_seen_is_pictured_as_it_is_now_and_is_no_frame() {
        let renderer = Renderer::new();
        let theme = Theme::BATERI;
        let clear = theme.background_linear();
        let mut page = Boxed { at: 80.0, built: 0 };
        let counts = (
            renderer.frames(),
            renderer.last_bg_count(),
            renderer.last_glyph_count(),
        );
        let mut chain = None;
        let (still, replaced) = picture_of(
            &renderer,
            &mut chain,
            &mut page,
            &context(&renderer, &theme),
            clear,
            (128, 128),
        )
        .expect("a picture");
        assert_eq!(page.built, 1);
        assert!(replaced.is_none(), "no atlas was cleared");
        assert_eq!((still.width, still.height), (128, 128));
        assert!(
            white_at(&still, 90, 50),
            "the box is where the page says now"
        );
        assert!(!white_at(&still, 50, 50));
        // The same page, a smaller tile of the same shape: the same picture, brought down.
        let small = picture_of(
            &renderer,
            &mut chain,
            &mut page,
            &context(&renderer, &theme),
            clear,
            (64, 64),
        )
        .expect("a smaller picture")
        .0;
        assert_eq!(small.rgba.len(), 64 * 64 * 4);
        assert!(white_at(&small, 45, 25));
        assert_eq!(
            counts,
            (
                renderer.frames(),
                renderer.last_bg_count(),
                renderer.last_glyph_count()
            ),
            "a page's picture moved the frame counters"
        );
        assert!(
            !renderer.poll(|_| ()),
            "a page's picture left a frame in flight"
        );
    }

    /// A page whose layout depends on the room it has: a mark of its own size in the top left
    /// corner and one in the bottom right corner, wherever that is.
    struct Cornered {
        built: usize,
    }

    impl UiPage for Cornered {
        fn build(&mut self, cx: &UiContext<'_>) -> UiList {
            self.built += 1;
            let (width, height) = (cx.size_px.0 as f32, cx.size_px.1 as f32);
            let mut list = UiList::new();
            list.quad(UiQuad::new(UiRect::new(0.0, 0.0, 20.0, 20.0)).fill(tint(WHITE, 1.0)));
            list.quad(
                UiQuad::new(UiRect::new(width - 10.0, height - 10.0, 10.0, 10.0))
                    .fill(tint(WHITE, 1.0)),
            );
            list
        }
    }

    fn sized<'a>(renderer: &'a Renderer, theme: &'a Theme, size: (u32, u32)) -> UiContext<'a> {
        UiContext {
            size_px: size,
            ..context(renderer, theme)
        }
    }

    /// What the page's last frame kept, for a surface of `size`.
    fn kept(renderer: &Renderer, theme: &Theme, size: (u32, u32)) -> PageStills {
        let stills = PageStills::default();
        let list = Cornered { built: 0 }.build(&sized(renderer, theme, size));
        stills.drew(list, size, theme.background_linear());
        stills
    }

    /// A pane that grows or changes its shape plays the page laid out for the room it will have,
    /// at one pixel to a pixel — the same picture the page's own layout there makes — and not the
    /// list of its last frame blown up to fill the tile (marks twice their size) or cut to its
    /// bottom half.
    #[test]
    fn a_page_in_a_motion_is_laid_out_for_the_size_it_is_pictured_at() {
        let renderer = Renderer::new();
        let theme = Theme::BATERI;
        let clear = theme.background_linear();
        let stills = kept(&renderer, &theme, (64, 64));
        let mut chain = None;
        let counts = (
            renderer.frames(),
            renderer.last_bg_count(),
            renderer.last_glyph_count(),
        );
        for size in [(128, 128), (128, 64), (48, 96)] {
            let mut page = Cornered { built: 0 };
            let (still, replaced) = motion_picture_of(
                &stills,
                &renderer,
                &mut chain,
                &mut page,
                &sized(&renderer, &theme, size),
                clear,
            )
            .expect("a picture");
            assert!(replaced.is_none());
            assert_eq!((still.width, still.height), size);
            let mut again = Cornered { built: 0 };
            let laid_out = picture_of(
                &renderer,
                &mut chain,
                &mut again,
                &sized(&renderer, &theme, size),
                clear,
                size,
            )
            .expect("the page laid out there")
            .0;
            assert!(
                still.rgba == laid_out.rgba,
                "the picture at {size:?} is not the page laid out there"
            );
            assert_eq!(page.built, 1, "the page was laid out once");
            // The mark at the top left is its own size, not the last frame's blown up.
            assert!(white_at(&still, 10, 10));
            assert!(!white_at(&still, 30, 10), "the page's mark was scaled");
            assert!(white_at(&still, size.0 as usize - 5, size.1 as usize - 5));
        }
        assert_eq!(
            counts,
            (
                renderer.frames(),
                renderer.last_bg_count(),
                renderer.last_glyph_count()
            ),
            "a motion's picture moved the frame counters"
        );
        assert!(
            !renderer.poll(|_| ()),
            "a motion's picture left a frame in flight"
        );
        assert!(
            stills.drawn_at((64, 64)),
            "a motion's picture changed the list the link kept"
        );
    }

    /// A pane that shrinks, or stays, shows what it showed: the last frame's list, which is the
    /// page at that size already, and the page is not laid out again for it.
    #[test]
    fn a_page_in_a_motion_that_keeps_its_size_shows_what_it_showed() {
        let renderer = Renderer::new();
        let theme = Theme::BATERI;
        let clear = theme.background_linear();
        let stills = kept(&renderer, &theme, (96, 96));
        let mut chain = None;
        let mut page = Cornered { built: 0 };
        let (still, replaced) = motion_picture_of(
            &stills,
            &renderer,
            &mut chain,
            &mut page,
            &sized(&renderer, &theme, (96, 96)),
            clear,
        )
        .expect("a picture");
        assert_eq!(page.built, 0, "what it showed is not laid out again");
        assert!(replaced.is_none());
        assert_eq!((still.width, still.height), (96, 96));
        assert!(white_at(&still, 10, 10));
        assert!(white_at(&still, 90, 90));
        assert!(!white_at(&still, 30, 10));
        assert!(stills.drawn_at((96, 96)));
    }

    /// A page that has not drawn has no list to show: it is laid out for the room it will have.
    #[test]
    fn a_page_that_has_not_drawn_is_laid_out_for_a_motion() {
        let renderer = Renderer::new();
        let theme = Theme::BATERI;
        let stills = PageStills::default();
        let mut chain = None;
        let mut page = Cornered { built: 0 };
        let (still, _) = motion_picture_of(
            &stills,
            &renderer,
            &mut chain,
            &mut page,
            &sized(&renderer, &theme, (80, 80)),
            theme.background_linear(),
        )
        .expect("a picture");
        assert_eq!(page.built, 1);
        assert!(white_at(&still, 75, 75));
    }

    /// The picture is made through the page's list and the renderer's, and through nothing of the
    /// link's own: a source scan, as the still's (`the_still_path_never_names_the_links_state`),
    /// with the one name it may use that still may not (the page, to build it) left out.
    #[test]
    fn a_pages_picture_never_names_the_links_frame_state() {
        let source = include_str!("page_shot.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("the file has a first part");
        let code: String = production
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for state in [
            "self.waker",
            "self.stats",
            "self.retry",
            "self.motion.set",
            "self.blink",
            "self.glyph_fx",
            "self.scrollbar",
            "self.origin",
            "self.frame",
            "self.theme.set",
            "self.page_frames",
            "self.page_contrast",
            "self.marks",
            "self.blocks",
            "content_frames",
            "motion_frames",
            "slide_frames",
            "ui_release_images",
            "take_damage",
            "request_frame",
            "poke_page",
            "rearm_page",
            ".draw_ui(",
            ".present(",
            ".poll(",
            ".acquire(",
            "wake_at(",
        ] {
            assert!(
                !code.contains(state),
                "a page's picture names `{state}`: it may read the link, not move it"
            );
        }
        // The page is borrowed for the build alone, and not when it is already being built.
        assert!(code.contains("self.page.try_borrow_mut()"));
    }
}
