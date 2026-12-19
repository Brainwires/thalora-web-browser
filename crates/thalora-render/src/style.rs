//! CSS Cascade 5 engine directly over a live [`thalora_dom::Document`].
//!
//! Features:
//! - UA + author stylesheets (`<style>` and external CSS) + inline `style=""`
//! - Origin, `!important`, `@layer`, selector specificity, and source order
//! - Real selector matching via [`thalora_dom::select::Selector`] including
//!   live [`thalora_dom::ElementState`] (`:hover`, `:focus`, `:checked`, …)
//! - Inherited CSS custom properties (`--*`) with `var(--name, fallback)`
//! - `@media` (`min-width`, `max-width`, `prefers-color-scheme`, `print`) and
//!   `@container` width queries
//! - `::before` / `::after` pseudo-element `content` generation

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thalora_dom::{Document, NodeId, Selector};

use crate::color::{Rgba, parse_color};

/// Media / viewport environment for `@media` and unit resolution (`vw`/`vh`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MediaContext {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub dark_mode: bool,
    pub device_pixel_ratio: f32,
}

impl Default for MediaContext {
    fn default() -> Self {
        Self {
            viewport_width: 1280.0,
            viewport_height: 800.0,
            dark_mode: false,
            device_pixel_ratio: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Display {
    #[default]
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AlignItems {
    #[default]
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum JustifyContent {
    #[default]
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Visibility {
    #[default]
    Visible,
    Hidden,
    Collapse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PointerEvents {
    #[default]
    Auto,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Cursor {
    #[default]
    Auto,
    Default,
    Pointer,
    Text,
    Move,
    NotAllowed,
    Grab,
    Grabbing,
    Crosshair,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum DimensionValue {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn all(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
}

impl Default for Rgba {
    fn default() -> Self {
        Rgba::TRANSPARENT
    }
}

/// Resolved CSS properties for one element in a [`Document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: Position,
    pub box_sizing: BoxSizing,
    pub visibility: Visibility,
    pub pointer_events: PointerEvents,
    pub cursor: Cursor,
    pub opacity: f32,
    pub z_index: Option<i32>,

    // Sizing
    pub width: DimensionValue,
    pub height: DimensionValue,
    pub min_width: DimensionValue,
    pub min_height: DimensionValue,
    pub max_width: DimensionValue,
    pub max_height: DimensionValue,

    // Insets (for relative/absolute/fixed/sticky)
    pub top: DimensionValue,
    pub right: DimensionValue,
    pub bottom: DimensionValue,
    pub left: DimensionValue,

    // Box model
    pub margin: Edges,
    pub margin_left_auto: bool,
    pub margin_right_auto: bool,
    pub padding: Edges,
    pub border_width: Edges,
    pub border_color: Rgba,
    pub border_radius: [f32; 4],

    // Flex / Grid
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub align_items: AlignItems,
    pub justify_content: JustifyContent,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: DimensionValue,
    pub row_gap: f32,
    pub column_gap: f32,
    pub grid_template_columns: Vec<String>,
    pub grid_template_rows: Vec<String>,

    // Overflow & container
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub is_container: bool,

    // Paint & typography
    pub color: Rgba,
    pub background_color: Rgba,
    pub box_shadow: Option<BoxShadow>,
    pub font_size: f32,
    pub line_height: f32,
    pub font_family: String,
    pub font_weight: u16,
    pub italic: bool,
    pub text_align: TextAlign,
    pub underline: bool,

    // Pseudo-elements
    pub before_content: Option<String>,
    pub after_content: Option<String>,

    // Inherited custom properties (`--*`)
    pub custom_properties: HashMap<String, String>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Block,
            position: Position::Static,
            box_sizing: BoxSizing::ContentBox,
            visibility: Visibility::Visible,
            pointer_events: PointerEvents::Auto,
            cursor: Cursor::Auto,
            opacity: 1.0,
            z_index: None,
            width: DimensionValue::Auto,
            height: DimensionValue::Auto,
            min_width: DimensionValue::Auto,
            min_height: DimensionValue::Auto,
            max_width: DimensionValue::Auto,
            max_height: DimensionValue::Auto,
            top: DimensionValue::Auto,
            right: DimensionValue::Auto,
            bottom: DimensionValue::Auto,
            left: DimensionValue::Auto,
            margin: Edges::ZERO,
            margin_left_auto: false,
            margin_right_auto: false,
            padding: Edges::ZERO,
            border_width: Edges::ZERO,
            border_color: Rgba::TRANSPARENT,
            border_radius: [0.0; 4],
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            align_items: AlignItems::Stretch,
            justify_content: JustifyContent::FlexStart,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: DimensionValue::Auto,
            row_gap: 0.0,
            column_gap: 0.0,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            is_container: false,
            color: Rgba::BLACK,
            background_color: Rgba::TRANSPARENT,
            box_shadow: None,
            font_size: 16.0,
            line_height: 1.25,
            font_family: "sans-serif".to_string(),
            font_weight: 400,
            italic: false,
            text_align: TextAlign::Left,
            underline: false,
            before_content: None,
            after_content: None,
            custom_properties: HashMap::new(),
        }
    }
}

impl ComputedStyle {
    /// Creates an initial style inheriting CSS inherited properties from `parent`.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            line_height: parent.line_height,
            font_family: parent.font_family.clone(),
            font_weight: parent.font_weight,
            italic: parent.italic,
            text_align: parent.text_align,
            visibility: parent.visibility,
            pointer_events: parent.pointer_events,
            cursor: parent.cursor,
            custom_properties: parent.custom_properties.clone(),
            ..Self::default()
        }
    }

    pub fn creates_stacking_context(&self) -> bool {
        self.z_index.is_some()
            || self.opacity < 1.0
            || matches!(self.position, Position::Fixed | Position::Sticky)
    }

    pub fn is_scroll_container(&self) -> bool {
        matches!(self.overflow_x, Overflow::Scroll | Overflow::Auto)
            || matches!(self.overflow_y, Overflow::Scroll | Overflow::Auto)
    }

    pub fn clips_overflow(&self) -> bool {
        self.overflow_x != Overflow::Visible || self.overflow_y != Overflow::Visible
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    UserAgent = 0,
    Author = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PseudoElement {
    None,
    Before,
    After,
}

#[derive(Debug, Clone)]
struct Declaration {
    property: String,
    value: String,
    important: bool,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    selector: Selector,
    pseudo: PseudoElement,
    specificity: (u32, u32, u32),
    origin: Origin,
    layer_rank: u32,
    source_order: u32,
    container_query: Option<String>,
    declarations: Vec<Declaration>,
}

/// Built-in HTML5 User-Agent stylesheet.
const UA_STYLESHEET: &str = r#"
html, body { display: block; margin: 0; padding: 0; }
body { margin: 8px; }
head, script, style, title, meta, link, template, noscript, [hidden] { display: none; }
div, section, article, aside, main, header, footer, nav, figure, figcaption,
form, fieldset, ul, ol, dl, dt, dd, blockquote, pre, hr, table, caption { display: block; }
span, strong, b, em, i, u, small, mark, code, abbr, cite, q, time, label, a { display: inline; }
img, input, button, select, textarea, svg, canvas, video { display: inline-block; }
h1 { display: block; font-size: 32px; font-weight: 700; margin: 21px 0; }
h2 { display: block; font-size: 24px; font-weight: 700; margin: 19px 0; }
h3 { display: block; font-size: 18.72px; font-weight: 700; margin: 18px 0; }
h4 { display: block; font-size: 16px; font-weight: 700; margin: 21px 0; }
h5 { display: block; font-size: 13.28px; font-weight: 700; margin: 22px 0; }
h6 { display: block; font-size: 10.72px; font-weight: 700; margin: 25px 0; }
p { display: block; margin: 16px 0; }
ul, ol { margin: 16px 0; padding-left: 40px; }
li { display: block; }
a[href] { color: #0000ee; text-decoration: underline; cursor: pointer; }
a[href]:visited { color: #551a8b; }
strong, b { font-weight: 700; }
em, i { font-style: italic; }
code, pre { font-family: monospace; }
pre { margin: 16px 0; }
blockquote { margin: 16px 40px; }
hr { border-top: 1px solid #888; margin: 8px 0; }
button, input[type="submit"], input[type="button"], input[type="reset"] {
    background-color: #efefef;
    border: 1px solid #767676;
    border-radius: 3px;
    padding: 4px 10px;
    cursor: pointer;
}
input, textarea, select {
    background-color: #ffffff;
    border: 1px solid #767676;
    border-radius: 2px;
    padding: 3px 6px;
}
input[type="hidden"] { display: none; }
button:disabled, input:disabled, select:disabled, textarea:disabled {
    opacity: 0.55;
    cursor: not-allowed;
}
"#;

/// Style engine holding parsed stylesheets and computing [`ComputedStyle`]s
/// for all elements in a [`Document`].
pub struct StyleEngine {
    rules: Vec<CompiledRule>,
    layer_order: Vec<String>,
    next_order: u32,
    media: MediaContext,
}

impl StyleEngine {
    /// Creates a new style engine seeded with the UA stylesheet.
    pub fn new(media: MediaContext) -> Self {
        let mut engine = Self {
            rules: Vec::new(),
            layer_order: Vec::new(),
            next_order: 0,
            media,
        };
        engine.add_stylesheet_with_origin(UA_STYLESHEET, Origin::UserAgent);
        engine
    }

    /// Parses and adds an author stylesheet (from `<style>` or external `<link>`).
    pub fn add_stylesheet(&mut self, css: &str) {
        self.add_stylesheet_with_origin(css, Origin::Author);
    }

    /// Collects all `<style>` elements from `doc` plus `external_stylesheets`.
    pub fn from_document(
        doc: &Document,
        external_stylesheets: &[String],
        media: MediaContext,
    ) -> Self {
        let mut engine = Self::new(media);
        for sheet in external_stylesheets {
            engine.add_stylesheet(sheet);
        }
        if let Ok(style_nodes) = doc.query_selector_all(doc.document(), "style") {
            for node in style_nodes {
                if let Ok(Some(css)) = doc.text_content(node) {
                    engine.add_stylesheet(&css);
                }
            }
        }
        engine
    }

    fn layer_rank(&mut self, name: Option<&str>) -> u32 {
        match name {
            // Unlayered author rules beat all layered author rules (Cascade 5).
            None => u32::MAX,
            Some(name) => {
                if let Some(pos) = self.layer_order.iter().position(|n| n == name) {
                    pos as u32
                } else {
                    let rank = self.layer_order.len() as u32;
                    self.layer_order.push(name.to_string());
                    rank
                }
            }
        }
    }

    fn add_stylesheet_with_origin(&mut self, css: &str, origin: Origin) {
        let cleaned = strip_css_comments(css);
        self.parse_block(&cleaned, origin, None, None);
    }

    fn parse_block(
        &mut self,
        input: &str,
        origin: Origin,
        current_layer: Option<&str>,
        container_query: Option<&str>,
    ) {
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut i = 0;

        while i < len {
            skip_ws(bytes, &mut i);
            if i >= len {
                break;
            }
            if bytes[i] == b'@' {
                // Parse at-rule prelude up to `{` or `;`
                let start = i;
                while i < len && bytes[i] != b'{' && bytes[i] != b';' {
                    i += 1;
                }
                let prelude = input[start..i].trim();
                if i < len && bytes[i] == b';' {
                    i += 1;
                    // Handle `@layer a, b, c;` statement order declaration
                    if let Some(rest) = prelude
                        .strip_prefix("@layer")
                        .or_else(|| prelude.strip_prefix("@LAYER"))
                    {
                        for layer_name in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            let _ = self.layer_rank(Some(layer_name));
                        }
                    }
                    continue;
                }
                if i < len && bytes[i] == b'{' {
                    let body = extract_braced_block(input, &mut i);
                    let lower = prelude.to_ascii_lowercase();
                    if let Some(query) = lower.strip_prefix("@media") {
                        if eval_media_query(query.trim(), self.media) {
                            self.parse_block(body, origin, current_layer, container_query);
                        }
                    } else if let Some(rest) = lower.strip_prefix("@layer") {
                        let name = rest.trim();
                        let combined;
                        let layer_ref = if name.is_empty() {
                            current_layer
                        } else if let Some(parent) = current_layer {
                            combined = format!("{parent}.{name}");
                            Some(combined.as_str())
                        } else {
                            Some(name)
                        };
                        if let Some(l) = layer_ref {
                            let _ = self.layer_rank(Some(l));
                        }
                        self.parse_block(body, origin, layer_ref, container_query);
                    } else if let Some(query) = lower.strip_prefix("@container") {
                        self.parse_block(body, origin, current_layer, Some(query.trim()));
                    } else if lower.starts_with("@supports") {
                        // Optimistically accept modern layout declarations inside @supports
                        self.parse_block(body, origin, current_layer, container_query);
                    }
                }
                continue;
            }

            // Style rule: selector list `{ declarations }`
            let sel_start = i;
            while i < len && bytes[i] != b'{' && bytes[i] != b'}' {
                i += 1;
            }
            if i >= len || bytes[i] == b'}' {
                i += 1;
                continue;
            }
            let selector_list = input[sel_start..i].trim();
            let body = extract_braced_block(input, &mut i);
            let declarations = parse_declarations(body);
            if declarations.is_empty() {
                continue;
            }
            let layer_rank = self.layer_rank(current_layer);

            for raw_sel in split_top_level_commas(selector_list) {
                let raw_sel = raw_sel.trim();
                if raw_sel.is_empty() {
                    continue;
                }
                let (base_sel, pseudo) = split_pseudo_element(raw_sel);
                let Ok(selector) = Selector::parse(base_sel) else {
                    continue;
                };
                let specificity = compute_specificity(base_sel, pseudo != PseudoElement::None);
                let order = self.next_order;
                self.next_order += 1;
                self.rules.push(CompiledRule {
                    selector,
                    pseudo,
                    specificity,
                    origin,
                    layer_rank,
                    source_order: order,
                    container_query: container_query.map(str::to_string),
                    declarations: declarations.clone(),
                });
            }
        }
    }

    /// Computes [`ComputedStyle`] for every element reachable in `doc`'s composed tree.
    pub fn compute_styles(&self, doc: &Document) -> HashMap<NodeId, ComputedStyle> {
        let mut out = HashMap::new();
        let Some(root) = doc.document_element() else {
            return out;
        };
        let root_parent = ComputedStyle::default();
        self.compute_subtree(
            doc,
            root,
            &root_parent,
            16.0,
            self.media.viewport_width,
            &mut out,
        );
        out
    }

    fn compute_subtree(
        &self,
        doc: &Document,
        node: NodeId,
        parent_style: &ComputedStyle,
        root_font_size: f32,
        container_width: f32,
        out: &mut HashMap<NodeId, ComputedStyle>,
    ) {
        if doc.as_element(node).is_none() {
            return;
        }
        let style =
            self.compute_element_style(doc, node, parent_style, root_font_size, container_width);
        let next_root_fs = if Some(node) == doc.document_element() {
            style.font_size
        } else {
            root_font_size
        };
        let next_container_w = if style.is_container {
            match style.width {
                DimensionValue::Px(px) => px,
                DimensionValue::Percent(p) => container_width * (p / 100.0),
                DimensionValue::Auto => container_width,
            }
        } else {
            container_width
        };

        out.insert(node, style.clone());

        if let Ok(children) = doc.composed_children(node) {
            for child in children {
                if doc.as_element(child).is_some() {
                    self.compute_subtree(doc, child, &style, next_root_fs, next_container_w, out);
                }
            }
        }
    }

    /// Computes the cascaded style for a single element `node`.
    pub fn compute_element_style(
        &self,
        doc: &Document,
        node: NodeId,
        parent: &ComputedStyle,
        root_font_size: f32,
        container_width: f32,
    ) -> ComputedStyle {
        let mut style = ComputedStyle::inherit_from(parent);

        // Collect all matching declarations with Cascade 5 sort keys.
        // Key: (important, origin_key, layer_key, specificity, source_order)
        type CascadeKey = (bool, u8, u32, (u32, u32, u32), u32);
        let mut matched: Vec<(CascadeKey, PseudoElement, Declaration)> = Vec::new();

        for rule in &self.rules {
            if let Some(cq) = &rule.container_query
                && !eval_container_query(cq, container_width)
            {
                continue;
            }
            if doc.element_matches(node, &rule.selector).unwrap_or(false) {
                for decl in &rule.declarations {
                    // Per CSS Cascade 5:
                    // - Normal declarations: UA < Author (earlier layer < later layer < unlayered) < Inline
                    // - !important declarations: reverse origin and layer priority!
                    let (origin_rank, layer_key) = if decl.important {
                        let rev_origin = match rule.origin {
                            Origin::Author => 2,
                            Origin::UserAgent => 4,
                        };
                        let rev_layer = u32::MAX - rule.layer_rank;
                        (rev_origin, rev_layer)
                    } else {
                        let norm_origin = match rule.origin {
                            Origin::UserAgent => 0,
                            Origin::Author => 1,
                        };
                        (norm_origin, rule.layer_rank)
                    };
                    let key = (
                        decl.important,
                        origin_rank,
                        layer_key,
                        rule.specificity,
                        rule.source_order,
                    );
                    matched.push((key, rule.pseudo, decl.clone()));
                }
            }
        }

        // Inline `style=""` attribute
        if let Some(el) = doc.as_element(node)
            && let Some(inline_css) = el.attr("style")
        {
            for (idx, decl) in parse_declarations(inline_css).into_iter().enumerate() {
                let origin_rank = if decl.important { 3 } else { 2 };
                let key = (
                    decl.important,
                    origin_rank,
                    u32::MAX,
                    (u32::MAX, u32::MAX, u32::MAX),
                    idx as u32,
                );
                matched.push((key, PseudoElement::None, decl));
            }
        }

        matched.sort_by_key(|(k, _, _)| *k);

        // Pass 1: apply custom properties (`--*`) first so `var()` sees them.
        for (_, pseudo, decl) in &matched {
            if *pseudo == PseudoElement::None && decl.property.starts_with("--") {
                let resolved = resolve_vars(&decl.value, &style.custom_properties);
                style
                    .custom_properties
                    .insert(decl.property.clone(), resolved);
            }
        }

        // Pass 2: apply `font-size` first so `em` units on other properties use this element's font-size.
        for (_, pseudo, decl) in &matched {
            if *pseudo == PseudoElement::None && decl.property == "font-size" {
                let val = resolve_vars(&decl.value, &style.custom_properties);
                if let Some(px) =
                    parse_font_size(&val, parent.font_size, root_font_size, self.media)
                {
                    style.font_size = px;
                }
            }
        }

        // Pass 3: apply remaining declarations in cascade order.
        for (_, pseudo, decl) in &matched {
            if decl.property.starts_with("--") || decl.property == "font-size" {
                continue;
            }
            let val = resolve_vars(&decl.value, &style.custom_properties);
            match pseudo {
                PseudoElement::Before => {
                    if decl.property == "content" {
                        style.before_content = parse_css_content(&val);
                    }
                }
                PseudoElement::After => {
                    if decl.property == "content" {
                        style.after_content = parse_css_content(&val);
                    }
                }
                PseudoElement::None => {
                    apply_declaration(
                        &mut style,
                        &decl.property,
                        &val,
                        parent,
                        root_font_size,
                        self.media,
                    );
                }
            }
        }

        // Presentational HTML attributes (`width`, `height` on `<img>`, `<svg>`, `<canvas>`)
        if let Some(el) = doc.as_element(node)
            && matches!(
                &**el.local_name(),
                "img" | "svg" | "canvas" | "video" | "iframe"
            )
        {
            if style.width == DimensionValue::Auto
                && let Some(w) = el.attr("width").and_then(|v| v.trim().parse::<f32>().ok())
            {
                style.width = DimensionValue::Px(w);
            }
            if style.height == DimensionValue::Auto
                && let Some(h) = el.attr("height").and_then(|v| v.trim().parse::<f32>().ok())
            {
                style.height = DimensionValue::Px(h);
            }
        }

        style
    }
}

fn apply_declaration(
    style: &mut ComputedStyle,
    prop: &str,
    raw_val: &str,
    parent: &ComputedStyle,
    root_fs: f32,
    media: MediaContext,
) {
    let val = raw_val.trim();
    if val.is_empty() {
        return;
    }
    let lower = val.to_ascii_lowercase();
    let em = style.font_size;

    match prop {
        "display" => {
            style.display = match lower.as_str() {
                "none" => Display::None,
                "block" | "flow-root" | "list-item" | "table" => Display::Block,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "flex" => Display::Flex,
                "inline-flex" => Display::InlineFlex,
                "grid" => Display::Grid,
                "inline-grid" => Display::InlineGrid,
                _ => style.display,
            };
        }
        "position" => {
            style.position = match lower.as_str() {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => style.position,
            };
        }
        "box-sizing" => {
            style.box_sizing = match lower.as_str() {
                "border-box" => BoxSizing::BorderBox,
                "content-box" => BoxSizing::ContentBox,
                _ => style.box_sizing,
            };
        }
        "visibility" => {
            style.visibility = match lower.as_str() {
                "visible" => Visibility::Visible,
                "hidden" => Visibility::Hidden,
                "collapse" => Visibility::Collapse,
                "inherit" => parent.visibility,
                _ => style.visibility,
            };
        }
        "pointer-events" => {
            style.pointer_events = match lower.as_str() {
                "none" => PointerEvents::None,
                "auto" => PointerEvents::Auto,
                "inherit" => parent.pointer_events,
                _ => style.pointer_events,
            };
        }
        "cursor" => {
            style.cursor = match lower.as_str() {
                "auto" => Cursor::Auto,
                "default" => Cursor::Default,
                "pointer" => Cursor::Pointer,
                "text" => Cursor::Text,
                "move" => Cursor::Move,
                "not-allowed" => Cursor::NotAllowed,
                "grab" => Cursor::Grab,
                "grabbing" => Cursor::Grabbing,
                "crosshair" => Cursor::Crosshair,
                "wait" => Cursor::Wait,
                "inherit" => parent.cursor,
                _ => style.cursor,
            };
        }
        "opacity" => {
            if let Ok(v) = lower.parse::<f32>() {
                style.opacity = v.clamp(0.0, 1.0);
            }
        }
        "z-index" => {
            if lower == "auto" {
                style.z_index = None;
            } else if let Ok(z) = lower.parse::<i32>() {
                style.z_index = Some(z);
            }
        }
        "width" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.width = d;
            }
        }
        "height" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.height = d;
            }
        }
        "min-width" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.min_width = d;
            }
        }
        "min-height" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.min_height = d;
            }
        }
        "max-width" => {
            if lower == "none" {
                style.max_width = DimensionValue::Auto;
            } else if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.max_width = d;
            }
        }
        "max-height" => {
            if lower == "none" {
                style.max_height = DimensionValue::Auto;
            } else if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.max_height = d;
            }
        }
        "top" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.top = d;
            }
        }
        "right" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.right = d;
            }
        }
        "bottom" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.bottom = d;
            }
        }
        "left" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.left = d;
            }
        }
        "margin" => {
            let parts: Vec<&str> = val.split_whitespace().collect();
            let (t, r, b, l) = expand_four(&parts);
            style.margin.top = parse_length_px(t, em, root_fs, media).unwrap_or(0.0);
            style.margin.bottom = parse_length_px(b, em, root_fs, media).unwrap_or(0.0);
            if r.eq_ignore_ascii_case("auto") {
                style.margin_right_auto = true;
                style.margin.right = 0.0;
            } else {
                style.margin_right_auto = false;
                style.margin.right = parse_length_px(r, em, root_fs, media).unwrap_or(0.0);
            }
            if l.eq_ignore_ascii_case("auto") {
                style.margin_left_auto = true;
                style.margin.left = 0.0;
            } else {
                style.margin_left_auto = false;
                style.margin.left = parse_length_px(l, em, root_fs, media).unwrap_or(0.0);
            }
        }
        "margin-top" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.margin.top = v;
            }
        }
        "margin-right" => {
            if lower == "auto" {
                style.margin_right_auto = true;
                style.margin.right = 0.0;
            } else if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.margin_right_auto = false;
                style.margin.right = v;
            }
        }
        "margin-bottom" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.margin.bottom = v;
            }
        }
        "margin-left" => {
            if lower == "auto" {
                style.margin_left_auto = true;
                style.margin.left = 0.0;
            } else if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.margin_left_auto = false;
                style.margin.left = v;
            }
        }
        "padding" => {
            let parts: Vec<&str> = val.split_whitespace().collect();
            let (t, r, b, l) = expand_four(&parts);
            style.padding = Edges {
                top: parse_length_px(t, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                right: parse_length_px(r, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                bottom: parse_length_px(b, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                left: parse_length_px(l, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
            };
        }
        "padding-top" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.padding.top = v.max(0.0);
            }
        }
        "padding-right" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.padding.right = v.max(0.0);
            }
        }
        "padding-bottom" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.padding.bottom = v.max(0.0);
            }
        }
        "padding-left" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.padding.left = v.max(0.0);
            }
        }
        "border" => {
            if lower == "none" || lower == "0" {
                style.border_width = Edges::ZERO;
            } else {
                for tok in val.split_whitespace() {
                    if let Some(w) = parse_border_width(tok, em, root_fs, media) {
                        style.border_width = Edges::all(w);
                    } else if let Some(c) = parse_color(tok, style.color) {
                        style.border_color = c;
                    }
                }
            }
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let mut w = 0.0_f32;
            if lower != "none" && lower != "0" {
                for tok in val.split_whitespace() {
                    if let Some(pw) = parse_border_width(tok, em, root_fs, media) {
                        w = pw;
                    } else if let Some(c) = parse_color(tok, style.color) {
                        style.border_color = c;
                    }
                }
            }
            match prop {
                "border-top" => style.border_width.top = w,
                "border-right" => style.border_width.right = w,
                "border-bottom" => style.border_width.bottom = w,
                "border-left" => style.border_width.left = w,
                _ => {}
            }
        }
        "border-width" => {
            let parts: Vec<&str> = val.split_whitespace().collect();
            let (t, r, b, l) = expand_four(&parts);
            style.border_width = Edges {
                top: parse_border_width(t, em, root_fs, media).unwrap_or(0.0),
                right: parse_border_width(r, em, root_fs, media).unwrap_or(0.0),
                bottom: parse_border_width(b, em, root_fs, media).unwrap_or(0.0),
                left: parse_border_width(l, em, root_fs, media).unwrap_or(0.0),
            };
        }
        "border-color" => {
            if let Some(c) = parse_color(val, style.color) {
                style.border_color = c;
            }
        }
        "border-radius" => {
            let parts: Vec<&str> = val.split_whitespace().collect();
            let (tl, tr, br, bl) = expand_four(&parts);
            style.border_radius = [
                parse_length_px(tl, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                parse_length_px(tr, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                parse_length_px(br, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
                parse_length_px(bl, em, root_fs, media)
                    .unwrap_or(0.0)
                    .max(0.0),
            ];
        }
        "color" => {
            if lower == "inherit" {
                style.color = parent.color;
            } else if let Some(c) = parse_color(val, parent.color) {
                style.color = c;
            }
        }
        "background-color" => {
            if let Some(c) = parse_color(val, style.color) {
                style.background_color = c;
            }
        }
        "background" => {
            if lower == "none" || lower == "transparent" {
                style.background_color = Rgba::TRANSPARENT;
            } else if let Some(c) = parse_color(val, style.color) {
                style.background_color = c;
            } else {
                for tok in val.split_whitespace() {
                    if let Some(c) = parse_color(tok, style.color) {
                        style.background_color = c;
                        break;
                    }
                }
            }
        }
        "box-shadow" => {
            if lower == "none" {
                style.box_shadow = None;
            } else {
                style.box_shadow = parse_box_shadow(val, style.color, em, root_fs, media);
            }
        }
        "font-family" => {
            style.font_family = if lower == "inherit" {
                parent.font_family.clone()
            } else {
                val.to_string()
            };
        }
        "font-weight" => {
            style.font_weight = match lower.as_str() {
                "normal" => 400,
                "bold" => 700,
                "bolder" => (parent.font_weight + 200).min(900),
                "lighter" => parent.font_weight.saturating_sub(200).max(100),
                "inherit" => parent.font_weight,
                _ => lower
                    .parse::<u16>()
                    .unwrap_or(style.font_weight)
                    .clamp(100, 900),
            };
        }
        "font-style" => {
            style.italic = match lower.as_str() {
                "italic" | "oblique" => true,
                "normal" => false,
                "inherit" => parent.italic,
                _ => style.italic,
            };
        }
        "line-height" => {
            if lower == "normal" {
                style.line_height = 1.25;
            } else if let Ok(unitless) = lower.parse::<f32>() {
                style.line_height = unitless.max(0.5);
            } else if let Some(px) = parse_length_px(val, em, root_fs, media) {
                style.line_height = (px / style.font_size.max(1.0)).max(0.5);
            }
        }
        "text-align" => {
            style.text_align = match lower.as_str() {
                "left" | "start" => TextAlign::Left,
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                "justify" => TextAlign::Justify,
                "inherit" => parent.text_align,
                _ => style.text_align,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = lower.contains("underline");
        }
        "flex-direction" => {
            style.flex_direction = match lower.as_str() {
                "row" => FlexDirection::Row,
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => style.flex_direction,
            };
        }
        "flex-wrap" => {
            style.flex_wrap = match lower.as_str() {
                "nowrap" => FlexWrap::NoWrap,
                "wrap" => FlexWrap::Wrap,
                "wrap-reverse" => FlexWrap::WrapReverse,
                _ => style.flex_wrap,
            };
        }
        "align-items" => {
            style.align_items = match lower.as_str() {
                "stretch" => AlignItems::Stretch,
                "flex-start" | "start" => AlignItems::FlexStart,
                "flex-end" | "end" => AlignItems::FlexEnd,
                "center" => AlignItems::Center,
                "baseline" => AlignItems::Baseline,
                _ => style.align_items,
            };
        }
        "justify-content" => {
            style.justify_content = match lower.as_str() {
                "flex-start" | "start" => JustifyContent::FlexStart,
                "flex-end" | "end" => JustifyContent::FlexEnd,
                "center" => JustifyContent::Center,
                "space-between" => JustifyContent::SpaceBetween,
                "space-around" => JustifyContent::SpaceAround,
                "space-evenly" => JustifyContent::SpaceEvenly,
                _ => style.justify_content,
            };
        }
        "flex-grow" => {
            if let Ok(v) = lower.parse::<f32>() {
                style.flex_grow = v.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Ok(v) = lower.parse::<f32>() {
                style.flex_shrink = v.max(0.0);
            }
        }
        "flex-basis" => {
            if let Some(d) = parse_dimension(val, em, root_fs, media) {
                style.flex_basis = d;
            }
        }
        "flex" => {
            if lower == "none" {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.flex_basis = DimensionValue::Auto;
            } else if lower == "auto" {
                style.flex_grow = 1.0;
                style.flex_shrink = 1.0;
                style.flex_basis = DimensionValue::Auto;
            } else {
                let parts: Vec<&str> = val.split_whitespace().collect();
                if let Some(Ok(grow)) = parts.first().map(|s| s.parse::<f32>()) {
                    style.flex_grow = grow.max(0.0);
                    if parts.len() == 1 {
                        style.flex_shrink = 1.0;
                        style.flex_basis = DimensionValue::Px(0.0);
                    }
                }
                if let Some(Ok(shrink)) = parts.get(1).map(|s| s.parse::<f32>()) {
                    style.flex_shrink = shrink.max(0.0);
                }
                if let Some(basis) = parts.get(2)
                    && let Some(d) = parse_dimension(basis, em, root_fs, media)
                {
                    style.flex_basis = d;
                }
            }
        }
        "gap" => {
            let parts: Vec<&str> = val.split_whitespace().collect();
            if let Some(r) = parts
                .first()
                .and_then(|s| parse_length_px(s, em, root_fs, media))
            {
                style.row_gap = r.max(0.0);
                style.column_gap = parts
                    .get(1)
                    .and_then(|s| parse_length_px(s, em, root_fs, media))
                    .unwrap_or(r)
                    .max(0.0);
            }
        }
        "row-gap" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.row_gap = v.max(0.0);
            }
        }
        "column-gap" => {
            if let Some(v) = parse_length_px(val, em, root_fs, media) {
                style.column_gap = v.max(0.0);
            }
        }
        "grid-template-columns" => {
            style.grid_template_columns = expand_grid_tracks(val);
        }
        "grid-template-rows" => {
            style.grid_template_rows = expand_grid_tracks(val);
        }
        "overflow" => {
            let o = parse_overflow(&lower);
            style.overflow_x = o;
            style.overflow_y = o;
        }
        "overflow-x" => style.overflow_x = parse_overflow(&lower),
        "overflow-y" => style.overflow_y = parse_overflow(&lower),
        "container-type" => {
            style.is_container = matches!(lower.as_str(), "inline-size" | "size");
        }
        _ => {}
    }
}

fn parse_overflow(lower: &str) -> Overflow {
    match lower {
        "hidden" | "clip" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        _ => Overflow::Visible,
    }
}

fn expand_grid_tracks(val: &str) -> Vec<String> {
    let mut tracks = Vec::new();
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return tracks;
    }
    // Expand simple `repeat(N, track)` expressions
    let mut rest = trimmed;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("repeat(")
            && let Some(end) = after.find(')')
        {
            let inner = &after[..end];
            if let Some((count_s, track_s)) = inner.split_once(',')
                && let Ok(count) = count_s.trim().parse::<usize>()
            {
                for _ in 0..count.min(64) {
                    tracks.push(track_s.trim().to_string());
                }
            }
            rest = &after[end + 1..];
            continue;
        }
        let next_ws = rest.find(char::is_whitespace).unwrap_or(rest.len());
        tracks.push(rest[..next_ws].to_string());
        rest = &rest[next_ws..];
    }
    tracks
}

fn parse_box_shadow(
    val: &str,
    current_color: Rgba,
    em: f32,
    root_fs: f32,
    media: MediaContext,
) -> Option<BoxShadow> {
    let mut lengths = Vec::new();
    let mut color = Rgba::new(0, 0, 0, 64);
    for tok in val.split_whitespace() {
        if tok.eq_ignore_ascii_case("inset") {
            continue;
        }
        if let Some(px) = parse_length_px(tok, em, root_fs, media) {
            lengths.push(px);
        } else if let Some(c) = parse_color(tok, current_color) {
            color = c;
        }
    }
    if lengths.len() < 2 {
        return None;
    }
    Some(BoxShadow {
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur: lengths.get(2).copied().unwrap_or(0.0).max(0.0),
        spread: lengths.get(3).copied().unwrap_or(0.0),
        color,
    })
}

fn parse_css_content(val: &str) -> Option<String> {
    let t = val.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("normal") {
        return None;
    }
    if ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
        && t.len() >= 2
    {
        return Some(t[1..t.len() - 1].to_string());
    }
    Some(t.to_string())
}

fn parse_border_width(tok: &str, em: f32, root_fs: f32, media: MediaContext) -> Option<f32> {
    match tok.to_ascii_lowercase().as_str() {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => parse_length_px(tok, em, root_fs, media).map(|v| v.max(0.0)),
    }
}

fn parse_font_size(val: &str, parent_fs: f32, root_fs: f32, media: MediaContext) -> Option<f32> {
    let lower = val.trim().to_ascii_lowercase();
    match lower.as_str() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "larger" => Some(parent_fs * 1.2),
        "smaller" => Some(parent_fs / 1.2),
        "inherit" => Some(parent_fs),
        _ => {
            if let Some(pct) = lower.strip_suffix('%') {
                pct.trim()
                    .parse::<f32>()
                    .ok()
                    .map(|p| parent_fs * (p / 100.0))
            } else {
                parse_length_px(&lower, parent_fs, root_fs, media)
            }
        }
    }
}

fn parse_dimension(
    val: &str,
    em: f32,
    root_fs: f32,
    media: MediaContext,
) -> Option<DimensionValue> {
    let lower = val.trim().to_ascii_lowercase();
    if lower == "auto" {
        return Some(DimensionValue::Auto);
    }
    if let Some(pct) = lower.strip_suffix('%') {
        return pct.trim().parse::<f32>().ok().map(DimensionValue::Percent);
    }
    parse_length_px(&lower, em, root_fs, media).map(DimensionValue::Px)
}

/// Parses a CSS length (`px`, `em`, `rem`, `pt`, `vw`, `vh`, `0`, or simple `calc()`).
pub fn parse_length_px(val: &str, em: f32, root_fs: f32, media: MediaContext) -> Option<f32> {
    let lower = val.trim().to_ascii_lowercase();
    if lower == "0" {
        return Some(0.0);
    }
    if let Some(inner) = lower
        .strip_prefix("calc(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return eval_calc(inner, em, root_fs, media);
    }
    if let Some(n) = lower.strip_suffix("px") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = lower.strip_suffix("rem") {
        return n.trim().parse::<f32>().ok().map(|v| v * root_fs);
    }
    if let Some(n) = lower.strip_suffix("em") {
        return n.trim().parse::<f32>().ok().map(|v| v * em);
    }
    if let Some(n) = lower.strip_suffix("pt") {
        return n.trim().parse::<f32>().ok().map(|v| v * (96.0 / 72.0));
    }
    if let Some(n) = lower.strip_suffix("vw") {
        return n
            .trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * media.viewport_width / 100.0);
    }
    if let Some(n) = lower.strip_suffix("vh") {
        return n
            .trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * media.viewport_height / 100.0);
    }
    None
}

fn eval_calc(expr: &str, em: f32, root_fs: f32, media: MediaContext) -> Option<f32> {
    let tokens: Vec<&str> = expr.split_whitespace().collect();
    if tokens.len() == 1 {
        return parse_length_px(tokens[0], em, root_fs, media);
    }
    if tokens.len() == 3 {
        let lhs = parse_length_px(tokens[0], em, root_fs, media)
            .or_else(|| tokens[0].parse::<f32>().ok())?;
        let rhs = parse_length_px(tokens[2], em, root_fs, media)
            .or_else(|| tokens[2].parse::<f32>().ok())?;
        return match tokens[1] {
            "+" => Some(lhs + rhs),
            "-" => Some(lhs - rhs),
            "*" => Some(lhs * rhs),
            "/" if rhs != 0.0 => Some(lhs / rhs),
            _ => None,
        };
    }
    None
}

fn expand_four<'a>(parts: &[&'a str]) -> (&'a str, &'a str, &'a str, &'a str) {
    match parts.len() {
        0 => ("0", "0", "0", "0"),
        1 => (parts[0], parts[0], parts[0], parts[0]),
        2 => (parts[0], parts[1], parts[0], parts[1]),
        3 => (parts[0], parts[1], parts[2], parts[1]),
        _ => (parts[0], parts[1], parts[2], parts[3]),
    }
}

/// Resolves `var(--name)` and `var(--name, fallback)` recursively.
pub fn resolve_vars(input: &str, vars: &HashMap<String, String>) -> String {
    resolve_vars_depth(input, vars, 0)
}

fn resolve_vars_depth(input: &str, vars: &HashMap<String, String>, depth: usize) -> String {
    if depth > 8 || !input.contains("var(") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("var(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        if let Some(close) = find_matching_paren(after) {
            let inner = &after[..close];
            let (name, fallback) = match inner.split_once(',') {
                Some((n, f)) => (n.trim(), Some(f.trim())),
                None => (inner.trim(), None),
            };
            if let Some(found) = vars.get(name) {
                out.push_str(&resolve_vars_depth(found, vars, depth + 1));
            } else if let Some(fb) = fallback {
                out.push_str(&resolve_vars_depth(fb, vars, depth + 1));
            }
            rest = &after[close + 1..];
        } else {
            out.push_str(&rest[pos..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn parse_declarations(body: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for part in split_declarations(body) {
        let part = part.trim();
        let Some((prop, raw_val)) = part.split_once(':') else {
            continue;
        };
        let prop = prop.trim();
        if prop.is_empty() {
            continue;
        }
        let property = if prop.starts_with("--") {
            prop.to_string()
        } else {
            prop.to_ascii_lowercase()
        };
        let val_trimmed = raw_val.trim();
        let (value, important) = if let Some(stripped) = val_trimmed
            .strip_suffix("!important")
            .or_else(|| val_trimmed.strip_suffix("!IMPORTANT"))
        {
            (stripped.trim().to_string(), true)
        } else {
            (val_trimmed.to_string(), false)
        };
        if !value.is_empty() {
            out.push(Declaration {
                property,
                value,
                important,
            });
        }
    }
    out
}

fn split_declarations(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut paren = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = body.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b';' if paren == 0 => {
                out.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < body.len() {
        out.push(&body[start..]);
    }
    out
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    for (i, b) in input.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 => {
                out.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < input.len() {
        out.push(&input[start..]);
    }
    out
}

fn split_pseudo_element(sel: &str) -> (&str, PseudoElement) {
    let trimmed = sel.trim();
    for (suffix, kind) in [
        ("::before", PseudoElement::Before),
        (":before", PseudoElement::Before),
        ("::after", PseudoElement::After),
        (":after", PseudoElement::After),
    ] {
        if let Some(base) = trimmed.strip_suffix(suffix) {
            let base = base.trim();
            return (if base.is_empty() { "*" } else { base }, kind);
        }
    }
    (trimmed, PseudoElement::None)
}

/// Computes `(a, b, c)` CSS selector specificity.
pub fn compute_specificity(selector: &str, has_pseudo_element: bool) -> (u32, u32, u32) {
    let mut a = 0u32;
    let mut b = 0u32;
    let mut c = u32::from(has_pseudo_element);

    let bytes = selector.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'#' => {
                a += 1;
                i += 1;
                while i < len && is_ident(bytes[i]) {
                    i += 1;
                }
            }
            b'.' => {
                b += 1;
                i += 1;
                while i < len && is_ident(bytes[i]) {
                    i += 1;
                }
            }
            b'[' => {
                b += 1;
                while i < len && bytes[i] != b']' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            }
            b':' => {
                if i + 1 < len && bytes[i + 1] == b':' {
                    c += 1;
                    i += 2;
                } else {
                    b += 1;
                    i += 1;
                }
                while i < len && is_ident(bytes[i]) {
                    i += 1;
                }
                if i < len && bytes[i] == b'(' {
                    let mut depth = 1usize;
                    i += 1;
                    while i < len && depth > 0 {
                        if bytes[i] == b'(' {
                            depth += 1;
                        } else if bytes[i] == b')' {
                            depth -= 1;
                        }
                        i += 1;
                    }
                }
            }
            b'*' | b'>' | b'+' | b'~' | b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
            }
            ch if ch.is_ascii_alphabetic() => {
                c += 1;
                while i < len && is_ident(bytes[i]) {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    (a, b, c)
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn eval_media_query(query: &str, media: MediaContext) -> bool {
    if query.is_empty() {
        return true;
    }
    // Comma-separated media query list: logical OR
    query
        .split(',')
        .any(|branch| eval_media_branch(branch.trim(), media))
}

fn eval_media_branch(branch: &str, media: MediaContext) -> bool {
    let lower = branch.to_ascii_lowercase();
    let (negated, rest) = if let Some(r) = lower.strip_prefix("not ") {
        (true, r.trim())
    } else if let Some(r) = lower.strip_prefix("only ") {
        (false, r.trim())
    } else {
        (false, lower.as_str())
    };
    let mut matches = true;
    for part in rest.split(" and ") {
        let part = part.trim();
        if part.is_empty() || part == "all" || part == "screen" {
            continue;
        }
        if part == "print" {
            matches = false;
            break;
        }
        if let Some(inner) = part.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
            && !eval_media_feature(inner.trim(), media)
        {
            matches = false;
            break;
        }
    }
    if negated { !matches } else { matches }
}

fn eval_media_feature(feature: &str, media: MediaContext) -> bool {
    let Some((name, val)) = feature.split_once(':') else {
        return true;
    };
    let name = name.trim();
    let val = val.trim();
    match name {
        "min-width" => {
            parse_length_px(val, 16.0, 16.0, media).is_none_or(|px| media.viewport_width >= px)
        }
        "max-width" => {
            parse_length_px(val, 16.0, 16.0, media).is_none_or(|px| media.viewport_width <= px)
        }
        "min-height" => {
            parse_length_px(val, 16.0, 16.0, media).is_none_or(|px| media.viewport_height >= px)
        }
        "max-height" => {
            parse_length_px(val, 16.0, 16.0, media).is_none_or(|px| media.viewport_height <= px)
        }
        "prefers-color-scheme" => match val {
            "dark" => media.dark_mode,
            "light" => !media.dark_mode,
            _ => true,
        },
        _ => true,
    }
}

fn eval_container_query(query: &str, container_width: f32) -> bool {
    let media = MediaContext {
        viewport_width: container_width,
        ..MediaContext::default()
    };
    if let Some(start) = query.find('(')
        && let Some(end) = query.rfind(')')
        && end > start
    {
        return eval_media_feature(&query[start + 1..end], media);
    }
    true
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn extract_braced_block<'a>(input: &'a str, i: &mut usize) -> &'a str {
    let bytes = input.as_bytes();
    debug_assert_eq!(bytes[*i], b'{');
    *i += 1;
    let start = *i;
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    while *i < bytes.len() && depth > 0 {
        let b = bytes[*i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
        }
        *i += 1;
    }
    let end = if depth == 0 { *i - 1 } else { *i };
    &input[start..end]
}
