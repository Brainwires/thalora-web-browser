//! Compositor-aware hit testing over a [`LayoutTree`].
//!
//! Respects CSS stacking contexts (`z-index`), overflow clipping, scroll
//! container offsets, `visibility: hidden`, and `pointer-events: none`.

use thalora_dom::NodeId;

use crate::layout::{LayoutBox, LayoutTree, Rect};
use crate::style::{Cursor, PointerEvents, Visibility};

/// Result of hit-testing a viewport point `(x, y)`.
#[derive(Debug, Clone, PartialEq)]
pub struct HitResult {
    pub node: NodeId,
    pub tag: String,
    pub rect: Rect,
    pub local_point: (f32, f32),
    pub cursor: Cursor,
    pub href: Option<String>,
}

/// Returns the topmost interactive/visible DOM element under `(x, y)` in CSS
/// viewport coordinates, respecting clips, scroll offsets, `z-index`, and
/// `pointer-events: none`.
pub fn hit_test(tree: &LayoutTree, x: f32, y: f32) -> Option<HitResult> {
    let root = tree.root.as_ref()?;
    hit_test_box(root, x, y, None)
}

fn hit_test_box(b: &LayoutBox, x: f32, y: f32, clip: Option<Rect>) -> Option<HitResult> {
    // If clipped out by an ancestor overflow container, neither this box nor its
    // descendants can be hit.
    if let Some(c) = clip
        && !c.contains(x, y)
    {
        return None;
    }

    let child_clip = if b.style.clips_overflow() {
        match clip {
            Some(existing) => existing.intersect(b.border_rect),
            None => Some(b.border_rect),
        }
    } else {
        clip
    };

    // Walk children in reverse stacking-context paint order (topmost first):
    // 1. Positive z-index (descending)
    // 2. Normal flow / z-index 0 (reverse document order)
    // 3. Negative z-index (descending)
    let mut pos: Vec<(i32, usize, &LayoutBox)> = Vec::new();
    let mut normal: Vec<&LayoutBox> = Vec::new();
    let mut neg: Vec<(i32, usize, &LayoutBox)> = Vec::new();

    for (idx, child) in b.children.iter().enumerate() {
        match child.style.z_index {
            Some(z) if z > 0 => pos.push((z, idx, child)),
            Some(z) if z < 0 => neg.push((z, idx, child)),
            _ => normal.push(child),
        }
    }
    pos.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    neg.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (_, _, child) in pos {
        if let Some(hit) = hit_test_box(child, x, y, child_clip) {
            return Some(hit);
        }
    }
    for child in normal.into_iter().rev() {
        if let Some(hit) = hit_test_box(child, x, y, child_clip) {
            return Some(hit);
        }
    }
    for (_, _, child) in neg {
        if let Some(hit) = hit_test_box(child, x, y, child_clip) {
            return Some(hit);
        }
    }

    // Finally check this box itself
    if b.style.visibility != Visibility::Visible
        || b.style.pointer_events == PointerEvents::None
        || !b.border_rect.contains(x, y)
    {
        return None;
    }

    let cursor = if b.style.cursor == Cursor::Auto {
        if b.href.is_some() || b.tag == "button" {
            Cursor::Pointer
        } else if matches!(b.tag.as_str(), "input" | "textarea") {
            Cursor::Text
        } else {
            Cursor::Default
        }
    } else {
        b.style.cursor
    };

    Some(HitResult {
        node: b.node,
        tag: b.tag.clone(),
        rect: b.border_rect,
        local_point: (x - b.border_rect.x, y - b.border_rect.y),
        cursor,
        href: b.href.clone(),
    })
}
