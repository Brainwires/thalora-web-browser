//! Layout geometry bridge mapping [`thalora_dom::Document`] nodes and
//! [`thalora_render::LayoutTree`] boxes to structural CSS paths and bounding rects.

use std::collections::HashMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use thalora_dom::{Document, NodeId};
use thalora_render::{LayoutBox, LayoutTree, MediaContext, RenderEngine};

/// Simplified bounding rectangle for layout geometry queries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ElementRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Computes a structural CSS path (`html>body:nth-child(2)>div:nth-child(1)`)
/// for `node` inside `doc`.
pub fn css_path_for_node(doc: &Document, node: NodeId) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(node);
    while let Some(id) = cur {
        let Some(el) = doc.as_element(id) else {
            break;
        };
        let tag = &**el.local_name();
        let parent = doc.parent(id).ok().flatten();
        let parent_is_el = parent.is_some_and(|p| doc.as_element(p).is_some());
        if !parent_is_el {
            parts.push(tag.to_string());
            break;
        }
        let mut nth = 1usize;
        if let Some(p) = parent
            && let Ok(siblings) = doc.element_children(p)
        {
            for sib in siblings {
                if sib == id {
                    break;
                }
                nth += 1;
            }
        }
        parts.push(format!("{tag}:nth-child({nth})"));
        cur = parent;
    }
    parts.reverse();
    parts.join(">")
}

/// Convenience helper: parses `html` into a [`Document`] and computes layout.
pub fn compute_page_layout(html: &str, width: f32, height: f32) -> Result<LayoutTree> {
    compute_page_layout_with_css(html, width, height, &[])
}

/// Convenience helper: parses `html` into a [`Document`] and computes layout
/// with additional external stylesheets.
pub fn compute_page_layout_with_css(
    html: &str,
    width: f32,
    height: f32,
    external_stylesheets: &[String],
) -> Result<LayoutTree> {
    let doc = Document::parse_html(html);
    let engine = RenderEngine::new();
    let media = MediaContext {
        viewport_width: width,
        viewport_height: height,
        ..MediaContext::default()
    };
    Ok(engine.layout(&doc, external_stylesheets, media))
}

/// Flattens a [`LayoutTree`] into a map from structural CSS path to [`ElementRect`].
pub fn flatten_layout_to_rects(layout: &LayoutTree) -> HashMap<String, ElementRect> {
    let mut out = HashMap::new();
    if let Some(root) = &layout.root {
        flatten_box(root, &root.tag, &mut out);
    }
    out
}

fn flatten_box(b: &LayoutBox, path: &str, out: &mut HashMap<String, ElementRect>) {
    out.insert(
        path.to_string(),
        ElementRect {
            x: b.border_rect.x,
            y: b.border_rect.y,
            width: b.border_rect.width,
            height: b.border_rect.height,
        },
    );
    for (idx, child) in b.children.iter().enumerate() {
        let child_path = format!("{path}>{}:nth-child({})", child.tag, idx + 1);
        flatten_box(child, &child_path, out);
    }
}
