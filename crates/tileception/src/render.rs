//! Builds the render elements for one frame, in the Tide style.
//!
//! Every window is drawn from its live buffer. While the camera moves, or in
//! Overview, a window is scaled into the rectangle the layout gives it. Once
//! everything has settled, windows receive pointer input ("live") unless
//! fitting them into their tile needs a scale below the configured minimum.
//!
//! Elements are listed topmost first. A window's frame (rounded corners,
//! border, focus glow) is drawn just above the window itself.
//!
//! Positions are worked out in logical pixels and turned into physical ones
//! here, as elements are made: client surfaces are enlarged by the output's
//! scale, and the compositor's own images are already rasterised at it.

use smithay::{
    backend::renderer::{
        element::{
            AsRenderElements, Element, Id, Kind,
            memory::MemoryRenderBufferRenderElement,
            solid::SolidColorRenderElement,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            texture::TextureRenderElement,
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::{GlesRenderer, GlesTexture, element::PixelShaderElement},
    },
    utils::{IsAlive, Physical, Point, Rectangle, Scale},
    wayland::shell::wlr_layer::Layer,
};
use tileception_core::{Node, NodeId, Rect, WindowId, WindowRole};

use crate::{
    cursor::Cursors,
    shapes::{Shape, Shapes},
    state::Tileception,
    theme::Colour,
};

smithay::backend::renderer::element::render_elements! {
    pub OutputElement<=GlesRenderer>;
    Live = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Scaled = CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    Solid = SolidColorRenderElement,
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
    Shape = PixelShaderElement,
    Texture = TextureRenderElement<GlesTexture>,
    Clipped = CropRenderElement<AreaElement>,
    Backdrop = crate::frost::Backdrop,
    Rain = crate::greeter::rain_gl::RainElement,
    Rounded = crate::rounded::Rounded<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    RoundedCropped = crate::rounded::CroppedRounded,
    ShrunkCropped = crate::shrink::CroppedShrunk,
}

smithay::backend::renderer::element::render_elements! {
    /// What an area of a split screen draws, before it is cut to the area.
    pub AreaElement<=GlesRenderer>;
    Live = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Scaled = CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    Solid = SolidColorRenderElement,
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
    Shape = PixelShaderElement,
    Texture = TextureRenderElement<GlesTexture>,
    Rounded = crate::rounded::Rounded<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    RoundedCropped = crate::rounded::CroppedRounded,
    ShrunkCropped = crate::shrink::CroppedShrunk,
}

/// A window drawn smaller than this is easy to miss: when it asks for
/// attention, the group around it is marked too.
const NOTICEABLE: (f64, f64) = (260.0, 160.0);

/// How long a session takes to fade in from black, in seconds: it follows the
/// greeter's fade out, so logging in is no hard cut.
const FADE_IN: f64 = 0.35;

/// The session's first frames fading in from black.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FadeIn {
    #[default]
    Off,
    /// Until the first frame is drawn.
    Waiting,
    Since(std::time::Instant),
}

/// What an area draws, topmost layer first. On a split screen each layer of
/// every area goes above the next layer of any area, so a floating window
/// that reaches over the area beside its own stays above that area's tiles.
#[derive(Default)]
pub(crate) struct AreaLayers {
    /// Menus and tooltips of the area's windows.
    pub popups: Vec<OutputElement>,
    /// Floating windows, not cut to the area.
    pub floats: Vec<OutputElement>,
    /// Tiles, tabs and their backgrounds, cut to the area.
    pub tiles: Vec<OutputElement>,
}

impl AreaLayers {
    fn extend(&mut self, other: AreaLayers) {
        self.popups.extend(other.popups);
        self.floats.extend(other.floats);
        self.tiles.extend(other.tiles);
    }
}

/// How one window is drawn this frame.
#[derive(Debug, Clone, Copy)]
pub struct Drawn {
    pub window_id: WindowId,
    pub role: WindowRole,
    pub leaf: NodeId,
    /// The rectangle the layout gives the window.
    pub slot: Rect,
    /// Where the window's visible content ends up on screen.
    pub content: Rect,
    /// Where the top left of the window's buffer ends up, before scaling.
    pub origin: Point<f64, smithay::utils::Logical>,
    pub scale: (f64, f64),
    /// Accepting pointer input at the drawn scale.
    pub live: bool,
}

impl Tileception {
    /// The colour behind everything.
    pub fn clear_colour(&self) -> [f32; 4] {
        self.theme.background.0
    }

    /// Every window on screen, topmost first.
    pub fn drawn_windows(&self, now: f64) -> Vec<Drawn> {
        let view = self.world.view(now);
        let moving = self.world.is_animating(now);
        let overview = self.world.in_overview();
        let focus = self.world.focus().filter(|_| self.is_active_output());

        if let Some(window_id) = self.fullscreen
            && let Some(window) = self.windows.get(&window_id)
        {
            let geo = window.geometry();
            let out = self.output_rect();
            let (width, height) = (geo.size.w.max(1) as f64, geo.size.h.max(1) as f64);
            // A window that cannot grow to the screen (a browser's picture in
            // picture caps itself) is enlarged to fit; others are only shrunk,
            // so one a pixel short stays sharp. Either way, in the middle.
            let capped = match crate::state::max_size(window) {
                (Some(max_width), _) if f64::from(max_width) < out.w => true,
                (_, Some(max_height)) => f64::from(max_height) < out.h,
                _ => false,
            };
            let fit = (out.w / width).min(out.h / height);
            let scale = if capped { fit } else { fit.min(1.0) };
            let content = Rect::new(
                out.x + (out.w - width * scale) / 2.0,
                out.y + (out.h - height * scale) / 2.0,
                width * scale,
                height * scale,
            );
            let origin = (content.x - geo.loc.x as f64 * scale, content.y - geo.loc.y as f64 * scale).into();
            let leaf = self.world.tree().leaf_of(window_id).unwrap_or(self.world.tree().root());
            return vec![Drawn {
                window_id,
                role: WindowRole::Tiled,
                leaf,
                slot: out,
                content,
                origin,
                scale: (scale, scale),
                live: true,
            }];
        }

        let dragged = self.move_drag.filter(|drag| !drag.free).map(|drag| drag.window);
        let mut out = Vec::new();
        for placement in self.world.placements(view) {
            // Floating windows may hang over the areas beside their own.
            if !placement.rect.intersects(&self.world.room_for(placement.role)) || Some(placement.window) == dragged {
                continue;
            }
            let Some(geo) = self.window_geometry(placement.window) else { continue };
            if geo.size.w <= 0 || geo.size.h <= 0 {
                continue;
            }
            let (geometry_width, geometry_height) = (geo.size.w as f64, geo.size.h as f64);
            // Floating windows hang still while the camera moves.
            let moving = moving && placement.role == WindowRole::Tiled;
            let (scale_x, scale_y) = if moving {
                // Stretch into the moving slot; the client catches up after.
                (placement.rect.w / geometry_width, placement.rect.h / geometry_height)
            } else {
                // Fit without enlarging; smaller windows sit in the middle.
                let uniform_scale =
                    (placement.rect.w / geometry_width).min(placement.rect.h / geometry_height).min(1.0);
                (uniform_scale, uniform_scale)
            };
            let content = Rect::new(
                placement.rect.x + (placement.rect.w - geometry_width * scale_x) / 2.0,
                placement.rect.y + (placement.rect.h - geometry_height * scale_y) / 2.0,
                geometry_width * scale_x,
                geometry_height * scale_y,
            );
            let origin = (content.x - geo.loc.x as f64 * scale_x, content.y - geo.loc.y as f64 * scale_y).into();
            let minimum = self.config.file.general.min_live_scale;
            let live = !moving && !overview && scale_x >= minimum && scale_y >= minimum;
            out.push(Drawn {
                window_id: placement.window,
                role: placement.role,
                leaf: placement.leaf,
                slot: placement.rect,
                content,
                origin,
                scale: (scale_x, scale_y),
                live,
            });
        }
        // Floating windows above tiles, the focused one above its peers.
        out.sort_by_key(|drawn| (drawn.role != WindowRole::Floating, Some(drawn.window_id) != focus));
        out
    }

    /// The whole frame: everything below plus the wallpaper at the bottom.
    pub fn frame_elements(&mut self, renderer: &mut GlesRenderer, now: f64) -> Vec<OutputElement> {
        self.update_settings_client(renderer);
        self.update_updates_client(renderer);
        self.update_doctor_client(renderer);
        if let Some(shapes) = self.shapes.get() {
            shapes.next_frame(self.output.as_ref());
        }
        if self.draws_lock_screen() {
            self.wallpaper_buffer();
        }
        let wallpaper = if self.is_locked() { None } else { self.wallpaper_buffer() };
        self.begin_frost(renderer);
        let others = self.other_area_elements(renderer, now, None);
        let (mut elements, scene) = self.render_elements(renderer, now, others, None);
        if let Some(drawn) = wallpaper {
            let output_rect = self.output_rect();
            push_wallpaper(&mut elements, renderer, &drawn, (output_rect.x, output_rect.y), self.scale);
        }
        self.add_frost(renderer, &mut elements, scene);
        let mut elements = self.zoom_elements(renderer, elements);
        if self.fade_in == FadeIn::Waiting {
            self.fade_in = FadeIn::Since(std::time::Instant::now());
        }
        if let FadeIn::Since(started) = self.fade_in {
            let shown = crate::ui::ease_out(started.elapsed().as_secs_f64() / FADE_IN);
            if shown >= 1.0 {
                self.fade_in = FadeIn::Off;
            } else {
                elements.insert(0, solid(&self.output_rect(), [0.0, 0.0, 0.0, (1.0 - shown) as f32], self.scale));
            }
        }
        elements
    }

    /// The windows of a split screen's other areas, their tiles each cut to
    /// its area, for `render_elements`.
    pub(crate) fn other_area_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        now: f64,
        feedback: Option<&crate::capture::FeedbackCapture>,
    ) -> AreaLayers {
        let mut layers = AreaLayers::default();
        if self.is_locked() || self.fullscreen.is_some() {
            return layers;
        }
        let current = self.area_index();
        for index in (0..self.area_count()).filter(|index| *index != current) {
            layers.extend(
                self.with_local_area(index, |state| state.area_elements(renderer, now, feedback)).unwrap_or_default(),
            );
        }
        layers
    }

    /// The whole frame but the wallpaper; `others` are the other areas'
    /// windows. Also returns where the scene under Tileception's panels (the
    /// windows, layers and wallpaper) starts, for frost.
    pub(crate) fn render_elements(
        &self,
        renderer: &mut GlesRenderer,
        now: f64,
        others: AreaLayers,
        feedback: Option<&crate::capture::FeedbackCapture>,
    ) -> (Vec<OutputElement>, usize) {
        if self.is_locked() {
            // Only the locker (and the volume card); black where it has not drawn yet.
            let mut elements = self.osd_elements(renderer);
            let (panels, backdrop) = self.lock_elements(renderer);
            elements.extend(panels);
            let scene = elements.len();
            elements.extend(backdrop);
            // The same id every frame, or the whole screen counts as changed
            // and a still lock screen is drawn again at every refresh.
            let black = [0.0, 0.0, 0.0, 1.0];
            let area = physical(&self.output_rect(), self.scale);
            let kept = self.shapes(renderer).map_or_else(Id::new, |shapes| shapes.solid_id(area, black));
            elements.push(OutputElement::Solid(SolidColorRenderElement::new(
                kept,
                area,
                0usize,
                black,
                Kind::Unspecified,
            )));
            return (elements, scene);
        }
        let shapes = self.shapes(renderer);
        let theme = &self.theme;
        let view = self.world.view(now);
        let active = self.is_active_output();
        let mut elements: Vec<OutputElement> = Vec::new();
        // The area picker covers everything, on its own screen.
        elements.extend(self.shot_elements(renderer));
        elements.extend(self.recording_elements(renderer));
        elements.extend(self.watched_elements(renderer));
        elements.extend(self.settings_identify_elements(renderer));
        if active {
            // Hover highlights belong to the dialog, so its screenshot leaves them out too.
            if self.feedback_visible() {
                elements.extend(self.shell_pointer_feedback(renderer));
            }
            elements.extend(self.feedback_elements(renderer));
            elements.extend(self.colour_pick_elements(renderer));
            elements.extend(self.osd_elements(renderer));
            elements.extend(self.game_toast_elements(renderer));
            elements.extend(self.password_prompt_elements(renderer));
            elements.extend(self.power_menu_elements(renderer));
            elements.extend(self.handoff_elements(renderer));
        }
        // Overlay layers (slurp, launchers) go over Tileception's own panels,
        // so a region pick can include the Doctor or the notifications.
        elements.extend(self.layer_elements(renderer, &[Layer::Overlay]));
        if active && self.feedback.is_none() {
            elements.extend(self.shell_pointer_feedback(renderer));
        }
        // Hover tooltips of the bar and the tray, and the bar's cards
        // (calendar, map, updates, network), go over every panel, so one stays
        // readable beside the open notifications or the Wizard. The lock screen, the volume card and
        // the prompts above stay over them.
        let (bar, tray, tooltips) = self.bar_and_tray_elements(renderer, feedback, active);
        elements.extend(tooltips);
        if active {
            elements.extend(tray);
            // The welcome screen is part of the desktop: notifications go over it.
            if !self.launcher.home {
                elements.extend(self.launcher_elements(renderer));
            }
        }
        // These stay on the screen they appeared on, whichever is active.
        elements.extend(self.notification_elements(renderer));
        if self.doctor_here() && feedback.is_none_or(|capture| capture.draw_wizard()) {
            elements.extend(self.doctor_elements(renderer));
        }
        // Over the strip, which it can stand on.
        elements.extend(self.duck_elements(renderer));
        if active {
            elements.extend(self.strip_elements(renderer, feedback));
            elements.extend(self.selection_elements(renderer));
            elements.extend(self.pin_elements(renderer));
        }
        elements.extend(self.minimized_hint_elements(renderer));
        elements.extend(bar);
        // Under the bar, so the calendar and the map open over it.
        if active && self.launcher.home {
            elements.extend(self.launcher_elements(renderer));
        }
        let scene = elements.len();

        // Then bars. A fullscreen window covers everything but the above
        // and its own X11 menus.
        if self.fullscreen.is_some() {
            if active {
                elements.extend(self.x11_overlay_elements(renderer));
            }
            for drawn in &self.drawn_windows(now) {
                if !self.draw_capture_window(drawn.window_id, feedback) {
                    continue;
                }
                if let Some(window) = self.windows.get(&drawn.window_id) {
                    let origin = physical_point((drawn.origin.x, drawn.origin.y), self.scale);
                    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        window.render_elements(renderer, origin, Scale::from(1.0), 1.0);
                    let surfaces: Vec<_> = enlarged(surfaces, origin, self.scale * drawn.scale.0).collect();
                    self.blur_window(window, drawn, None, &surfaces);
                    elements.extend(surfaces);
                }
            }
            return (elements, scene);
        }
        elements.extend(self.layer_elements(renderer, &[Layer::Top]));

        if active {
            elements.extend(self.x11_overlay_elements(renderer));
        }

        // Then the window being dragged, then where it would land.
        if let Some(drag) = self.move_drag.filter(|drag| !drag.free) {
            let rect = Rect::new(
                self.pointer.x - drag.grab.0 * drag.size.0,
                self.pointer.y - drag.grab.1 * drag.size.1,
                drag.size.0,
                drag.size.1,
            );
            push_shape(&mut elements, shapes.as_ref(), &rect, self.frame(true, false));
            if self.draw_capture_window(drag.window, feedback) {
                elements.extend(self.picture(renderer, drag.window, &rect));
            }
            push_shape(
                &mut elements,
                shapes.as_ref(),
                &rect,
                Shape { glow_radius: 24.0, glow: Colour([0.0, 0.0, 0.0, 0.45]), ..Default::default() },
            );
            if let Some(preview) = drag.target.and_then(|target| self.world.drop_preview(target, drag.window, view)) {
                let shape = Shape {
                    radius: theme.radius,
                    fill: (theme.accent.alpha(0.16), theme.accent.alpha(0.16)),
                    border_width: 2.0,
                    border: theme.accent,
                    ..Default::default()
                };
                push_shape(&mut elements, shapes.as_ref(), &preview, shape);
            }
        }

        // This area's layers over the other areas' same layers.
        let own = self.area_elements(renderer, now, feedback);
        elements.extend(own.popups);
        elements.extend(others.popups);
        elements.extend(own.floats);
        elements.extend(others.floats);
        elements.extend(own.tiles);
        elements.extend(others.tiles);

        // Bottommost: desktop widgets and wallpaper.
        elements.extend(self.layer_elements(renderer, &[Layer::Bottom, Layer::Background]));
        (elements, scene)
    }

    /// The context area's windows, tabs and tiles, topmost first. On a split
    /// screen tiles and their menus are cut to the area, so its neighbours
    /// slide out under the next area; floating windows and their menus are
    /// not, so they can reach over the next area.
    fn area_elements(
        &self,
        renderer: &mut GlesRenderer,
        now: f64,
        feedback: Option<&crate::capture::FeedbackCapture>,
    ) -> AreaLayers {
        let shapes = self.shapes(renderer);
        let theme = &self.theme;
        let drawn_windows = self.drawn_windows(now);
        let focus = self.world.focus().filter(|_| self.is_active_output());
        let view = self.world.view(now);
        let strips = self.world.tab_strips(view);
        // Menus and tooltips go above every window and frame, even when they
        // reach over a neighbour or past their own window's border (within
        // the area, on a split screen).
        let mut elements: Vec<OutputElement> = Vec::new();
        let fade = self.peek_fade();
        if fade > 0.0 {
            // Holding Super+D: windows fade to outlines over the dashboard.
            let outline = Shape {
                radius: theme.radius,
                border_width: 1.5,
                border: theme.text.alpha(0.55 * fade),
                ..Default::default()
            };
            for drawn in &drawn_windows {
                push_shape(&mut elements, shapes.as_ref(), &drawn.content, outline);
            }
            // Plugins' own surfaces go over the frames drawn for them.
            let slots = self.dashboard_slots();
            elements.extend(self.dashboard_surface_elements(renderer, &slots));
            let mut painter = crate::ui::Painter::new(self, renderer);
            painter.alpha = fade;
            self.draw_dashboard(&mut painter, &slots);
            elements.extend(painter.finish());
            if fade < 1.0 {
                for drawn in &drawn_windows {
                    if !self.draw_capture_window(drawn.window_id, feedback) {
                        continue;
                    }
                    let faded = match self.windows.get(&drawn.window_id) {
                        Some(window) if drawn.live => live_faded(renderer, window, drawn, self.scale, 1.0 - fade, None),
                        _ => self.picture_faded(renderer, drawn.window_id, &drawn.content, 1.0 - fade),
                    };
                    elements.extend(faded);
                }
            }
            let tiles = match self.area_clip() {
                Some(clip) => clip_elements(elements, &clip, self.scale),
                None => elements,
            };
            return AreaLayers { tiles, ..AreaLayers::default() };
        }
        for group in self.marked_groups(view) {
            let outline = Shape { radius: theme.radius, glow_radius: 0.0, ..self.marked_frame(Shape::default()) };
            push_shape(&mut elements, shapes.as_ref(), &group, outline);
        }
        let mut popups = Vec::new();
        let mut float_popups = Vec::new();
        let mut floats = Vec::new();
        let area = self.area_clip();
        // Beside pinned windows the layout fills only the room they leave:
        // tiles stop there, as do the slots of tiles just outside it, so
        // nothing of the layout shows behind a translucent pinned window.
        // Menus keep the whole area, to reach over a pinned window.
        let room = self.world.layout_room();
        let tile_clip = if room == self.world.screen() {
            area
        } else {
            Some(area.and_then(|area| intersection(&area, &room)).unwrap_or(room))
        };
        for drawn in &drawn_windows {
            if !self.draw_capture_window(drawn.window_id, feedback) {
                continue;
            }
            if self.handoff.windows.is_remote(drawn.window_id) {
                // Another machine's window, drawn from its pictures, in a
                // frame of the guest colour.
                let focused = Some(drawn.window_id) == focus;
                let floating = drawn.role == WindowRole::Floating;
                let (layer, menus) =
                    if floating { (&mut floats, &mut float_popups) } else { (&mut elements, &mut popups) };
                push_shape(layer, shapes.as_ref(), &drawn.content, self.guest_frame(focused, !floating));
                let shown = (drawn.content.w / drawn.scale.0, drawn.content.h / drawn.scale.1);
                menus.extend(self.remote_popup_elements(renderer, drawn.window_id, &drawn.content, drawn.scale));
                layer.extend(self.remote_elements(renderer, drawn.window_id, &drawn.content, shown, 1.0));
                continue;
            }
            let Some(window) = self.windows.get(&drawn.window_id) else { continue };
            let focused = Some(drawn.window_id) == focus && self.windows.len() > 1;
            let floating = drawn.role == WindowRole::Floating;
            // Tiles are drawn with rounded corners; floating windows keep
            // their own corners and shadows.
            let round = if floating { None } else { self.round_corners(renderer, &drawn.content) };
            // A tabbed tile's frame takes in its strip of tabs.
            let mut frame_rect = drawn.content;
            if let Some(strip) = strips.iter().find(|strip| strip.tile == drawn.leaf) {
                frame_rect =
                    Rect::new(drawn.content.x, strip.rect.y, drawn.content.w, drawn.content.bottom() - strip.rect.y);
            }
            let surfaces = if drawn.live {
                let menus = if floating { &mut float_popups } else { &mut popups };
                menus.extend(popup_elements(renderer, window, drawn, self.scale));
                live_faded(renderer, window, drawn, self.scale, 1.0, round.as_ref())
            } else {
                self.picture_rounded(renderer, drawn.window_id, &drawn.content, 1.0, round.as_ref())
            };
            if floating {
                // Not cut to the area: it may reach over the next one.
                let frame = self.frame(focused, false);
                let marked = !focused && self.attention.marked(drawn.window_id);
                push_shape(
                    &mut floats,
                    shapes.as_ref(),
                    &frame_rect,
                    if marked { self.marked_frame(frame) } else { frame },
                );
                self.blur_window(window, drawn, None, &surfaces);
                floats.extend(surfaces);
                // Floating windows cast a soft shadow onto the layout.
                let shadow = Shape {
                    radius: theme.radius,
                    glow_radius: 28.0,
                    glow: Colour([0.0, 0.0, 0.0, 0.4]),
                    ..Default::default()
                };
                push_shape(&mut floats, shapes.as_ref(), &drawn.content, shadow);
                continue;
            }
            let mask_corners =
                round.is_none() || plain_touches_corners(&surfaces, &frame_rect, area, theme.radius, self.scale);
            let frame = self.frame(focused, mask_corners);
            // A tab that is not shown marks its tile, which its strip may be
            // too small to do.
            let marked = !focused
                && match self.world.tree().node(drawn.leaf) {
                    Node::Tile { views, .. } => self.attention.any_marked(views.iter().copied()),
                    _ => self.attention.marked(drawn.window_id),
                };
            push_shape(
                &mut elements,
                shapes.as_ref(),
                &frame_rect,
                if marked { self.marked_frame(frame) } else { frame },
            );
            let surfaces = match &tile_clip {
                Some(clip) => clip_elements(surfaces, clip, self.scale),
                None => surfaces,
            };
            self.blur_window(window, drawn, tile_clip, &surfaces);
            elements.extend(surfaces);
        }

        for strip in &strips {
            elements.extend(self.tab_strip_elements(renderer, shapes.as_ref(), strip, focus));
        }

        // Tile backgrounds, so slots read as places before a window draws
        // and around one that does not fill its tile. Not under the window
        // itself: one with a translucent background shows what is behind.
        let half_gap = self.world.settings.gap / 2.0;
        let tree = self.world.tree();
        for leaf in tree.leaves(tree.root()) {
            if matches!(tree.node(leaf), Node::Desktop { .. }) {
                continue;
            }
            let Some(rect) = self.world.node_rect(leaf, view) else { continue };
            let rect = rect.inset(half_gap);
            if !rect.intersects(&self.world.screen()) {
                continue;
            }
            let fill = Shape::filled(theme.surface, theme.radius);
            let window = drawn_windows.iter().find(|drawn| drawn.leaf == leaf && drawn.role != WindowRole::Floating);
            match window {
                None => push_shape(&mut elements, shapes.as_ref(), &rect, fill),
                Some(drawn) => {
                    for band in around(&rect, &drawn.content) {
                        let band = match &tile_clip {
                            Some(clip) => intersection(&band, clip),
                            None => Some(band),
                        };
                        let Some(band) = band else { continue };
                        let mut piece = Vec::new();
                        push_shape(&mut piece, shapes.as_ref(), &rect, fill);
                        elements.extend(crop_elements(piece, &band, self.scale));
                    }
                }
            }
        }

        let clip = |elements: Vec<OutputElement>| match &area {
            Some(clip) => clip_elements(elements, clip, self.scale),
            None => elements,
        };
        float_popups.extend(clip(popups));
        let tiles = match &tile_clip {
            Some(clip) => clip_elements(elements, clip, self.scale),
            None => elements,
        };
        AreaLayers { popups: float_popups, floats, tiles }
    }

    /// A feedback still can exclude the Wizard's window and every preview of it.
    pub(crate) fn draw_capture_window(
        &self,
        window: WindowId,
        feedback: Option<&crate::capture::FeedbackCapture>,
    ) -> bool {
        !self.is_doctor_window(window) || feedback.is_none_or(|capture| capture.draw_wizard())
    }

    /// The compiled shape shader, made on first use with this renderer.
    /// Shapes come out at the output's scale.
    pub fn shapes(&self, renderer: &mut GlesRenderer) -> Option<Shapes> {
        if self.shapes.get().is_none() {
            match Shapes::compile(renderer) {
                Ok(compiled) => {
                    let _ = self.shapes.set(compiled);
                }
                Err(err) => {
                    tracing::error!("shape shader: {err}");
                    return None;
                }
            }
        }
        self.shapes.get().map(|shapes| shapes.on_output(self.output.as_ref(), self.scale))
    }

    /// A window's frame: a hairline border, and the accent with a glow when
    /// focused. With `mask_corners`, the corners outside its rounded rectangle
    /// are painted in the background colour, for a tile whose surfaces could
    /// not be cut to it (`rounded.rs`) or another machine's window.
    /// On a laptop the accent follows the battery: green while charging,
    /// yellow to red as it runs low.
    fn frame(&self, focused: bool, mask_corners: bool) -> Shape {
        let theme = &self.theme;
        let accent = self.battery_border().unwrap_or(theme.accent);
        Shape {
            radius: theme.radius,
            border_width: 1.0,
            border: if focused { accent } else { theme.border },
            // The focused window's border runs to the accent's end colour,
            // unless it shows the battery.
            border_end: (focused && accent == theme.accent).then_some(theme.accent_end),
            glow_radius: if focused { theme.glow } else { 0.0 },
            glow: accent.alpha(0.27),
            corner_mask: if mask_corners { theme.background } else { Colour::TRANSPARENT },
            ..Default::default()
        }
    }

    /// `frame` for a window that asks for attention.
    fn marked_frame(&self, frame: Shape) -> Shape {
        let warning = self.theme.warning;
        Shape {
            border_width: 2.0,
            border: warning,
            border_end: None,
            glow_radius: self.theme.glow,
            glow: warning.alpha(0.3),
            ..frame
        }
    }

    /// Where to outline groups, each for a window in it that asks for
    /// attention and is too small on screen to notice: the smallest group
    /// around it that is not, or else the largest. Never the framed space or
    /// one around it, which say nothing about where to look.
    fn marked_groups(&self, view: Rect) -> Vec<Rect> {
        let tree = self.world.tree();
        let mut groups: Vec<NodeId> = Vec::new();
        for window in self.attention.windows() {
            let Some(tile) = tree.tile_of(window) else { continue };
            let noticeable = |node: NodeId| {
                self.world.node_rect(node, view).is_some_and(|rect| rect.w >= NOTICEABLE.0 && rect.h >= NOTICEABLE.1)
            };
            if noticeable(tile) {
                continue;
            }
            let framed = if self.world.in_overview() { tree.root() } else { self.world.framed() };
            let mut around: Vec<NodeId> = tree
                .ancestors(tile)
                .into_iter()
                .skip(1)
                .take_while(|node| *node != framed && *node != tree.root())
                .collect();
            around.truncate(around.iter().position(|node| noticeable(*node)).map_or(around.len(), |index| index + 1));
            if let Some(group) = around.last().filter(|group| !groups.contains(group)) {
                groups.push(*group);
            }
        }
        let inset = self.world.settings.gap / 8.0;
        groups
            .into_iter()
            .filter_map(|group| self.world.node_rect(group, view))
            .map(|rect| rect.inset(inset))
            .filter(|rect| rect.intersects(&self.world.layout_room()))
            .collect()
    }

    /// The frame of another machine's window: always in the guest colour,
    /// a little wider, glowing when it has the keyboard.
    fn guest_frame(&self, focused: bool, mask_corners: bool) -> Shape {
        let guest = self.theme.guest;
        Shape {
            border_width: 1.5,
            border: if focused { guest } else { guest.alpha(0.55) },
            border_end: None,
            glow_radius: if focused { self.theme.glow } else { 0.0 },
            glow: guest.alpha(0.27),
            ..self.frame(focused, mask_corners)
        }
    }

    fn tab_strip_elements(
        &self,
        renderer: &mut GlesRenderer,
        shapes: Option<&Shapes>,
        strip: &tileception_core::TabStrip,
        focus: Option<WindowId>,
    ) -> Vec<OutputElement> {
        let theme = &self.theme;
        let mut out: Vec<OutputElement> = Vec::new();
        let pad = 3.0;
        let inner = strip.rect.inset(pad);
        let count = strip.views.len() as f64;
        let gap = 3.0;
        let tab_w = (inner.w - gap * (count - 1.0)) / count;
        let font_size = theme.font_size.min((inner.h as f32 * 0.62).max(6.0));
        for (index, win) in strip.views.iter().enumerate() {
            let tab = Rect::new(inner.x + index as f64 * (tab_w + gap), inner.y, tab_w, inner.h);
            let active = index == strip.selected;
            let focused = active && Some(*win) == focus;
            let title = self
                .windows
                .get(win)
                .map(crate::state::window_title)
                .or_else(|| self.handoff.windows.remote_title(*win))
                .unwrap_or_default();
            let marked = self.attention.marked(*win);
            let text_colour = match (marked, active) {
                (true, _) => theme.warning,
                (false, true) => theme.text,
                (false, false) => theme.muted,
            };
            // App mark: a small rounded square, accent on the shown tab.
            let mark = 16.0;
            let mark_rect = Rect::new(tab.x + 8.0, tab.y + (tab.h - mark) / 2.0, mark, mark);
            let close_w = if active { 16.0 } else { 0.0 };
            let text_x = mark_rect.right() + 6.0;
            let text_max = (tab.right() - close_w - 6.0 - text_x) as f32;
            let mut text = self.text.borrow_mut();
            if let Some(img) = text.line(&title, &theme.font, font_size, text_colour, text_max, active) {
                let top = tab.y + (tab.h - img.height) / 2.0;
                push_image(&mut out, renderer, &img.buffer, (text_x, top), self.scale);
            }
            if active && let Some(img) = text.line("\u{00d7}", &theme.font, font_size, theme.muted, 20.0, false) {
                let left = tab.right() - close_w + (close_w - img.width) / 2.0 - 2.0;
                let top = tab.y + (tab.h - img.height) / 2.0;
                push_image(&mut out, renderer, &img.buffer, (left, top), self.scale);
            }
            drop(text);
            let mark_shape = if active {
                Shape { radius: 2.0, fill: theme.accent_fill(), ..Default::default() }
            } else {
                Shape::filled(theme.muted.alpha(0.5), 2.0)
            };
            let app = self
                .windows
                .get(win)
                .map(crate::state::app_id)
                .or_else(|| self.handoff.windows.remote_app(*win))
                .unwrap_or_default();
            let icon = self.launcher.app_icon(&app, 16);
            if let crate::ui::IconState::Ready(icon) = &icon {
                push_image(&mut out, renderer, icon, (mark_rect.x, mark_rect.y), self.scale);
            } else if icon.is_missing() {
                push_shape(&mut out, shapes, &mark_rect, mark_shape);
            }
            if marked {
                // It asks for attention: outlined and tinted in the warning colour.
                let warning =
                    Shape { border_width: 1.5, border: theme.warning, ..Shape::filled(theme.warning.alpha(0.16), 4.0) };
                push_shape(&mut out, shapes, &tab, warning);
            }
            if active {
                // The shown tab: tinted, with an accent line along the bottom.
                let underline = Rect::new(tab.x + 2.0, tab.bottom() - 2.0, tab.w - 4.0, 2.0);
                let line = Shape { radius: 1.0, fill: theme.accent_line(), ..Default::default() };
                push_shape(&mut out, shapes, &underline, line);
                let tint = if focused { theme.accent.alpha(0.12) } else { theme.surface_raised };
                push_shape(&mut out, shapes, &tab, Shape::filled(tint, 4.0));
            }
        }
        push_shape(&mut out, shapes, &strip.rect, Shape::filled(theme.background.alpha(0.6), theme.radius));
        out
    }

    /// The pointer and what it drags, drawn by us when Tileception owns the
    /// screen.
    pub fn cursor_elements(&mut self, renderer: &mut GlesRenderer, cursors: &mut Cursors) -> Vec<OutputElement> {
        // The pointer is on another machine.
        if self.handoff.forwarding.is_some() || self.handoff.away || self.pointer_hidden_by_page() {
            return Vec::new();
        }
        let mut elements = self.computer_pointer_elements(renderer, cursors);
        elements.extend(self.pointer_elements(renderer, cursors));
        elements.extend(self.drag_elements(renderer));
        elements
    }

    /// The agent's pointer, while it has one: the theme's arrow with a
    /// square of the accent beside it, so the person sees which is whose.
    fn computer_pointer_elements(&mut self, renderer: &mut GlesRenderer, cursors: &mut Cursors) -> Vec<OutputElement> {
        // Only while an agent may use the screen, as stopping it takes its
        // pointer away, and on the screen it works on.
        if !self.computer_in_control() || !self.is_active_output() {
            return Vec::new();
        }
        let scale = self.scale;
        let screens = self.screen_scales();
        let Some(agent) = self.computer.seat.as_mut() else { return Vec::new() };
        if agent.arrow.as_ref().map(|(made_for, _, _)| *made_for) != Some(scale.to_bits()) {
            let (frame, _) = cursors.for_scale(scale, &screens).shape(smithay::input::pointer::CursorIcon::Default);
            let buffer = smithay::backend::renderer::element::memory::MemoryRenderBuffer::from_slice(
                &frame.pixels,
                smithay::backend::allocator::Fourcc::Abgr8888,
                (frame.width as i32, frame.height as i32),
                1,
                smithay::utils::Transform::Normal,
                None,
            );
            agent.arrow = Some((scale.to_bits(), buffer, frame.hotspot));
        }
        let (pos, badge) = (agent.pointer, agent.badge.clone());
        let Some((_, buffer, hotspot)) = agent.arrow.clone() else { return Vec::new() };
        let position = ((pos.x * scale).round() - f64::from(hotspot.x), (pos.y * scale).round() - f64::from(hotspot.y));
        let square = physical(&Rect::new(pos.x + 11.0, pos.y + 15.0, 9.0, 9.0), scale);
        let mut elements = vec![OutputElement::Solid(SolidColorRenderElement::new(
            badge,
            square,
            0usize,
            self.theme.accent.0,
            Kind::Cursor,
        ))];
        let arrow =
            MemoryRenderBufferRenderElement::from_buffer(renderer, position, &buffer, None, None, None, Kind::Cursor);
        elements.extend(arrow.map(OutputElement::Memory));
        elements
    }

    /// The pointer: the client's own cursor surface when it set one,
    /// otherwise the theme's arrow.
    fn pointer_elements(&mut self, renderer: &mut GlesRenderer, cursors: &mut Cursors) -> Vec<OutputElement> {
        use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
        if self.draws_lock_screen() {
            self.cursor_status = CursorImageStatus::default_named();
        }
        // Finding it lays out what is under the pointer: once a frame.
        let shell_cursor = self.shell_pointer_cursor();
        // Over another machine's window: the pointer its program chose.
        if !self.draws_lock_screen()
            && shell_cursor.is_none()
            && let Some(elements) = self.remote_cursor_elements(renderer)
        {
            return elements;
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor_status
            && !surface.alive()
        {
            self.cursor_status = CursorImageStatus::default_named();
        }
        // Enlarged with the area while one is presented.
        let pos = self.zoom_pointer();
        let scale = self.scale;
        let cursor = cursors.for_scale(scale, &self.screen_scales());
        // Grown by shaking the mouse, or bursting.
        if let Some(elements) = self.shaken_pointer(renderer, cursor, pos) {
            return elements;
        }
        let mut next_frame = None;
        let status = shell_cursor.map(CursorImageStatus::Named).unwrap_or_else(|| self.cursor_status.clone());
        let elements = match &status {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Surface(surface) => {
                let hotspot = smithay::wayland::compositor::with_states(surface, |states| {
                    states
                        .data_map
                        .get::<std::sync::Mutex<CursorImageAttributes>>()
                        .and_then(|attributes| attributes.lock().ok().map(|attributes| attributes.hotspot))
                        .unwrap_or_default()
                });
                let origin = physical_point((pos.x - hotspot.x as f64, pos.y - hotspot.y as f64), scale);
                let surfaces = render_elements_from_surface_tree(renderer, surface, origin, 1.0, 1.0, Kind::Cursor);
                enlarged(surfaces, origin, scale).collect()
            }
            CursorImageStatus::Named(icon) => {
                // The theme's image is loaded at the scale, its hotspot in its own pixels.
                let (frame, next) = cursor.shape(*icon);
                let (buffer, hot) = (frame.buffer, frame.hotspot);
                next_frame = next;
                let position = ((pos.x * scale).round() - hot.x as f64, (pos.y * scale).round() - hot.y as f64);
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    position,
                    &buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                )
                .map(|element| vec![OutputElement::Memory(element)])
                .unwrap_or_default()
            }
        };
        if let Some(wait) = next_frame {
            self.wake_for_cursor(wait);
        }
        elements
    }

    /// Asks for a frame when an animated pointer's next picture is due:
    /// nothing else may change on screen meanwhile.
    pub(crate) fn wake_for_cursor(&mut self, wait: std::time::Duration) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if self.cursor_wake_pending {
            return;
        }
        self.cursor_wake_pending = true;
        let inserted = self.loop_handle.insert_source(Timer::from_duration(wait), |_, _, state| {
            state.cursor_wake_pending = false;
            state.schedule_render();
            TimeoutAction::Drop
        });
        if inserted.is_err() {
            self.cursor_wake_pending = false;
        }
    }

    /// A window scaled into `content`, which is where its visible geometry goes.
    pub fn picture(&self, renderer: &mut GlesRenderer, window_id: WindowId, content: &Rect) -> Vec<OutputElement> {
        self.picture_faded(renderer, window_id, content, 1.0)
    }

    /// Renders a window preview at the given opacity.
    pub fn picture_faded(
        &self,
        renderer: &mut GlesRenderer,
        window_id: WindowId,
        content: &Rect,
        alpha: f32,
    ) -> Vec<OutputElement> {
        self.picture_rounded(renderer, window_id, content, alpha, None)
    }

    /// Renders a window preview, optionally masked to `round` or downscaled with the shrink shader.
    fn picture_rounded(
        &self,
        renderer: &mut GlesRenderer,
        window_id: WindowId,
        content: &Rect,
        alpha: f32,
        round: Option<&Round>,
    ) -> Vec<OutputElement> {
        if let Some(geo) = self.window_geometry(window_id).filter(|_| self.handoff.windows.is_remote(window_id)) {
            let shown = (f64::from(geo.size.w), f64::from(geo.size.h));
            return self.remote_elements(renderer, window_id, content, shown, alpha);
        }
        let Some(window) = self.windows.get(&window_id) else { return Vec::new() };
        let geo = window.geometry();
        if geo.size.w <= 0 || geo.size.h <= 0 {
            return Vec::new();
        }
        // From the window's logical size to the content's physical one.
        let output_scale = self.scale;
        let scale =
            Scale { x: content.w / geo.size.w as f64 * output_scale, y: content.h / geo.size.h as f64 * output_scale };
        let origin = physical_point(
            (
                content.x - geo.loc.x as f64 * content.w / geo.size.w as f64,
                content.y - geo.loc.y as f64 * content.h / geo.size.h as f64,
            ),
            output_scale,
        );
        let crop = physical(content, output_scale);
        let shrink = if round.is_none() { self.shrink_program(renderer) } else { None };
        let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
            window.render_elements(renderer, origin, Scale::from(1.0), alpha);
        surfaces
            .into_iter()
            .filter_map(|surface| match round {
                Some(round) => {
                    match crate::rounded::round(&round.program, surface, origin, scale, round.outline, round.radius) {
                        crate::rounded::Cut::Rounded(rounded) => {
                            CropRenderElement::from_element(rounded, 1.0, crop).map(OutputElement::RoundedCropped)
                        }
                        crate::rounded::Cut::Plain(scaled) => {
                            CropRenderElement::from_element(scaled, 1.0, crop).map(OutputElement::Scaled)
                        }
                    }
                }
                None => match crate::shrink::shrink(shrink.as_ref(), surface, origin, scale) {
                    crate::shrink::Cut::Shrunk(shrunk) => {
                        CropRenderElement::from_element(shrunk, 1.0, crop).map(OutputElement::ShrunkCropped)
                    }
                    crate::shrink::Cut::Plain(scaled) => {
                        CropRenderElement::from_element(scaled, 1.0, crop).map(OutputElement::Scaled)
                    }
                },
            })
            .collect()
    }

    /// X11 menus and tooltips, at the place they chose. Those of windows
    /// shown elsewhere are drawn there.
    fn x11_overlay_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let mut elements = Vec::new();
        for overlay in self.x11_overlays.iter().rev() {
            if self.handoff.windows.overlay_is_away(overlay) {
                continue;
            }
            let Some(surface) = overlay.wl_surface() else { continue };
            let Some((loc, scale)) = self.overlay_transform(overlay) else { continue };
            let origin = physical_point((loc.x, loc.y), self.scale);
            let surfaces = render_elements_from_surface_tree(renderer, &surface, origin, 1.0, 1.0, Kind::Unspecified);
            elements.extend(enlarged(surfaces, origin, self.scale * scale.0));
        }
        elements
    }
}

/// A live window's popups, which may reach past the window's own rectangle.
/// X11 windows draw their menus as separate overlays instead.
fn popup_elements(
    renderer: &mut GlesRenderer,
    window: &smithay::desktop::Window,
    drawn: &Drawn,
    scale: f64,
) -> Vec<OutputElement> {
    let Some(toplevel) = window.toplevel() else { return Vec::new() };
    smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
        .flat_map(|(popup, offset)| {
            let loc = (window.geometry().loc + offset - popup.geometry().loc).to_f64();
            let origin =
                physical_point((drawn.origin.x + loc.x * drawn.scale.0, drawn.origin.y + loc.y * drawn.scale.1), scale);
            let surfaces =
                render_elements_from_surface_tree(renderer, popup.wl_surface(), origin, 1.0, 1.0, Kind::Unspecified);
            enlarged(surfaces, origin, scale * drawn.scale.0)
        })
        .collect()
}

/// Parameters for masking a tiled window's surfaces to a rounded rectangle.
#[derive(Debug, Clone)]
pub(crate) struct Round {
    program: smithay::backend::renderer::gles::GlesTexProgram,
    /// Physical pixels.
    outline: Rectangle<i32, Physical>,
    radius: f32,
}

impl Tileception {
    /// Returns the downscaling shader, compiling it on first use.
    fn shrink_program(&self, renderer: &mut GlesRenderer) -> Option<smithay::backend::renderer::gles::GlesTexProgram> {
        self.shrink
            .get_or_init(|| {
                crate::shrink::compile(renderer).map_err(|error| tracing::error!("shrink shader: {error}")).ok()
            })
            .clone()
    }

    /// Returns rounded-corner shader parameters for `content`, compiling the shader on first use.
    fn round_corners(&self, renderer: &mut GlesRenderer, content: &Rect) -> Option<Round> {
        let program = self
            .rounded
            .get_or_init(|| {
                crate::rounded::compile(renderer)
                    .map_err(|error| tracing::error!("rounded corner shader: {error}"))
                    .ok()
            })
            .clone()?;
        Some(Round { program, outline: physical(content, self.scale), radius: self.theme.radius * self.scale as f32 })
    }
}

/// Renders a live window at the given opacity, optionally masked to `round`.
fn live_faded(
    renderer: &mut GlesRenderer,
    window: &smithay::desktop::Window,
    drawn: &Drawn,
    scale: f64,
    alpha: f32,
    round: Option<&Round>,
) -> Vec<OutputElement> {
    let origin = physical_point((drawn.origin.x, drawn.origin.y), scale);
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = match window.toplevel() {
        Some(toplevel) => {
            render_elements_from_surface_tree(renderer, toplevel.wl_surface(), origin, 1.0, alpha, Kind::Unspecified)
        }
        None => window.render_elements(renderer, origin, Scale::from(1.0), alpha),
    };
    let enlarge = scale * drawn.scale.0;
    match round {
        Some(round) => surfaces
            .into_iter()
            .map(|surface| {
                match crate::rounded::round(
                    &round.program,
                    surface,
                    origin,
                    enlarge.into(),
                    round.outline,
                    round.radius,
                ) {
                    crate::rounded::Cut::Rounded(rounded) => OutputElement::Rounded(rounded),
                    crate::rounded::Cut::Plain(plain) => OutputElement::Live(plain),
                }
            })
            .collect(),
        None => enlarged(surfaces, origin, enlarge).collect(),
    }
}

/// Client surfaces made at `origin` with their offsets in logical pixels,
/// enlarged by the output's scale about that point. A client that drew for
/// the scale has as many buffer pixels as this takes, so it stays sharp.
pub fn enlarged(
    surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
    origin: Point<i32, Physical>,
    scale: f64,
) -> impl Iterator<Item = OutputElement> {
    surfaces
        .into_iter()
        .map(move |surface| OutputElement::Live(RescaleRenderElement::from_element(surface, origin, scale)))
}

pub fn push_shape(out: &mut Vec<OutputElement>, shapes: Option<&Shapes>, rect: &Rect, shape: Shape) {
    if let Some(element) = shapes.and_then(|shapes| shapes.element(rect, shape)) {
        out.push(OutputElement::Shape(element));
    }
}

/// An image rasterised at the output's scale, its top left at `position` in
/// logical pixels, drawn one buffer pixel to one screen pixel.
pub fn push_image(
    out: &mut Vec<OutputElement>,
    renderer: &mut GlesRenderer,
    buffer: &smithay::backend::renderer::element::memory::MemoryRenderBuffer,
    position: (f64, f64),
    scale: f64,
) {
    let position = ((position.0 * scale).round(), (position.1 * scale).round());
    if let Ok(element) =
        MemoryRenderBufferRenderElement::from_buffer(renderer, position, buffer, None, None, None, Kind::Unspecified)
    {
        out.push(OutputElement::Memory(element));
    }
}

/// The wallpaper, under the one it replaces while that fades out.
pub fn push_wallpaper(
    out: &mut Vec<OutputElement>,
    renderer: &mut GlesRenderer,
    drawn: &crate::wallpaper::Drawn,
    position: (f64, f64),
    scale: f64,
) {
    let position = ((position.0 * scale).round(), (position.1 * scale).round());
    let layers = drawn.previous.iter().map(|(buffer, alpha)| (buffer, Some(*alpha))).chain([(&drawn.buffer, None)]);
    for (buffer, alpha) in layers {
        if let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            position,
            buffer,
            alpha,
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OutputElement::Memory(element));
        }
    }
}

/// A point in logical pixels, in whole physical ones.
pub fn physical_point(point: (f64, f64), scale: f64) -> Point<i32, Physical> {
    ((point.0 * scale).round() as i32, (point.1 * scale).round() as i32).into()
}

/// Elements cut to `rect` (logical pixels); those wholly outside it go.
pub(crate) fn clip_elements(elements: Vec<OutputElement>, rect: &Rect, scale: f64) -> Vec<OutputElement> {
    let crop = physical(rect, scale);
    elements
        .into_iter()
        .filter_map(|element| {
            let inner = match element {
                OutputElement::Live(element) => AreaElement::Live(element),
                OutputElement::Scaled(element) => AreaElement::Scaled(element),
                OutputElement::Rounded(element) => AreaElement::Rounded(element),
                OutputElement::RoundedCropped(element) => AreaElement::RoundedCropped(element),
                OutputElement::ShrunkCropped(element) => AreaElement::ShrunkCropped(element),
                OutputElement::Solid(element) => AreaElement::Solid(element),
                OutputElement::Memory(element) => AreaElement::Memory(element),
                OutputElement::Shape(element) => AreaElement::Shape(element),
                OutputElement::Texture(element) => AreaElement::Texture(element),
                other => return Some(other),
            };
            CropRenderElement::from_element(inner, 1.0, crop).map(OutputElement::Clipped)
        })
        .collect()
}

/// Whether the frame must cover a corner of a surface the shader could not cut.
fn plain_touches_corners(
    surfaces: &[OutputElement],
    frame: &Rect,
    area: Option<Rect>,
    radius: f32,
    scale: f64,
) -> bool {
    let corners = crate::rounded::corners(physical(frame, scale), radius * scale as f32);
    let clip = area.map(|area| physical(&area, scale));
    surfaces.iter().any(|surface| {
        if !matches!(surface, OutputElement::Live(_) | OutputElement::Scaled(_) | OutputElement::ShrunkCropped(_)) {
            return false;
        }
        let geometry = surface.geometry(1.0.into());
        corners.iter().any(|corner| {
            corner.intersection(geometry).is_some_and(|overlap| {
                !overlap.is_empty() && clip.is_none_or(|clip| overlap.intersection(clip).is_some())
            })
        })
    })
}

/// Cuts elements to `rect`, as `clip_elements` does, but also those an area
/// would not cut: the pieces of a tile's background each need their own cut.
fn crop_elements(elements: Vec<OutputElement>, rect: &Rect, scale: f64) -> Vec<OutputElement> {
    let crop = physical(rect, scale);
    elements
        .into_iter()
        .filter_map(|element| match element {
            OutputElement::Shape(element) => {
                CropRenderElement::from_element(AreaElement::Shape(element), 1.0, crop).map(OutputElement::Clipped)
            }
            other => Some(other),
        })
        .collect()
}

/// Where two rectangles overlap, if they do.
pub(crate) fn intersection(one: &Rect, other: &Rect) -> Option<Rect> {
    let (left, top) = (one.x.max(other.x), one.y.max(other.y));
    let (right, bottom) = (one.right().min(other.right()), one.bottom().min(other.bottom()));
    (right > left && bottom > top).then(|| Rect::new(left, top, right - left, bottom - top))
}

/// The parts of `outer` that `hole` leaves uncovered: up to four bands, the
/// top and bottom ones full width. Slivers under half a pixel are left out.
fn around(outer: &Rect, hole: &Rect) -> Vec<Rect> {
    const SLIVER: f64 = 0.5;
    let Some(hole) = intersection(outer, hole) else { return vec![*outer] };
    let bands = [
        Rect::new(outer.x, outer.y, outer.w, hole.y - outer.y),
        Rect::new(outer.x, hole.bottom(), outer.w, outer.bottom() - hole.bottom()),
        Rect::new(outer.x, hole.y, hole.x - outer.x, hole.h),
        Rect::new(hole.right(), hole.y, outer.right() - hole.right(), hole.h),
    ];
    bands.into_iter().filter(|band| band.w >= SLIVER && band.h >= SLIVER).collect()
}

/// A rectangle in logical pixels, in whole physical ones.
pub fn physical(rect: &Rect, scale: f64) -> Rectangle<i32, Physical> {
    let left = (rect.x * scale).round() as i32;
    let top = (rect.y * scale).round() as i32;
    let right = (rect.right() * scale).round() as i32;
    let bottom = (rect.bottom() * scale).round() as i32;
    Rectangle::new((left, top).into(), ((right - left).max(0), (bottom - top).max(0)).into())
}

pub fn solid(rect: &Rect, colour: [f32; 4], scale: f64) -> OutputElement {
    OutputElement::Solid(SolidColorRenderElement::new(
        Id::new(),
        physical(rect, scale),
        0usize,
        colour,
        Kind::Unspecified,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuple(rect: &Rect) -> (f64, f64, f64, f64) {
        (rect.x, rect.y, rect.w, rect.h)
    }

    #[test]
    fn a_window_that_fills_its_tile_leaves_no_background() {
        let tile = Rect::new(10.0, 10.0, 400.0, 300.0);
        assert!(around(&tile, &tile).is_empty());
        // Rounding of a scaled window leaves no sliver either.
        assert!(around(&tile, &Rect::new(10.2, 10.0, 399.8, 300.0)).is_empty());
    }

    #[test]
    fn a_smaller_window_leaves_the_background_around_it() {
        let tile = Rect::new(0.0, 0.0, 400.0, 300.0);
        let window = Rect::new(100.0, 50.0, 200.0, 100.0);
        let bands: Vec<_> = around(&tile, &window).iter().map(tuple).collect();
        assert_eq!(
            bands,
            vec![
                (0.0, 0.0, 400.0, 50.0),
                (0.0, 150.0, 400.0, 150.0),
                (0.0, 50.0, 100.0, 100.0),
                (300.0, 50.0, 100.0, 100.0)
            ]
        );
    }

    #[test]
    fn a_window_elsewhere_leaves_the_whole_background() {
        let tile = Rect::new(0.0, 0.0, 400.0, 300.0);
        let bands: Vec<_> = around(&tile, &Rect::new(500.0, 0.0, 100.0, 100.0)).iter().map(tuple).collect();
        assert_eq!(bands, vec![tuple(&tile)]);
    }
}
