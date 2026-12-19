//! Backend-neutral [`DisplayList`] to GPUI scene bridge.
//!
//! Converts retained [`thalora_render::DisplayList`] commands into scaled
//! [`GpuiDrawOp`] primitives and appends invisible agent-chrome overlays strictly
//! after page content without ever mutating the live DOM.

use serde::{Deserialize, Serialize};
use thalora_render::{BoxShadow, DisplayCommand, DisplayList, Edges, Rect, Rgba};

/// A single GPUI-ready draw operation emitted by the scene bridge or agent overlay layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GpuiDrawOp {
    /// Filled, bordered, and optionally shadowed rounded rectangle.
    Quad {
        rect: Rect,
        background: Rgba,
        border_color: Rgba,
        border_widths: Edges,
        border_radius: [f32; 4],
        box_shadow: Option<BoxShadow>,
    },
    /// Shaped text run positioned inside `rect`.
    Text {
        rect: Rect,
        text: String,
        color: Rgba,
        font_size: f32,
        font_family: String,
        font_weight: u16,
        italic: bool,
        line_height: f32,
        underline: bool,
    },
    /// Decoded image or alt-text fallback box.
    Image {
        rect: Rect,
        src: String,
        alt: Option<String>,
    },
    /// External composited surface (canvas, video, or WebRTC frame).
    Surface { rect: Rect, surface_id: String },
    /// Push a rounded clip rectangle onto the clip stack.
    PushClip { rect: Rect, radius: [f32; 4] },
    /// Pop the most recent clip rectangle from the clip stack.
    PopClip,
    /// Push an opacity multiplier in `0.0..=1.0`.
    PushOpacity(f32),
    /// Pop the most recent opacity multiplier.
    PopOpacity,
    /// Non-DOM-observable Set-of-Mark `[eN]` pill badge rendered above page content.
    OverlayBadge {
        rect: Rect,
        label: String,
        background: Rgba,
        foreground: Rgba,
    },
}

/// A complete, zoom-scaled GPUI frame ready for presentation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuiScene {
    pub viewport: Rect,
    pub zoom: f32,
    pub content_height: f32,
    pub ops: Vec<GpuiDrawOp>,
}

#[derive(Debug, Clone, Copy)]
struct Transform2d {
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
}

impl Default for Transform2d {
    fn default() -> Self {
        Self {
            tx: 0.0,
            ty: 0.0,
            sx: 1.0,
            sy: 1.0,
        }
    }
}

impl Transform2d {
    fn then_translate(self, dx: f32, dy: f32) -> Self {
        Self {
            tx: self.tx + dx * self.sx,
            ty: self.ty + dy * self.sy,
            sx: self.sx,
            sy: self.sy,
        }
    }

    fn then_scale(self, sx: f32, sy: f32) -> Self {
        Self {
            tx: self.tx,
            ty: self.ty,
            sx: self.sx * sx,
            sy: self.sy * sy,
        }
    }

    fn apply_rect(self, r: Rect, zoom: f32) -> Rect {
        Rect::new(
            (self.tx + r.x * self.sx) * zoom,
            (self.ty + r.y * self.sy) * zoom,
            (r.width * self.sx.abs()) * zoom,
            (r.height * self.sy.abs()) * zoom,
        )
    }

    fn uniform_scale(self, zoom: f32) -> f32 {
        ((self.sx.abs() + self.sy.abs()) * 0.5) * zoom
    }
}

fn sanitize_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    }
}

fn scale_rect(r: Rect, zoom: f32) -> Rect {
    Rect::new(r.x * zoom, r.y * zoom, r.width * zoom, r.height * zoom)
}

fn scale_edges(edges: Edges, scale: f32) -> Edges {
    Edges {
        top: edges.top * scale,
        right: edges.right * scale,
        bottom: edges.bottom * scale,
        left: edges.left * scale,
    }
}

fn scale_radii(radii: [f32; 4], scale: f32) -> [f32; 4] {
    [
        radii[0] * scale,
        radii[1] * scale,
        radii[2] * scale,
        radii[3] * scale,
    ]
}

fn scale_shadow(shadow: BoxShadow, scale: f32) -> BoxShadow {
    BoxShadow {
        offset_x: shadow.offset_x * scale,
        offset_y: shadow.offset_y * scale,
        blur: shadow.blur * scale,
        spread: shadow.spread * scale,
        color: shadow.color,
    }
}

/// Scales a [`GpuiDrawOp`] by `zoom` in CSS-to-device coordinates.
pub fn scale_draw_op(op: &GpuiDrawOp, zoom: f32) -> GpuiDrawOp {
    let z = sanitize_zoom(zoom);
    match op {
        GpuiDrawOp::Quad {
            rect,
            background,
            border_color,
            border_widths,
            border_radius,
            box_shadow,
        } => GpuiDrawOp::Quad {
            rect: scale_rect(*rect, z),
            background: *background,
            border_color: *border_color,
            border_widths: scale_edges(*border_widths, z),
            border_radius: scale_radii(*border_radius, z),
            box_shadow: box_shadow.map(|s| scale_shadow(s, z)),
        },
        GpuiDrawOp::Text {
            rect,
            text,
            color,
            font_size,
            font_family,
            font_weight,
            italic,
            line_height,
            underline,
        } => GpuiDrawOp::Text {
            rect: scale_rect(*rect, z),
            text: text.clone(),
            color: *color,
            font_size: font_size * z,
            font_family: font_family.clone(),
            font_weight: *font_weight,
            italic: *italic,
            line_height: *line_height,
            underline: *underline,
        },
        GpuiDrawOp::Image { rect, src, alt } => GpuiDrawOp::Image {
            rect: scale_rect(*rect, z),
            src: src.clone(),
            alt: alt.clone(),
        },
        GpuiDrawOp::Surface { rect, surface_id } => GpuiDrawOp::Surface {
            rect: scale_rect(*rect, z),
            surface_id: surface_id.clone(),
        },
        GpuiDrawOp::PushClip { rect, radius } => GpuiDrawOp::PushClip {
            rect: scale_rect(*rect, z),
            radius: scale_radii(*radius, z),
        },
        GpuiDrawOp::PopClip => GpuiDrawOp::PopClip,
        GpuiDrawOp::PushOpacity(alpha) => GpuiDrawOp::PushOpacity(alpha.clamp(0.0, 1.0)),
        GpuiDrawOp::PopOpacity => GpuiDrawOp::PopOpacity,
        GpuiDrawOp::OverlayBadge {
            rect,
            label,
            background,
            foreground,
        } => GpuiDrawOp::OverlayBadge {
            rect: scale_rect(*rect, z),
            label: label.clone(),
            background: *background,
            foreground: *foreground,
        },
    }
}

/// Converts a retained [`DisplayList`] into a zoom-scaled [`GpuiScene`], then
/// appends invisible agent-chrome `overlay_ops` strictly after all page content.
///
/// Both page geometry and overlay coordinates are scaled by `zoom` so agent
/// highlights and Set-of-Mark badges remain aligned with zoomed elements while
/// leaving the DOM untouched.
pub fn build_gpui_scene(
    display_list: &DisplayList,
    zoom: f32,
    overlay_ops: &[GpuiDrawOp],
) -> GpuiScene {
    let z = sanitize_zoom(zoom);
    let mut ops = Vec::with_capacity(display_list.commands.len() + overlay_ops.len());
    let mut transform_stack = vec![Transform2d::default()];

    for cmd in &display_list.commands {
        let current = *transform_stack.last().unwrap_or(&Transform2d::default());
        let scale = current.uniform_scale(z);

        match cmd {
            DisplayCommand::Quad {
                rect,
                background,
                border_color,
                border_widths,
                border_radius,
                box_shadow,
                node: _,
            } => {
                ops.push(GpuiDrawOp::Quad {
                    rect: current.apply_rect(*rect, z),
                    background: *background,
                    border_color: *border_color,
                    border_widths: scale_edges(*border_widths, scale),
                    border_radius: scale_radii(*border_radius, scale),
                    box_shadow: box_shadow.map(|s| scale_shadow(s, scale)),
                });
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
                node: _,
            } => {
                ops.push(GpuiDrawOp::Text {
                    rect: current.apply_rect(*rect, z),
                    text: text.clone(),
                    color: *color,
                    font_size: font_size * scale,
                    font_family: font_family.clone(),
                    font_weight: *font_weight,
                    italic: *italic,
                    line_height: *line_height,
                    underline: *underline,
                });
            }
            DisplayCommand::Image {
                rect,
                src,
                alt,
                node: _,
            } => {
                ops.push(GpuiDrawOp::Image {
                    rect: current.apply_rect(*rect, z),
                    src: src.clone(),
                    alt: alt.clone(),
                });
            }
            DisplayCommand::Surface {
                rect,
                surface_id,
                node: _,
            } => {
                ops.push(GpuiDrawOp::Surface {
                    rect: current.apply_rect(*rect, z),
                    surface_id: surface_id.clone(),
                });
            }
            DisplayCommand::PushClip { rect, radius } => {
                ops.push(GpuiDrawOp::PushClip {
                    rect: current.apply_rect(*rect, z),
                    radius: scale_radii(*radius, scale),
                });
            }
            DisplayCommand::PopClip => {
                ops.push(GpuiDrawOp::PopClip);
            }
            DisplayCommand::PushTransform {
                translate,
                scale: (sx, sy),
                rotate_deg: _,
            } => {
                let next = current
                    .then_translate(translate.0, translate.1)
                    .then_scale(*sx, *sy);
                transform_stack.push(next);
            }
            DisplayCommand::PopTransform => {
                if transform_stack.len() > 1 {
                    transform_stack.pop();
                }
            }
            DisplayCommand::PushOpacity(alpha) => {
                ops.push(GpuiDrawOp::PushOpacity(alpha.clamp(0.0, 1.0)));
            }
            DisplayCommand::PopOpacity => {
                ops.push(GpuiDrawOp::PopOpacity);
            }
            DisplayCommand::PushScrollFrame {
                viewport,
                scroll_offset,
            } => {
                ops.push(GpuiDrawOp::PushClip {
                    rect: current.apply_rect(*viewport, z),
                    radius: [0.0; 4],
                });
                let next = current.then_translate(-scroll_offset.0, -scroll_offset.1);
                transform_stack.push(next);
            }
            DisplayCommand::PopScrollFrame => {
                if transform_stack.len() > 1 {
                    transform_stack.pop();
                }
                ops.push(GpuiDrawOp::PopClip);
            }
            DisplayCommand::OverlayBadge {
                rect,
                label,
                background,
                foreground,
            } => {
                ops.push(GpuiDrawOp::OverlayBadge {
                    rect: current.apply_rect(*rect, z),
                    label: label.clone(),
                    background: *background,
                    foreground: *foreground,
                });
            }
        }
    }

    // Append invisible agent-chrome overlays strictly after all page content.
    for overlay in overlay_ops {
        ops.push(scale_draw_op(overlay, z));
    }

    GpuiScene {
        viewport: scale_rect(display_list.viewport, z),
        zoom: z,
        content_height: display_list.content_height * z,
        ops,
    }
}
