//! Layout engine over a live [`thalora_dom::Document`] composed tree using
//! `taffy` (Block / Flex / Grid) and `cosmic-text` text measurement.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use taffy::prelude::*;
use thalora_dom::{Document, NodeId};

use crate::style::{
    AlignItems, ComputedStyle, DimensionValue, Display as CssDisplay, FlexDirection, FlexWrap,
    JustifyContent, MediaContext, Position as CssPosition, StyleEngine, Visibility,
};
use crate::text::{TextStyle, measure_text};

/// Axis-aligned rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    pub fn intersect(self, other: Rect) -> Option<Rect> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 > x1 && y2 > y1 {
            Some(Rect::new(x1, y1, x2 - x1, y2 - y1))
        } else {
            None
        }
    }
}

/// Decoded image dimensions for intrinsic sizing during layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntrinsicSize {
    pub width: u32,
    pub height: u32,
}

/// Computed layout box for a single DOM element.
#[derive(Debug, Clone)]
pub struct LayoutBox {
    pub node: NodeId,
    pub tag: String,
    pub border_rect: Rect,
    pub content_rect: Rect,
    pub style: ComputedStyle,
    pub text: Option<String>,
    pub image_src: Option<String>,
    pub alt_text: Option<String>,
    pub href: Option<String>,
    pub scroll_offset: (f32, f32),
    pub is_visible: bool,
    pub in_viewport: bool,
    pub children: Vec<LayoutBox>,
}

/// Complete layout tree for a document at a given viewport.
#[derive(Debug, Clone)]
pub struct LayoutTree {
    pub viewport: Rect,
    pub content_height: f32,
    pub root: Option<LayoutBox>,
    pub boxes_by_node: HashMap<NodeId, Rect>,
    pub visibility_by_node: HashMap<NodeId, bool>,
    pub styles: HashMap<NodeId, ComputedStyle>,
}

impl LayoutTree {
    /// Returns the border-box rectangle for `node`, if laid out.
    pub fn rect_of(&self, node: NodeId) -> Option<Rect> {
        self.boxes_by_node.get(&node).copied()
    }

    /// Returns whether `node` is layout-visible (not `display: none`,
    /// `visibility: hidden`, `opacity: 0`, or zero-area clipped).
    pub fn is_node_visible(&self, node: NodeId) -> bool {
        self.visibility_by_node.get(&node).copied().unwrap_or(false)
    }

    /// Returns whether `node`'s border-box intersects the current viewport.
    pub fn is_in_viewport(&self, node: NodeId) -> bool {
        self.rect_of(node)
            .is_some_and(|r| r.width > 0.0 && r.height > 0.0 && r.intersects(self.viewport))
    }
}

/// Per-node layout context stored inside Taffy for intrinsic measurement.
#[derive(Debug, Clone)]
enum MeasureContext {
    None,
    Text { text: String, style: TextStyle },
    Replaced { width: f32, height: f32 },
}

/// Computes full CSS cascade + Taffy layout directly over live `doc`.
pub fn compute_layout(
    doc: &Document,
    external_stylesheets: &[String],
    media: MediaContext,
    scroll_offsets: &HashMap<NodeId, (f32, f32)>,
    image_sizes: &HashMap<String, IntrinsicSize>,
) -> LayoutTree {
    let style_engine = StyleEngine::from_document(doc, external_stylesheets, media);
    let styles = style_engine.compute_styles(doc);
    let viewport = Rect::new(0.0, 0.0, media.viewport_width, media.viewport_height);

    let Some(doc_el) = doc.document_element() else {
        return LayoutTree {
            viewport,
            content_height: media.viewport_height,
            root: None,
            boxes_by_node: HashMap::new(),
            visibility_by_node: HashMap::new(),
            styles,
        };
    };

    let mut taffy: TaffyTree<MeasureContext> = TaffyTree::new();
    let mut node_map: HashMap<taffy::NodeId, NodeId> = HashMap::new();
    let mut dom_to_taffy: HashMap<NodeId, taffy::NodeId> = HashMap::new();
    let mut text_by_dom: HashMap<NodeId, String> = HashMap::new();

    let Some(root_taffy) = build_taffy_node(
        doc,
        doc_el,
        &styles,
        image_sizes,
        &mut taffy,
        &mut node_map,
        &mut dom_to_taffy,
        &mut text_by_dom,
    ) else {
        return LayoutTree {
            viewport,
            content_height: media.viewport_height,
            root: None,
            boxes_by_node: HashMap::new(),
            visibility_by_node: HashMap::new(),
            styles,
        };
    };

    let available = Size {
        width: AvailableSpace::Definite(media.viewport_width),
        height: AvailableSpace::MaxContent,
    };

    let _ = taffy.compute_layout_with_measure(
        root_taffy,
        available,
        |known_dimensions, available_space, _node_id, context, _style| match context {
            Some(MeasureContext::Text { text, style }) => {
                let max_w = known_dimensions.width.or(match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MaxContent => None,
                    AvailableSpace::MinContent => Some(1.0),
                });
                let (w, h) = measure_text(text, style, max_w);
                Size {
                    width: known_dimensions.width.unwrap_or(w),
                    height: known_dimensions.height.unwrap_or(h),
                }
            }
            Some(MeasureContext::Replaced { width, height }) => Size {
                width: known_dimensions.width.unwrap_or(*width),
                height: known_dimensions.height.unwrap_or(*height),
            },
            _ => Size::ZERO,
        },
    );

    let mut boxes_by_node = HashMap::new();
    let mut visibility_by_node = HashMap::new();
    let mut content_height = media.viewport_height;

    let root = extract_layout_box(
        doc,
        root_taffy,
        0.0,
        0.0,
        viewport,
        &taffy,
        &node_map,
        &styles,
        &text_by_dom,
        scroll_offsets,
        true,
        &mut boxes_by_node,
        &mut visibility_by_node,
        &mut content_height,
    );

    LayoutTree {
        viewport,
        content_height,
        root,
        boxes_by_node,
        visibility_by_node,
        styles,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_taffy_node(
    doc: &Document,
    dom_id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    image_sizes: &HashMap<String, IntrinsicSize>,
    taffy: &mut TaffyTree<MeasureContext>,
    node_map: &mut HashMap<taffy::NodeId, NodeId>,
    dom_to_taffy: &mut HashMap<NodeId, taffy::NodeId>,
    text_by_dom: &mut HashMap<NodeId, String>,
) -> Option<taffy::NodeId> {
    let el = doc.as_element(dom_id)?;
    let computed = styles.get(&dom_id).cloned().unwrap_or_default();
    if computed.display == CssDisplay::None {
        return None;
    }

    let tag = &**el.local_name();
    let mut child_taffy_ids = Vec::new();

    // Collect composed element children and direct text content
    let mut direct_text = String::new();
    if let Some(before) = &computed.before_content {
        direct_text.push_str(before);
    }

    if let Ok(composed) = doc.composed_children(dom_id) {
        for child in composed {
            if let Ok(thalora_dom::NodeData::Text(t)) = doc.data(child) {
                let normalized = normalize_whitespace(t);
                if !normalized.is_empty() {
                    if !direct_text.is_empty() && !direct_text.ends_with(' ') {
                        direct_text.push(' ');
                    }
                    direct_text.push_str(&normalized);
                }
            } else if doc.as_element(child).is_some()
                && let Some(child_t) = build_taffy_node(
                    doc,
                    child,
                    styles,
                    image_sizes,
                    taffy,
                    node_map,
                    dom_to_taffy,
                    text_by_dom,
                )
            {
                child_taffy_ids.push(child_t);
            }
        }
    }

    if let Some(after) = &computed.after_content {
        if !direct_text.is_empty() && !direct_text.ends_with(' ') {
            direct_text.push(' ');
        }
        direct_text.push_str(after);
    }

    // Input/textarea/select value fallback text
    if direct_text.is_empty() && child_taffy_ids.is_empty() {
        match tag {
            "input" => {
                let input_type = el.attr("type").unwrap_or("text").to_ascii_lowercase();
                if matches!(input_type.as_str(), "submit" | "button" | "reset") {
                    direct_text = el.attr("value").unwrap_or("Submit").to_string();
                } else if let Some(val) = el.attr("value").or_else(|| el.attr("placeholder")) {
                    direct_text = val.to_string();
                }
            }
            "img" => {
                if let Some(alt) = el.attr("alt") {
                    direct_text = alt.to_string();
                }
            }
            _ => {}
        }
    }

    let mut tstyle = to_taffy_style(&computed, tag);

    let taffy_id = if child_taffy_ids.is_empty() {
        let context = if tag == "img" || tag == "svg" || tag == "canvas" || tag == "video" {
            let (iw, ih) = el
                .attr("src")
                .and_then(|src| image_sizes.get(src))
                .map(|sz| (sz.width as f32, sz.height as f32))
                .unwrap_or((150.0, 100.0));
            MeasureContext::Replaced {
                width: iw,
                height: ih,
            }
        } else if tag == "input" || tag == "select" || tag == "textarea" {
            let default_w = if tag == "textarea" { 220.0 } else { 160.0 };
            let default_h = if tag == "textarea" {
                64.0
            } else {
                (computed.font_size * 1.8).max(26.0)
            };
            if !direct_text.is_empty() {
                text_by_dom.insert(dom_id, direct_text);
            }
            MeasureContext::Replaced {
                width: default_w,
                height: default_h,
            }
        } else if !direct_text.is_empty() {
            text_by_dom.insert(dom_id, direct_text.clone());
            MeasureContext::Text {
                text: direct_text,
                style: TextStyle {
                    font_size: computed.font_size,
                    line_height: computed.line_height,
                    font_family: computed.font_family.clone(),
                    font_weight: computed.font_weight,
                    italic: computed.italic,
                    color: computed.color,
                },
            }
        } else {
            MeasureContext::None
        };
        taffy.new_leaf_with_context(tstyle, context).ok()?
    } else {
        // Mixed element + direct text children: store direct text on the parent
        // and reserve a synthetic leaf so text isn't squashed.
        if !direct_text.is_empty() {
            text_by_dom.insert(dom_id, direct_text.clone());
            let leaf = taffy
                .new_leaf_with_context(
                    Style::default(),
                    MeasureContext::Text {
                        text: direct_text,
                        style: TextStyle {
                            font_size: computed.font_size,
                            line_height: computed.line_height,
                            font_family: computed.font_family.clone(),
                            font_weight: computed.font_weight,
                            italic: computed.italic,
                            color: computed.color,
                        },
                    },
                )
                .ok()?;
            child_taffy_ids.insert(0, leaf);
        }
        // In Taffy, block containers with inline-ish children behave cleanly
        // when explicit block flow or flex column is used.
        if computed.display == CssDisplay::Block {
            tstyle.display = taffy::Display::Block;
        }
        taffy.new_with_children(tstyle, &child_taffy_ids).ok()?
    };

    node_map.insert(taffy_id, dom_id);
    dom_to_taffy.insert(dom_id, taffy_id);
    Some(taffy_id)
}

fn to_taffy_style(c: &ComputedStyle, tag: &str) -> Style {
    let mut s = Style {
        display: match c.display {
            CssDisplay::None => taffy::Display::None,
            CssDisplay::Flex | CssDisplay::InlineFlex => taffy::Display::Flex,
            CssDisplay::Grid | CssDisplay::InlineGrid => taffy::Display::Grid,
            CssDisplay::Block | CssDisplay::Inline | CssDisplay::InlineBlock => {
                taffy::Display::Block
            }
        },
        position: match c.position {
            CssPosition::Absolute | CssPosition::Fixed => taffy::Position::Absolute,
            CssPosition::Static | CssPosition::Relative | CssPosition::Sticky => {
                taffy::Position::Relative
            }
        },
        size: Size {
            width: if tag == "html" && c.width == DimensionValue::Auto {
                Dimension::Percent(1.0)
            } else {
                to_dim(c.width)
            },
            height: to_dim(c.height),
        },
        ..Style::default()
    };

    s.min_size = Size {
        width: to_dim(c.min_width),
        height: to_dim(c.min_height),
    };
    s.max_size = Size {
        width: to_dim(c.max_width),
        height: to_dim(c.max_height),
    };

    s.inset = taffy::Rect {
        top: to_lpa(c.top),
        right: to_lpa(c.right),
        bottom: to_lpa(c.bottom),
        left: to_lpa(c.left),
    };

    s.margin = taffy::Rect {
        top: LengthPercentageAuto::Length(c.margin.top),
        right: if c.margin_right_auto {
            LengthPercentageAuto::Auto
        } else {
            LengthPercentageAuto::Length(c.margin.right)
        },
        bottom: LengthPercentageAuto::Length(c.margin.bottom),
        left: if c.margin_left_auto {
            LengthPercentageAuto::Auto
        } else {
            LengthPercentageAuto::Length(c.margin.left)
        },
    };

    s.padding = taffy::Rect {
        top: LengthPercentage::Length(c.padding.top),
        right: LengthPercentage::Length(c.padding.right),
        bottom: LengthPercentage::Length(c.padding.bottom),
        left: LengthPercentage::Length(c.padding.left),
    };

    s.border = taffy::Rect {
        top: LengthPercentage::Length(c.border_width.top),
        right: LengthPercentage::Length(c.border_width.right),
        bottom: LengthPercentage::Length(c.border_width.bottom),
        left: LengthPercentage::Length(c.border_width.left),
    };

    s.flex_direction = match c.flex_direction {
        FlexDirection::Row => taffy::FlexDirection::Row,
        FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
        FlexDirection::Column => taffy::FlexDirection::Column,
        FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
    };

    s.flex_wrap = match c.flex_wrap {
        FlexWrap::NoWrap => taffy::FlexWrap::NoWrap,
        FlexWrap::Wrap => taffy::FlexWrap::Wrap,
        FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
    };

    s.align_items = Some(match c.align_items {
        AlignItems::Stretch => taffy::AlignItems::Stretch,
        AlignItems::FlexStart => taffy::AlignItems::FlexStart,
        AlignItems::FlexEnd => taffy::AlignItems::FlexEnd,
        AlignItems::Center => taffy::AlignItems::Center,
        AlignItems::Baseline => taffy::AlignItems::Baseline,
    });

    s.justify_content = Some(match c.justify_content {
        JustifyContent::FlexStart => taffy::JustifyContent::FlexStart,
        JustifyContent::FlexEnd => taffy::JustifyContent::FlexEnd,
        JustifyContent::Center => taffy::JustifyContent::Center,
        JustifyContent::SpaceBetween => taffy::JustifyContent::SpaceBetween,
        JustifyContent::SpaceAround => taffy::JustifyContent::SpaceAround,
        JustifyContent::SpaceEvenly => taffy::JustifyContent::SpaceEvenly,
    });

    s.flex_grow = c.flex_grow;
    s.flex_shrink = c.flex_shrink;
    s.flex_basis = to_dim(c.flex_basis);

    s.gap = Size {
        width: LengthPercentage::Length(c.column_gap),
        height: LengthPercentage::Length(c.row_gap),
    };

    if matches!(c.display, CssDisplay::Grid | CssDisplay::InlineGrid) {
        s.grid_template_columns = c
            .grid_template_columns
            .iter()
            .map(|t| parse_grid_track(t))
            .collect();
        s.grid_template_rows = c
            .grid_template_rows
            .iter()
            .map(|t| parse_grid_track(t))
            .collect();
    }

    s
}

fn parse_grid_track(tok: &str) -> TrackSizingFunction {
    let t = tok.trim().to_ascii_lowercase();
    if let Some(fr) = t.strip_suffix("fr")
        && let Ok(v) = fr.trim().parse::<f32>()
    {
        return fr_track(v.max(0.0));
    }
    if let Some(px) = t.strip_suffix("px")
        && let Ok(v) = px.trim().parse::<f32>()
    {
        return length(v.max(0.0));
    }
    if let Some(pct) = t.strip_suffix('%')
        && let Ok(v) = pct.trim().parse::<f32>()
    {
        return percent(v / 100.0);
    }
    auto()
}

fn fr_track(v: f32) -> TrackSizingFunction {
    taffy::TrackSizingFunction::Single(taffy::NonRepeatedTrackSizingFunction {
        min: taffy::MinTrackSizingFunction::Auto,
        max: taffy::MaxTrackSizingFunction::Fraction(v),
    })
}

fn to_dim(d: DimensionValue) -> Dimension {
    match d {
        DimensionValue::Auto => Dimension::Auto,
        DimensionValue::Px(v) => Dimension::Length(v),
        DimensionValue::Percent(p) => Dimension::Percent(p / 100.0),
    }
}

fn to_lpa(d: DimensionValue) -> LengthPercentageAuto {
    match d {
        DimensionValue::Auto => LengthPercentageAuto::Auto,
        DimensionValue::Px(v) => LengthPercentageAuto::Length(v),
        DimensionValue::Percent(p) => LengthPercentageAuto::Percent(p / 100.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_layout_box(
    doc: &Document,
    taffy_id: taffy::NodeId,
    origin_x: f32,
    origin_y: f32,
    viewport: Rect,
    taffy: &TaffyTree<MeasureContext>,
    node_map: &HashMap<taffy::NodeId, NodeId>,
    styles: &HashMap<NodeId, ComputedStyle>,
    text_by_dom: &HashMap<NodeId, String>,
    scroll_offsets: &HashMap<NodeId, (f32, f32)>,
    ancestor_visible: bool,
    boxes_by_node: &mut HashMap<NodeId, Rect>,
    visibility_by_node: &mut HashMap<NodeId, bool>,
    content_height: &mut f32,
) -> Option<LayoutBox> {
    let dom_id = *node_map.get(&taffy_id)?;
    let el = doc.as_element(dom_id)?;
    let layout = taffy.layout(taffy_id).ok()?;
    let style = styles.get(&dom_id).cloned().unwrap_or_default();

    let (x, y) = if style.position == CssPosition::Fixed {
        (layout.location.x, layout.location.y)
    } else {
        (origin_x + layout.location.x, origin_y + layout.location.y)
    };

    let border_rect = Rect::new(x, y, layout.size.width, layout.size.height);
    let content_rect = Rect::new(
        x + style.border_width.left + style.padding.left,
        y + style.border_width.top + style.padding.top,
        (layout.size.width
            - style.border_width.left
            - style.border_width.right
            - style.padding.left
            - style.padding.right)
            .max(0.0),
        (layout.size.height
            - style.border_width.top
            - style.border_width.bottom
            - style.padding.top
            - style.padding.bottom)
            .max(0.0),
    );

    let scroll_offset = scroll_offsets.get(&dom_id).copied().unwrap_or((0.0, 0.0));
    let self_visible = ancestor_visible
        && style.display != CssDisplay::None
        && style.visibility == Visibility::Visible
        && style.opacity > 0.001;
    let in_viewport =
        border_rect.width > 0.0 && border_rect.height > 0.0 && border_rect.intersects(viewport);

    boxes_by_node.insert(dom_id, border_rect);
    visibility_by_node.insert(dom_id, self_visible);
    *content_height = content_height.max(border_rect.bottom());

    let mut children = Vec::new();
    let child_origin_x = x - scroll_offset.0;
    let child_origin_y = y - scroll_offset.1;
    if let Ok(taffy_children) = taffy.children(taffy_id) {
        for child_tid in taffy_children {
            if let Some(child_box) = extract_layout_box(
                doc,
                child_tid,
                child_origin_x,
                child_origin_y,
                viewport,
                taffy,
                node_map,
                styles,
                text_by_dom,
                scroll_offsets,
                ancestor_visible && style.opacity > 0.001,
                boxes_by_node,
                visibility_by_node,
                content_height,
            ) {
                children.push(child_box);
            }
        }
    }

    Some(LayoutBox {
        node: dom_id,
        tag: (**el.local_name()).to_string(),
        border_rect,
        content_rect,
        style,
        text: text_by_dom.get(&dom_id).cloned(),
        image_src: el.attr("src").map(str::to_string),
        alt_text: el.attr("alt").map(str::to_string),
        href: el.attr("href").map(str::to_string),
        scroll_offset,
        is_visible: self_visible,
        in_viewport,
        children,
    })
}

fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}
