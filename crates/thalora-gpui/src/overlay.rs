//! Invisible Agent Chrome overlay layer.
//!
//! Produces GPUI draw operations (active co-browsing border, target element
//! highlight, status pill banner, and optional Set-of-Mark `[eN]` badges) that
//! composite strictly above page content without mutating or being observable
//! from the page DOM.

use serde::{Deserialize, Serialize};
use thalora_render::{Edges, Rect, RefAnnotation, Rgba};

use crate::hitl::ControlMode;
use crate::scene::GpuiDrawOp;

/// Visual state for the non-DOM-observable agent chrome overlay layer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentOverlayState {
    pub active: bool,
    pub status_label: Option<String>,
    pub target_highlight: Option<Rect>,
    pub som_enabled: bool,
    pub control_mode: ControlMode,
}

/// Builds non-DOM-observable [`GpuiDrawOp`]s representing the agent chrome
/// overlay for a frame.
///
/// The returned ops are meant to be passed to [`crate::scene::build_gpui_scene`]
/// so they composite strictly after page content without altering the DOM.
pub fn build_overlay_ops(
    state: &AgentOverlayState,
    viewport: Rect,
    som_annotations: &[RefAnnotation],
) -> Vec<GpuiDrawOp> {
    let mut ops = Vec::new();
    let accent = control_mode_accent(state.control_mode);

    // 1. Subtle viewport perimeter frame while an agent session is active.
    if state.active && viewport.width > 0.0 && viewport.height > 0.0 {
        ops.push(GpuiDrawOp::Quad {
            rect: viewport,
            background: Rgba::TRANSPARENT,
            border_color: accent,
            border_widths: Edges::all(2.0),
            border_radius: [0.0; 4],
            box_shadow: None,
        });
    }

    // 2. Target element highlight quad (translucent fill + crisp border).
    if let Some(target) = state.target_highlight
        && target.width > 0.0
        && target.height > 0.0
    {
        ops.push(GpuiDrawOp::Quad {
            rect: target,
            background: accent.with_opacity(0.18),
            border_color: accent,
            border_widths: Edges::all(2.0),
            border_radius: [4.0; 4],
            box_shadow: None,
        });
    }

    // 3. Optional Set-of-Mark `[eN]` ref badges (never inserted into DOM).
    if state.som_enabled {
        for ann in som_annotations {
            if ann.rect.width <= 0.0 || ann.rect.height <= 0.0 {
                continue;
            }
            ops.push(GpuiDrawOp::OverlayBadge {
                rect: ann.rect,
                label: ann.label.clone(),
                background: Rgba::new(220, 38, 38, 235),
                foreground: Rgba::WHITE,
            });
        }
    }

    // 4. Compact status banner pill anchored at the top-right of the viewport.
    let resolved_label = state
        .status_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            if state.active {
                Some(default_mode_label(state.control_mode).to_string())
            } else {
                None
            }
        });

    if let Some(label) = resolved_label {
        let padding_x = 10.0;
        let banner_h = 26.0;
        let estimated_text_w = (label.chars().count() as f32 * 7.2).max(48.0);
        let max_banner_w = (viewport.width - 16.0).max(64.0);
        let banner_w = (estimated_text_w + padding_x * 2.0).min(max_banner_w);
        let banner_x = (viewport.x + viewport.width - banner_w - 12.0).max(viewport.x + 8.0);
        let banner_y = viewport.y + 8.0;
        let banner_rect = Rect::new(banner_x, banner_y, banner_w, banner_h);

        ops.push(GpuiDrawOp::Quad {
            rect: banner_rect,
            background: Rgba::new(15, 23, 42, 230),
            border_color: accent,
            border_widths: Edges::all(1.5),
            border_radius: [13.0; 4],
            box_shadow: None,
        });

        ops.push(GpuiDrawOp::Text {
            rect: Rect::new(
                banner_rect.x + padding_x,
                banner_rect.y + 5.0,
                (banner_rect.width - padding_x * 2.0).max(0.0),
                16.0,
            ),
            text: label,
            color: Rgba::WHITE,
            font_size: 12.0,
            font_family: "sans-serif".to_string(),
            font_weight: 600,
            italic: false,
            line_height: 1.25,
            underline: false,
        });
    }

    ops
}

fn control_mode_accent(mode: ControlMode) -> Rgba {
    match mode {
        ControlMode::Agent => Rgba::new(59, 130, 246, 255),
        ControlMode::Shared => Rgba::new(245, 158, 11, 255),
        ControlMode::Human => Rgba::new(16, 185, 129, 255),
    }
}

fn default_mode_label(mode: ControlMode) -> &'static str {
    match mode {
        ControlMode::Agent => "Agent Active",
        ControlMode::Shared => "Co-Browsing (Shared)",
        ControlMode::Human => "Human Control",
    }
}
