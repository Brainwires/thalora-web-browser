//! Font shaping, text measurement, and glyph rasterization via `cosmic-text`.

use std::sync::LazyLock;

use cosmic_text::{
    Attrs, Buffer, Color as CosmicColor, Family, FontSystem, Metrics, Shaping, Style, SwashCache,
    Weight, Wrap,
};
use parking_lot::Mutex;
use tiny_skia::{Pixmap, Rect};

use crate::color::Rgba;

static FONT_SYSTEM: LazyLock<Mutex<FontSystem>> = LazyLock::new(|| {
    let fs = FontSystem::new();
    Mutex::new(fs)
});

static SWASH_CACHE: LazyLock<Mutex<SwashCache>> = LazyLock::new(|| Mutex::new(SwashCache::new()));

/// Text styling parameters used for both layout measurement and painting.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub font_size: f32,
    pub line_height: f32,
    pub font_family: String,
    pub font_weight: u16,
    pub italic: bool,
    pub color: Rgba,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            line_height: 1.25,
            font_family: "sans-serif".to_string(),
            font_weight: 400,
            italic: false,
            color: Rgba::BLACK,
        }
    }
}

impl TextStyle {
    fn cosmic_family(&self) -> Family<'_> {
        let primary = self
            .font_family
            .split(',')
            .next()
            .unwrap_or("sans-serif")
            .trim()
            .trim_matches(|c| c == '"' || c == '\'');
        match primary.to_ascii_lowercase().as_str() {
            "" | "sans-serif" | "system-ui" | "-apple-system" | "blinkmacsystemfont" => {
                Family::SansSerif
            }
            "serif" => Family::Serif,
            "monospace" | "ui-monospace" => Family::Monospace,
            "cursive" => Family::Cursive,
            "fantasy" => Family::Fantasy,
            _ => Family::Name(primary),
        }
    }

    fn cosmic_attrs(&self) -> Attrs<'_> {
        Attrs::new()
            .family(self.cosmic_family())
            .weight(Weight(self.font_weight))
            .style(if self.italic {
                Style::Italic
            } else {
                Style::Normal
            })
    }

    fn metrics(&self) -> Metrics {
        let size = self.font_size.max(1.0);
        let lh = (size * self.line_height.max(1.0)).max(size);
        Metrics::new(size, lh)
    }
}

/// Measures wrapped text dimensions `(width, height)` in CSS pixels.
pub fn measure_text(text: &str, style: &TextStyle, max_width: Option<f32>) -> (f32, f32) {
    if text.is_empty() {
        return (0.0, 0.0);
    }
    let mut fs = FONT_SYSTEM.lock();
    let metrics = style.metrics();
    let mut buffer = Buffer::new(&mut fs, metrics);
    buffer.set_wrap(&mut fs, Wrap::WordOrGlyph);
    buffer.set_size(&mut fs, max_width, None);
    buffer.set_text(&mut fs, text, &style.cosmic_attrs(), Shaping::Advanced);
    buffer.shape_until_scroll(&mut fs, false);

    let mut width = 0.0_f32;
    let mut lines = 0usize;
    for run in buffer.layout_runs() {
        width = width.max(run.line_w);
        lines += 1;
    }
    let height = if lines == 0 {
        metrics.line_height
    } else {
        lines as f32 * metrics.line_height
    };
    if let Some(mw) = max_width {
        width = width.min(mw);
    }
    // Fallback if headless environment has zero system fonts installed
    if width <= 0.0 && !text.trim().is_empty() {
        let est_char = style.font_size * 0.58;
        let raw_w = text.chars().count() as f32 * est_char;
        if let Some(mw) = max_width
            && mw > est_char
        {
            let est_lines = (raw_w / mw).ceil().max(1.0);
            return (raw_w.min(mw), est_lines * metrics.line_height);
        }
        return (raw_w, metrics.line_height);
    }
    (width.ceil(), height.ceil())
}

/// Draws shaped text onto `pixmap` at `(x, y)` within `max_width`, clipped to `clip`.
pub fn draw_text(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    max_width: f32,
    style: &TextStyle,
    clip: Option<Rect>,
) {
    if text.is_empty() || style.color.is_transparent() || max_width <= 0.0 {
        return;
    }
    let mut fs = FONT_SYSTEM.lock();
    let mut cache = SWASH_CACHE.lock();
    let metrics = style.metrics();
    let mut buffer = Buffer::new(&mut fs, metrics);
    buffer.set_wrap(&mut fs, Wrap::WordOrGlyph);
    buffer.set_size(&mut fs, Some(max_width.max(1.0)), None);
    buffer.set_text(&mut fs, text, &style.cosmic_attrs(), Shaping::Advanced);
    buffer.shape_until_scroll(&mut fs, false);

    let px_w = pixmap.width() as i32;
    let px_h = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let c = style.color;
    let cosmic_color = CosmicColor::rgba(c.r, c.g, c.b, c.a);

    buffer.draw(&mut fs, &mut cache, cosmic_color, |gx, gy, w, h, color| {
        if color.a() == 0 {
            return;
        }
        let px = x.round() as i32 + gx;
        let py = y.round() as i32 + gy;
        let src_a = (color.a() as f32) / 255.0;
        let src_r = color.r() as f32;
        let src_g = color.g() as f32;
        let src_b = color.b() as f32;

        for dy in 0..(h as i32) {
            let cy = py + dy;
            if cy < 0 || cy >= px_h {
                continue;
            }
            for dx in 0..(w as i32) {
                let cx = px + dx;
                if cx < 0 || cx >= px_w {
                    continue;
                }
                if let Some(clip_rect) = clip
                    && ((cx as f32) < clip_rect.left()
                        || (cx as f32) >= clip_rect.right()
                        || (cy as f32) < clip_rect.top()
                        || (cy as f32) >= clip_rect.bottom())
                {
                    continue;
                }
                let idx = ((cy * px_w + cx) * 4) as usize;
                // tiny-skia stores premultiplied RGBA
                let inv_a = 1.0 - src_a;
                let dst_r = data[idx] as f32;
                let dst_g = data[idx + 1] as f32;
                let dst_b = data[idx + 2] as f32;
                let dst_a = data[idx + 3] as f32;

                data[idx] = (src_r * src_a + dst_r * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 1] = (src_g * src_a + dst_g * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 2] = (src_b * src_a + dst_b * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 3] = (src_a * 255.0 + dst_a * inv_a).clamp(0.0, 255.0) as u8;
            }
        }
    });
}
