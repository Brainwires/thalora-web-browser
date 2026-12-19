//! Backend-neutral retained [`DisplayList`] IR emitted in CSS stacking-context
//! order. Consumed by both the headless `tiny-skia` rasterizer and the GPUI
//! scene bridge (`thalora-gpui`).

use serde::{Deserialize, Serialize};
use thalora_dom::NodeId;

use crate::color::Rgba;
use crate::layout::{LayoutBox, LayoutTree, Rect};
use crate::style::{BoxShadow, Edges, Visibility};

/// Optional Set-of-Mark (`[eN]`) badge painted on a separate overlay layer
/// without touching the DOM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefAnnotation {
    pub label: String,
    pub rect: Rect,
}

/// A single retained paint command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DisplayCommand {
    /// Filled / bordered / shadowed box.
    Quad {
        rect: Rect,
        background: Rgba,
        border_color: Rgba,
        border_widths: Edges,
        border_radius: [f32; 4],
        box_shadow: Option<BoxShadow>,
        #[serde(skip)]
        node: Option<NodeId>,
    },
    /// Shaped text run.
    TextRun {
        rect: Rect,
        text: String,
        color: Rgba,
        font_size: f32,
        font_family: String,
        font_weight: u16,
        italic: bool,
        line_height: f32,
        underline: bool,
        #[serde(skip)]
        node: Option<NodeId>,
    },
    /// Decoded image or fallback box.
    Image {
        rect: Rect,
        src: String,
        alt: Option<String>,
        #[serde(skip)]
        node: Option<NodeId>,
    },
    /// Embedded surface (canvas / video / WebRTC frame).
    Surface {
        rect: Rect,
        surface_id: String,
        #[serde(skip)]
        node: Option<NodeId>,
    },
    /// Push an axis-aligned clip rectangle.
    PushClip { rect: Rect, radius: [f32; 4] },
    /// Pop the most recent clip rectangle.
    PopClip,
    /// Push a 2D transform.
    PushTransform {
        translate: (f32, f32),
        scale: (f32, f32),
        rotate_deg: f32,
    },
    /// Pop the most recent transform.
    PopTransform,
    /// Push an opacity multiplier.
    PushOpacity(f32),
    /// Pop the most recent opacity multiplier.
    PopOpacity,
    /// Push a scrollable container frame.
    PushScrollFrame {
        viewport: Rect,
        scroll_offset: (f32, f32),
    },
    /// Pop the most recent scroll frame.
    PopScrollFrame,
    /// Agent-only Set-of-Mark `[eN]` badge (overlay layer, never in DOM).
    OverlayBadge {
        rect: Rect,
        label: String,
        background: Rgba,
        foreground: Rgba,
    },
}

/// Retained display list for one rendered frame.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DisplayList {
    pub viewport: Rect,
    pub content_height: f32,
    pub commands: Vec<DisplayCommand>,
}

impl DisplayList {
    /// Builds a retained [`DisplayList`] in CSS stacking-context order from `layout`.
    pub fn build(layout: &LayoutTree, annotations: &[RefAnnotation]) -> Self {
        let mut commands = Vec::new();
        if let Some(root) = &layout.root {
            emit_box(root, &mut commands);
        }
        // Paint Set-of-Mark ref badges on top of all page content (never mutates DOM)
        for ann in annotations {
            if ann.rect.width <= 0.0 || ann.rect.height <= 0.0 {
                continue;
            }
            commands.push(DisplayCommand::OverlayBadge {
                rect: ann.rect,
                label: ann.label.clone(),
                background: Rgba::new(220, 38, 38, 235),
                foreground: Rgba::WHITE,
            });
        }
        Self {
            viewport: layout.viewport,
            content_height: layout.content_height,
            commands,
        }
    }
}

fn emit_box(b: &LayoutBox, out: &mut Vec<DisplayCommand>) {
    let pushed_opacity = b.style.opacity < 0.999;
    if pushed_opacity {
        out.push(DisplayCommand::PushOpacity(b.style.opacity));
    }

    let visible = b.style.visibility == Visibility::Visible;
    let has_border = b.style.border_width.top > 0.0
        || b.style.border_width.right > 0.0
        || b.style.border_width.bottom > 0.0
        || b.style.border_width.left > 0.0;

    if visible
        && (!b.style.background_color.is_transparent()
            || has_border
            || b.style.box_shadow.is_some())
    {
        out.push(DisplayCommand::Quad {
            rect: b.border_rect,
            background: b.style.background_color,
            border_color: b.style.border_color,
            border_widths: b.style.border_width,
            border_radius: b.style.border_radius,
            box_shadow: b.style.box_shadow,
            node: Some(b.node),
        });
    }

    let pushed_clip = b.style.clips_overflow();
    if pushed_clip {
        out.push(DisplayCommand::PushClip {
            rect: b.border_rect,
            radius: b.style.border_radius,
        });
    }
    let pushed_scroll = b.style.is_scroll_container();
    if pushed_scroll {
        out.push(DisplayCommand::PushScrollFrame {
            viewport: b.border_rect,
            scroll_offset: b.scroll_offset,
        });
    }

    if visible {
        if b.tag == "img"
            && let Some(src) = &b.image_src
        {
            out.push(DisplayCommand::Image {
                rect: b.content_rect,
                src: src.clone(),
                alt: b.alt_text.clone(),
                node: Some(b.node),
            });
        } else if matches!(b.tag.as_str(), "canvas" | "video") {
            out.push(DisplayCommand::Surface {
                rect: b.content_rect,
                surface_id: format!("{}-{:?}", b.tag, b.node),
                node: Some(b.node),
            });
        } else if let Some(text) = &b.text
            && !text.is_empty()
        {
            out.push(DisplayCommand::TextRun {
                rect: b.content_rect,
                text: text.clone(),
                color: b.style.color,
                font_size: b.style.font_size,
                font_family: b.style.font_family.clone(),
                font_weight: b.style.font_weight,
                italic: b.style.italic,
                line_height: b.style.line_height,
                underline: b.style.underline,
                node: Some(b.node),
            });
        }
    }

    // CSS stacking-context paint order:
    // 1. Negative z-index children (ascending z-index)
    // 2. Normal flow / z-index: auto or 0 children (document order)
    // 3. Positive z-index children (ascending z-index)
    let mut neg: Vec<(i32, usize, &LayoutBox)> = Vec::new();
    let mut normal: Vec<&LayoutBox> = Vec::new();
    let mut pos: Vec<(i32, usize, &LayoutBox)> = Vec::new();

    for (idx, child) in b.children.iter().enumerate() {
        match child.style.z_index {
            Some(z) if z < 0 => neg.push((z, idx, child)),
            Some(z) if z > 0 => pos.push((z, idx, child)),
            _ => normal.push(child),
        }
    }
    neg.sort_by_key(|(z, idx, _)| (*z, *idx));
    pos.sort_by_key(|(z, idx, _)| (*z, *idx));

    for (_, _, child) in neg {
        emit_box(child, out);
    }
    for child in normal {
        emit_box(child, out);
    }
    for (_, _, child) in pos {
        emit_box(child, out);
    }

    if pushed_scroll {
        out.push(DisplayCommand::PopScrollFrame);
    }
    if pushed_clip {
        out.push(DisplayCommand::PopClip);
    }
    if pushed_opacity {
        out.push(DisplayCommand::PopOpacity);
    }
}
