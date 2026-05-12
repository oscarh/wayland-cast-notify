use anyhow::{anyhow, Result};
use smithay_client_toolkit::{
    compositor::{CompositorState, SurfaceData},
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface, LayerSurfaceData,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{
        wl_output::WlOutput, wl_region::WlRegion, wl_shm::Format, wl_surface::WlSurface,
    },
    Dispatch, QueueHandle,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;

use crate::capture::CaptureTarget;
use crate::config::{Config, Position, Rgba};

pub struct Overlay {
    pub target: CaptureTarget,
    pub layer: LayerSurface,
    pool: SlotPool,
    configured_size: Option<(u32, u32)>,
    needs_redraw: bool,
}

impl Overlay {
    pub fn new<D>(
        qh: &QueueHandle<D>,
        compositor: &CompositorState,
        layer_shell: &LayerShell,
        shm: &Shm,
        output: WlOutput,
        target: CaptureTarget,
    ) -> Result<Self>
    where
        D: Dispatch<WlSurface, SurfaceData>
            + Dispatch<WlRegion, ()>
            + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
            + 'static,
    {
        let surface = compositor.create_surface(qh);

        // Empty input region → click-through. The compositor.create_region API on
        // SCTK 0.19 returns a WlRegion which is empty until rectangles are added.
        let region = compositor.wl_compositor().create_region(qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();

        let layer = layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("wayland-cast-notify"),
            Some(&output),
        );

        let rect = target.rect;
        layer.set_size(rect.w, rect.h);
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        // Margins shift the surface; for a rect at (x, y) we want left=x, top=y.
        layer.set_margin(rect.y, 0, 0, rect.x);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_exclusive_zone(-1);
        layer.commit();

        let pool = SlotPool::new(
            (rect.w as usize).max(1) * (rect.h as usize).max(1) * 4,
            shm,
        )
        .map_err(|e| anyhow!("creating shm pool: {e}"))?;

        Ok(Self {
            target,
            layer,
            pool,
            configured_size: None,
            needs_redraw: true,
        })
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    pub fn on_configure(&mut self, width: u32, height: u32) {
        self.configured_size = Some((width, height));
        self.needs_redraw = true;
    }

    pub fn draw(&mut self, config: &Config, text: &mut TextRenderer) -> Result<()> {
        if !self.needs_redraw {
            return Ok(());
        }
        let Some((width, height)) = self.configured_size else {
            return Ok(());
        };
        if width == 0 || height == 0 {
            return Ok(());
        }

        let stride = width as i32 * 4;
        let (buffer, canvas) = self
            .pool
            .create_buffer(width as i32, height as i32, stride, Format::Argb8888)
            .map_err(|e| anyhow!("creating buffer: {e}"))?;

        // tiny-skia owns its pixel layout (RGBA). Draw into an owned pixmap
        // and then byte-swap into the wl_shm ARGB8888 (=BGRA on little-endian) buffer.
        let mut pixmap = tiny_skia::Pixmap::new(width, height)
            .ok_or_else(|| anyhow!("Pixmap::new failed for {}x{}", width, height))?;
        pixmap.fill(tiny_skia::Color::TRANSPARENT);

        draw_border(&mut pixmap, config.border.color, config.border.thickness);
        draw_label(&mut pixmap, config, text);

        // RGBA premultiplied → BGRA (ARGB8888 little-endian). Swap R and B bytes.
        let src = pixmap.data();
        for (i, chunk) in canvas.chunks_exact_mut(4).enumerate() {
            let r = src[i * 4];
            let g = src[i * 4 + 1];
            let b = src[i * 4 + 2];
            let a = src[i * 4 + 3];
            chunk[0] = b;
            chunk[1] = g;
            chunk[2] = r;
            chunk[3] = a;
        }

        let surface = self.layer.wl_surface();
        buffer
            .attach_to(surface)
            .map_err(|e| anyhow!("attaching buffer: {e}"))?;
        surface.damage_buffer(0, 0, width as i32, height as i32);
        surface.commit();

        tracing::debug!(
            output = %self.target.output_name,
            w = width,
            h = height,
            "frame drawn"
        );

        self.needs_redraw = false;
        Ok(())
    }
}

fn draw_border(pixmap: &mut tiny_skia::Pixmap, color: Rgba, thickness: u32) {
    if thickness == 0 {
        return;
    }
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let t = thickness as f32;
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(color.as_color());
    paint.anti_alias = false;

    let rects = [
        tiny_skia::Rect::from_xywh(0.0, 0.0, w, t),         // top
        tiny_skia::Rect::from_xywh(0.0, h - t, w, t),       // bottom
        tiny_skia::Rect::from_xywh(0.0, 0.0, t, h),         // left
        tiny_skia::Rect::from_xywh(w - t, 0.0, t, h),       // right
    ];
    for r in rects.into_iter().flatten() {
        pixmap.fill_rect(r, &paint, tiny_skia::Transform::identity(), None);
    }
}

fn draw_label(pixmap: &mut tiny_skia::Pixmap, config: &Config, text: &mut TextRenderer) {
    let msg = &config.message;
    if msg.text.is_empty() {
        return;
    }

    let (text_w, text_h) = text.measure(&msg.text, msg.font_size as f32);
    let padding = (msg.font_size / 3).max(4);
    let box_w = text_w + padding * 2;
    let box_h = text_h + padding;

    let pix_w = pixmap.width();
    let pix_h = pixmap.height();
    if box_w >= pix_w || box_h >= pix_h {
        return;
    }

    let margin = config.border.thickness + 4;
    let (x, y) = match msg.position {
        Position::Top => ((pix_w - box_w) / 2, margin),
        Position::Bottom => ((pix_w - box_w) / 2, pix_h - box_h - margin),
        Position::TopLeft => (margin, margin),
        Position::TopRight => (pix_w - box_w - margin, margin),
        Position::BottomLeft => (margin, pix_h - box_h - margin),
        Position::BottomRight => (pix_w - box_w - margin, pix_h - box_h - margin),
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(msg.background.as_color());
    paint.anti_alias = false;
    if let Some(r) = tiny_skia::Rect::from_xywh(x as f32, y as f32, box_w as f32, box_h as f32) {
        pixmap.fill_rect(r, &paint, tiny_skia::Transform::identity(), None);
    }

    let text_x = x + padding;
    let text_y = y + padding / 2;
    text.render(pixmap, &msg.text, msg.font_size as f32, text_x, text_y, msg.font_color);
}

pub struct TextRenderer {
    font_system: cosmic_text::FontSystem,
    swash_cache: cosmic_text::SwashCache,
}

impl TextRenderer {
    pub fn new() -> Self {
        Self {
            font_system: cosmic_text::FontSystem::new(),
            swash_cache: cosmic_text::SwashCache::new(),
        }
    }

    fn buffer(&mut self, text: &str, font_size: f32) -> cosmic_text::Buffer {
        let metrics = cosmic_text::Metrics::new(font_size, font_size * 1.2);
        let mut buffer = cosmic_text::Buffer::new(&mut self.font_system, metrics);
        buffer.set_size(None, None);
        buffer.set_text(
            text,
            &cosmic_text::Attrs::new().family(cosmic_text::Family::SansSerif),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    pub fn measure(&mut self, text: &str, font_size: f32) -> (u32, u32) {
        let buffer = self.buffer(text, font_size);
        let mut max_w: f32 = 0.0;
        let mut total_h: f32 = 0.0;
        for run in buffer.layout_runs() {
            max_w = max_w.max(run.line_w);
            total_h = run.line_y + run.line_height;
        }
        (max_w.ceil() as u32, total_h.ceil() as u32)
    }

    pub fn render(
        &mut self,
        pixmap: &mut tiny_skia::Pixmap,
        text: &str,
        font_size: f32,
        x: u32,
        y: u32,
        color: Rgba,
    ) {
        let mut buffer = self.buffer(text, font_size);
        let cosmic_color = cosmic_text::Color::rgba(color.r, color.g, color.b, color.a);
        let pix_w = pixmap.width() as i32;
        let pix_h = pixmap.height() as i32;
        let pixels = pixmap.pixels_mut();

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            cosmic_color,
            |gx, gy, gw, gh, gcolor| {
                let a = gcolor.a();
                if a == 0 {
                    return;
                }
                let r = gcolor.r();
                let g = gcolor.g();
                let b = gcolor.b();
                for dy in 0..gh as i32 {
                    for dx in 0..gw as i32 {
                        let px = x as i32 + gx + dx;
                        let py = y as i32 + gy + dy;
                        if px < 0 || py < 0 || px >= pix_w || py >= pix_h {
                            continue;
                        }
                        let idx = (py * pix_w + px) as usize;
                        let dst = &mut pixels[idx];
                        let dst_a = dst.alpha() as u32;
                        let src_a = a as u32;
                        let inv_a = 255 - src_a;
                        // src is straight (non-premultiplied) from cosmic-text;
                        // blend with destination using over-operator.
                        let blend = |s: u8, d: u8| -> u8 {
                            ((s as u32 * src_a + d as u32 * inv_a) / 255) as u8
                        };
                        let nr = blend(r, dst.red());
                        let ng = blend(g, dst.green());
                        let nb = blend(b, dst.blue());
                        let na = (src_a + dst_a * inv_a / 255).min(255) as u8;
                        *dst = tiny_skia::PremultipliedColorU8::from_rgba(nr, ng, nb, na)
                            .unwrap_or(*dst);
                    }
                }
            },
        );
    }
}
