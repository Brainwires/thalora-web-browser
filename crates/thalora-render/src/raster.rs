//! Headless `tiny-skia` rasterizer for [`DisplayList`].
//!
//! Draws solid backgrounds, rounded corners, borders, box-shadows, shaped
//! `cosmic-text` text runs, **real decoded `<img>` bitmaps** (with alt-text
//! fallback when unloaded), and optional **Set-of-Mark (`[eN]`)** overlay
//! badges without mutating the DOM.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use tiny_skia::{
    Color, FillRule, FilterQuality, IntSize, Mask, Paint, PathBuilder, Pixmap, PixmapPaint,
    Rect as SkiaRect, Stroke, Transform,
};

use crate::color::Rgba;
use crate::display_list::{DisplayCommand, DisplayList};
use crate::layout::Rect;
use crate::text::{TextStyle, draw_text};

/// Tallest full-page screenshot supported (CSS pixels).
pub const MAX_FULL_PAGE_HEIGHT: u32 = 16_000;

/// Decoded RGBA image data ready to blit onto a `Pixmap`.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl DecodedImage {
    /// Decodes PNG / JPEG / GIF / WebP / BMP / ICO / TIFF bytes into RGBA8.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| anyhow!("image decode failed: {e}"))?
            .to_rgba8();
        let (width, height) = img.dimensions();
        Ok(Self {
            width,
            height,
            rgba: img.into_raw(),
        })
    }

    fn to_pixmap(&self) -> Option<Pixmap> {
        let mut pixmap = Pixmap::new(self.width.max(1), self.height.max(1))?;
        let dst = pixmap.data_mut();
        // Convert straight RGBA to premultiplied RGBA expected by tiny-skia
        for (src_px, dst_px) in self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let a = src_px[3] as f32 / 255.0;
            dst_px[0] = (src_px[0] as f32 * a).round() as u8;
            dst_px[1] = (src_px[1] as f32 * a).round() as u8;
            dst_px[2] = (src_px[2] as f32 * a).round() as u8;
            dst_px[3] = src_px[3];
        }
        Some(pixmap)
    }
}

/// Options controlling headless rasterization.
#[derive(Debug, Clone, Copy)]
pub struct RasterOptions {
    pub width: u32,
    pub height: u32,
    pub full_page: bool,
    pub background: Rgba,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            full_page: false,
            background: Rgba::WHITE,
        }
    }
}

/// Rasterizes `display_list` to PNG bytes.
pub fn rasterize_png(
    display_list: &DisplayList,
    images: &HashMap<String, DecodedImage>,
    options: RasterOptions,
) -> Result<Vec<u8>> {
    let pixmap = rasterize(display_list, images, options)?;
    pixmap
        .encode_png()
        .map_err(|e| anyhow!("PNG encoding failed: {e}"))
}

/// Rasterizes `display_list` into a [`Pixmap`].
pub fn rasterize(
    display_list: &DisplayList,
    images: &HashMap<String, DecodedImage>,
    options: RasterOptions,
) -> Result<Pixmap> {
    let width = options.width.max(1);
    let height = if options.full_page {
        (display_list.content_height.ceil() as u32)
            .clamp(options.height.max(1), MAX_FULL_PAGE_HEIGHT)
    } else {
        options.height.max(1)
    };

    let mut pixmap = Pixmap::new(width, height).ok_or_else(|| anyhow!("invalid pixmap size"))?;
    pixmap.fill(options.background.to_skia());

    let mut opacity_stack: Vec<f32> = vec![1.0];
    let mut clip_stack: Vec<Rect> = Vec::new();
    let mut decoded_pixmaps: HashMap<&str, Pixmap> = HashMap::new();

    for cmd in &display_list.commands {
        let opacity = *opacity_stack.last().unwrap_or(&1.0);
        let active_clip = current_clip(&clip_stack);
        let skia_clip = active_clip.and_then(to_skia_rect);

        match cmd {
            DisplayCommand::PushOpacity(a) => {
                opacity_stack.push((opacity * a).clamp(0.0, 1.0));
            }
            DisplayCommand::PopOpacity => {
                if opacity_stack.len() > 1 {
                    opacity_stack.pop();
                }
            }
            DisplayCommand::PushClip { rect, .. } => {
                let next = match active_clip {
                    Some(prev) => prev.intersect(*rect).unwrap_or(Rect::ZERO),
                    None => *rect,
                };
                clip_stack.push(next);
            }
            DisplayCommand::PopClip => {
                clip_stack.pop();
            }
            DisplayCommand::PushTransform { .. }
            | DisplayCommand::PopTransform
            | DisplayCommand::PushScrollFrame { .. }
            | DisplayCommand::PopScrollFrame => {}
            DisplayCommand::Quad {
                rect,
                background,
                border_color,
                border_widths,
                border_radius,
                box_shadow,
                ..
            } => {
                let mask = build_clip_mask(width, height, active_clip);
                // Box shadow
                if let Some(shadow) = box_shadow
                    && !shadow.color.is_transparent()
                {
                    let sr = Rect::new(
                        rect.x + shadow.offset_x - shadow.spread,
                        rect.y + shadow.offset_y - shadow.spread,
                        (rect.width + shadow.spread * 2.0).max(0.0),
                        (rect.height + shadow.spread * 2.0).max(0.0),
                    );
                    fill_rounded_rect(
                        &mut pixmap,
                        sr,
                        *border_radius,
                        shadow.color.with_opacity(opacity),
                        mask.as_ref(),
                    );
                }
                // Background fill
                if !background.is_transparent() {
                    fill_rounded_rect(
                        &mut pixmap,
                        *rect,
                        *border_radius,
                        background.with_opacity(opacity),
                        mask.as_ref(),
                    );
                }
                // Borders
                let max_bw = border_widths
                    .top
                    .max(border_widths.right)
                    .max(border_widths.bottom)
                    .max(border_widths.left);
                if max_bw > 0.0 && !border_color.is_transparent() {
                    stroke_rounded_rect(
                        &mut pixmap,
                        *rect,
                        *border_radius,
                        max_bw,
                        border_color.with_opacity(opacity),
                        mask.as_ref(),
                    );
                }
            }
            DisplayCommand::TextRun {
                rect,
                text,
                color,
                font_size,
                font_family,
                font_weight,
                italic,
                line_height,
                underline,
                ..
            } => {
                let style = TextStyle {
                    font_size: *font_size,
                    line_height: *line_height,
                    font_family: font_family.clone(),
                    font_weight: *font_weight,
                    italic: *italic,
                    color: color.with_opacity(opacity),
                };
                draw_text(
                    &mut pixmap,
                    text,
                    rect.x,
                    rect.y,
                    rect.width.max(1.0),
                    &style,
                    skia_clip,
                );
                if *underline && rect.width > 0.0 {
                    let line_y = rect.y + *font_size + 2.0;
                    let mask = build_clip_mask(width, height, active_clip);
                    fill_rounded_rect(
                        &mut pixmap,
                        Rect::new(rect.x, line_y, rect.width, 1.0),
                        [0.0; 4],
                        color.with_opacity(opacity),
                        mask.as_ref(),
                    );
                }
            }
            DisplayCommand::Image { rect, src, alt, .. } => {
                if rect.width <= 0.0 || rect.height <= 0.0 {
                    continue;
                }
                let mask = build_clip_mask(width, height, active_clip);
                if !decoded_pixmaps.contains_key(src.as_str())
                    && let Some(decoded) = images.get(src)
                    && let Some(pm) = decoded.to_pixmap()
                {
                    decoded_pixmaps.insert(src.as_str(), pm);
                }
                if let Some(img_pm) = decoded_pixmaps.get(src.as_str()) {
                    let sx = rect.width / img_pm.width().max(1) as f32;
                    let sy = rect.height / img_pm.height().max(1) as f32;
                    let transform = Transform::from_scale(sx, sy).post_translate(rect.x, rect.y);
                    let paint = PixmapPaint {
                        opacity,
                        quality: FilterQuality::Bilinear,
                        ..PixmapPaint::default()
                    };
                    pixmap.draw_pixmap(0, 0, img_pm.as_ref(), &paint, transform, mask.as_ref());
                } else {
                    // Graceful fallback box with alt text if image wasn't loaded
                    fill_rounded_rect(
                        &mut pixmap,
                        *rect,
                        [2.0; 4],
                        Rgba::new(238, 240, 244, 255).with_opacity(opacity),
                        mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        *rect,
                        [2.0; 4],
                        1.0,
                        Rgba::new(190, 196, 206, 255).with_opacity(opacity),
                        mask.as_ref(),
                    );
                    if let Some(alt) = alt
                        && !alt.is_empty()
                    {
                        let style = TextStyle {
                            font_size: 11.0,
                            color: Rgba::new(80, 86, 98, 255).with_opacity(opacity),
                            ..TextStyle::default()
                        };
                        draw_text(
                            &mut pixmap,
                            alt,
                            rect.x + 4.0,
                            rect.y + 4.0,
                            (rect.width - 8.0).max(1.0),
                            &style,
                            skia_clip,
                        );
                    }
                }
            }
            DisplayCommand::Surface { rect, .. } => {
                let mask = build_clip_mask(width, height, active_clip);
                fill_rounded_rect(
                    &mut pixmap,
                    *rect,
                    [2.0; 4],
                    Rgba::new(24, 28, 36, 255).with_opacity(opacity),
                    mask.as_ref(),
                );
            }
            DisplayCommand::OverlayBadge {
                rect,
                label,
                background,
                foreground,
            } => {
                // Outline the annotated element and paint a crisp `[eN]` pill
                stroke_rounded_rect(&mut pixmap, *rect, [2.0; 4], 1.5, *background, None);
                let pill_w = ((label.len() as f32) * 7.5 + 8.0).max(24.0);
                let pill_h = 16.0;
                let pill_x = rect.x.clamp(0.0, (width as f32 - pill_w).max(0.0));
                let pill_y = (rect.y - pill_h).max(0.0);
                let pill = Rect::new(pill_x, pill_y, pill_w, pill_h);
                fill_rounded_rect(&mut pixmap, pill, [3.0; 4], *background, None);
                let style = TextStyle {
                    font_size: 11.0,
                    font_weight: 700,
                    font_family: "monospace".to_string(),
                    color: *foreground,
                    ..TextStyle::default()
                };
                draw_text(
                    &mut pixmap,
                    label,
                    pill_x + 4.0,
                    pill_y + 1.0,
                    pill_w,
                    &style,
                    None,
                );
            }
        }
    }

    Ok(pixmap)
}

fn current_clip(stack: &[Rect]) -> Option<Rect> {
    stack.last().copied()
}

fn to_skia_rect(r: Rect) -> Option<SkiaRect> {
    if r.width <= 0.0 || r.height <= 0.0 {
        return None;
    }
    SkiaRect::from_xywh(r.x, r.y, r.width, r.height)
}

fn build_clip_mask(width: u32, height: u32, clip: Option<Rect>) -> Option<Mask> {
    let rect = clip?;
    let mut mask = Mask::new(width, height)?;
    if let Some(sk) = to_skia_rect(rect) {
        let mut pb = PathBuilder::new();
        pb.push_rect(sk);
        if let Some(path) = pb.finish() {
            mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }
    }
    Some(mask)
}

fn rounded_rect_path(rect: Rect, radius: [f32; 4]) -> Option<tiny_skia::Path> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let max_r = (rect.width * 0.5).min(rect.height * 0.5);
    let r = radius[0].min(max_r).max(0.0);
    let mut pb = PathBuilder::new();
    if r <= 0.5 {
        let sk = SkiaRect::from_xywh(rect.x, rect.y, rect.width, rect.height)?;
        pb.push_rect(sk);
        return pb.finish();
    }
    let x = rect.x;
    let y = rect.y;
    let w = rect.width;
    let h = rect.height;
    let k = r * 0.552_284_8;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: [f32; 4],
    color: Rgba,
    mask: Option<&Mask>,
) {
    if let Some(path) = rounded_rect_path(rect, radius) {
        let mut paint = Paint::default();
        paint.set_color(color.to_skia());
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            mask,
        );
    }
}

fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: [f32; 4],
    width: f32,
    color: Rgba,
    mask: Option<&Mask>,
) {
    if let Some(path) = rounded_rect_path(rect, radius) {
        let mut paint = Paint::default();
        paint.set_color(color.to_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask);
    }
}

#[allow(dead_code)]
fn _assert_pixmap_size_helper(_s: IntSize, _c: Color) {}
