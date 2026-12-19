//! Platform-neutral Accessibility (A11y) tree mapper over live [`thalora_dom::Document`].
//!
//! Traverses the flat composed tree via [`thalora_dom::Document::composed_children`]
//! so open/closed Shadow DOM roots and `<slot>` distributions are represented
//! faithfully without mutating the DOM.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thalora_dom::{Document, ElementData, ElementState, NodeData, NodeId};
use thalora_render::{Display, LayoutTree, Rect, Visibility};

/// Platform-neutral semantic accessibility role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum A11yRole {
    Document,
    Heading,
    Button,
    Link,
    TextField,
    CheckBox,
    ComboBox,
    Navigation,
    Main,
    Form,
    Dialog,
    List,
    ListItem,
    Image,
    StaticText,
    Generic,
}

/// A single node inside an [`A11yTree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct A11yNode {
    pub id: u64,
    pub role: A11yRole,
    pub name: String,
    pub value: Option<String>,
    pub level: Option<u8>,
    pub checked: Option<bool>,
    pub disabled: bool,
    pub focused: bool,
    pub bounds: Option<Rect>,
    pub children: Vec<u64>,
}

/// Platform-neutral accessibility tree produced from a live DOM document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct A11yTree {
    pub root: Option<u64>,
    pub nodes: Vec<A11yNode>,
}

impl A11yTree {
    /// Looks up an [`A11yNode`] by its stable `id`.
    pub fn get(&self, id: u64) -> Option<&A11yNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Returns all nodes matching `role` in pre-order traversal order.
    pub fn find_by_role(&self, role: A11yRole) -> Vec<&A11yNode> {
        self.nodes.iter().filter(|n| n.role == role).collect()
    }
}

/// Builds a Shadow-DOM-aware [`A11yTree`] from `doc` and an optional [`LayoutTree`].
pub fn build_a11y_tree(doc: &Document, layout: Option<&LayoutTree>) -> A11yTree {
    let doc_root = doc.document();
    let root_id = node_a11y_id(doc, doc_root);
    let title = extract_document_title(doc);

    let mut nodes = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(doc_root);

    let root_index = nodes.len();
    nodes.push(A11yNode {
        id: root_id,
        role: A11yRole::Document,
        name: title,
        value: None,
        level: None,
        checked: None,
        disabled: false,
        focused: false,
        bounds: layout.map(|l| l.viewport),
        children: Vec::new(),
    });

    let mut root_children = Vec::new();
    if let Ok(children) = doc.composed_children(doc_root) {
        for child in children {
            collect_node(
                doc,
                layout,
                child,
                &mut visited,
                &mut nodes,
                &mut root_children,
            );
        }
    }
    nodes[root_index].children = root_children;

    A11yTree {
        root: Some(root_id),
        nodes,
    }
}

fn node_a11y_id(doc: &Document, id: NodeId) -> u64 {
    doc.serial(id).unwrap_or_else(|_| id.to_bits())
}

fn collect_node(
    doc: &Document,
    layout: Option<&LayoutTree>,
    node_id: NodeId,
    visited: &mut HashSet<NodeId>,
    nodes: &mut Vec<A11yNode>,
    parent_children: &mut Vec<u64>,
) {
    if !visited.insert(node_id) {
        return;
    }

    let Ok(data) = doc.data(node_id) else {
        return;
    };

    match data {
        NodeData::Text(text) => {
            let trimmed = normalize_whitespace(text);
            if trimmed.is_empty() {
                return;
            }
            let id = node_a11y_id(doc, node_id);
            nodes.push(A11yNode {
                id,
                role: A11yRole::StaticText,
                name: trimmed,
                value: None,
                level: None,
                checked: None,
                disabled: false,
                focused: false,
                bounds: layout.and_then(|l| l.rect_of(node_id)),
                children: Vec::new(),
            });
            parent_children.push(id);
        }
        NodeData::DocumentFragment => {
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    collect_node(doc, layout, child, visited, nodes, parent_children);
                }
            }
        }
        NodeData::Element(el) => {
            if is_a11y_ignored_element(node_id, el, layout) {
                return;
            }

            let tag = el.local_name().to_ascii_lowercase();
            let has_explicit_semantics = el.attr("role").is_some()
                || el.attr("aria-label").is_some_and(|s| !s.trim().is_empty())
                || el.attr("aria-labelledby").is_some();

            // Structural pass-through elements without explicit ARIA semantics.
            if matches!(tag.as_str(), "html" | "body" | "slot") && !has_explicit_semantics {
                if let Ok(children) = doc.composed_children(node_id) {
                    for child in children {
                        collect_node(doc, layout, child, visited, nodes, parent_children);
                    }
                }
                return;
            }

            let (role, level) = resolve_role_and_level(el, &tag);
            let state = doc.element_state(node_id).unwrap_or(ElementState::EMPTY);
            let name = compute_accessible_name(doc, node_id, el, &tag, role);
            let value = compute_value(el, &tag);
            let checked = compute_checked(el, state, role);
            let disabled = state.contains(ElementState::DISABLED)
                || el.has_attr("disabled")
                || el
                    .attr("aria-disabled")
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            let focused = state.contains(ElementState::FOCUS);
            let bounds = layout.and_then(|l| l.rect_of(node_id));

            let id = node_a11y_id(doc, node_id);
            let node_index = nodes.len();
            nodes.push(A11yNode {
                id,
                role,
                name,
                value,
                level,
                checked,
                disabled,
                focused,
                bounds,
                children: Vec::new(),
            });
            parent_children.push(id);

            let mut child_ids = Vec::new();
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    collect_node(doc, layout, child, visited, nodes, &mut child_ids);
                }
            }
            nodes[node_index].children = child_ids;
        }
        NodeData::Document
        | NodeData::Doctype { .. }
        | NodeData::Comment(_)
        | NodeData::ProcessingInstruction { .. } => {}
    }
}

fn is_a11y_ignored_element(node_id: NodeId, el: &ElementData, layout: Option<&LayoutTree>) -> bool {
    let tag = el.local_name().to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "head" | "script" | "style" | "noscript" | "meta" | "link" | "title" | "template"
    ) {
        return true;
    }

    if tag.as_str() == "input"
        && el
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
    {
        return true;
    }

    if el.has_attr("hidden")
        || el
            .attr("aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }

    if let Some(tree) = layout
        && let Some(style) = tree.styles.get(&node_id)
    {
        return style.display == Display::None || style.visibility != Visibility::Visible;
    }

    if let Some(inline_style) = el.attr("style") {
        return inline_style_is_hidden(inline_style);
    }

    false
}

fn inline_style_is_hidden(style: &str) -> bool {
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let val = val
            .trim()
            .trim_end_matches("!important")
            .trim()
            .to_ascii_lowercase();
        if (prop == "display" && val == "none")
            || (prop == "visibility" && (val == "hidden" || val == "collapse"))
        {
            return true;
        }
    }
    false
}

fn resolve_role_and_level(el: &ElementData, tag: &str) -> (A11yRole, Option<u8>) {
    if let Some(raw_role) = el.attr("role") {
        for token in raw_role.split_ascii_whitespace() {
            let role_lower = token.to_ascii_lowercase();
            let mapped = match role_lower.as_str() {
                "document" => Some(A11yRole::Document),
                "heading" => Some(A11yRole::Heading),
                "button" => Some(A11yRole::Button),
                "link" => Some(A11yRole::Link),
                "textbox" | "searchbox" | "spinbutton" => Some(A11yRole::TextField),
                "checkbox" | "switch" | "radio" => Some(A11yRole::CheckBox),
                "combobox" | "listbox" => Some(A11yRole::ComboBox),
                "navigation" => Some(A11yRole::Navigation),
                "main" => Some(A11yRole::Main),
                "form" => Some(A11yRole::Form),
                "dialog" | "alertdialog" => Some(A11yRole::Dialog),
                "list" => Some(A11yRole::List),
                "listitem" => Some(A11yRole::ListItem),
                "img" | "image" => Some(A11yRole::Image),
                "none" | "presentation" | "generic" => Some(A11yRole::Generic),
                _ => None,
            };
            if let Some(role) = mapped {
                let level = if role == A11yRole::Heading {
                    parse_aria_level(el).or(Some(2))
                } else {
                    None
                };
                return (role, level);
            }
        }
    }

    match tag {
        "h1" => (A11yRole::Heading, Some(1)),
        "h2" => (A11yRole::Heading, Some(2)),
        "h3" => (A11yRole::Heading, Some(3)),
        "h4" => (A11yRole::Heading, Some(4)),
        "h5" => (A11yRole::Heading, Some(5)),
        "h6" => (A11yRole::Heading, Some(6)),
        "button" => (A11yRole::Button, None),
        "a" if el.has_attr("href") => (A11yRole::Link, None),
        "input" => {
            let input_type = el.attr("type").unwrap_or("text").to_ascii_lowercase();
            match input_type.as_str() {
                "button" | "submit" | "reset" => (A11yRole::Button, None),
                "checkbox" | "radio" => (A11yRole::CheckBox, None),
                _ => (A11yRole::TextField, None),
            }
        }
        "textarea" => (A11yRole::TextField, None),
        "select" => (A11yRole::ComboBox, None),
        "nav" => (A11yRole::Navigation, None),
        "main" => (A11yRole::Main, None),
        "form" => (A11yRole::Form, None),
        "dialog" => (A11yRole::Dialog, None),
        "ul" | "ol" | "menu" => (A11yRole::List, None),
        "li" => (A11yRole::ListItem, None),
        "img" => (A11yRole::Image, None),
        _ => (A11yRole::Generic, None),
    }
}

fn parse_aria_level(el: &ElementData) -> Option<u8> {
    el.attr("aria-level")
        .and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|&lvl| (1..=6).contains(&lvl))
}

fn compute_accessible_name(
    doc: &Document,
    node_id: NodeId,
    el: &ElementData,
    tag: &str,
    role: A11yRole,
) -> String {
    if let Some(label) = el.attr("aria-label") {
        let cleaned = normalize_whitespace(label);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }

    if let Some(ids) = el.attr("aria-labelledby") {
        let mut parts = Vec::new();
        for target_id in ids.split_ascii_whitespace() {
            if let Some(target_node) = doc.get_element_by_id(target_id) {
                let text = collect_composed_text(doc, target_node);
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }

    if tag == "img"
        && let Some(alt) = el.attr("alt")
    {
        return normalize_whitespace(alt);
    }

    if tag == "input"
        && role == A11yRole::Button
        && let Some(val) = el.attr("value")
    {
        let cleaned = normalize_whitespace(val);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }

    if matches!(
        role,
        A11yRole::Heading | A11yRole::Button | A11yRole::Link | A11yRole::ListItem
    ) {
        let composed = collect_composed_text(doc, node_id);
        if !composed.is_empty() {
            return composed;
        }
    }

    if matches!(role, A11yRole::TextField | A11yRole::ComboBox)
        && let Some(ph) = el.attr("placeholder")
    {
        let cleaned = normalize_whitespace(ph);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }

    if let Some(title) = el.attr("title") {
        let cleaned = normalize_whitespace(title);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }

    String::new()
}

fn compute_value(el: &ElementData, tag: &str) -> Option<String> {
    if let Some(v) = el
        .attr("aria-valuetext")
        .or_else(|| el.attr("aria-valuenow"))
    {
        return Some(v.to_string());
    }
    if matches!(tag, "input" | "textarea" | "select") {
        return el.attr("value").map(ToString::to_string);
    }
    None
}

fn compute_checked(el: &ElementData, state: ElementState, role: A11yRole) -> Option<bool> {
    if role != A11yRole::CheckBox {
        return None;
    }
    if state.contains(ElementState::CHECKED_OVERRIDDEN) {
        return Some(state.contains(ElementState::CHECKED));
    }
    if let Some(aria_checked) = el.attr("aria-checked") {
        if aria_checked.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        if aria_checked.eq_ignore_ascii_case("false") {
            return Some(false);
        }
    }
    Some(state.contains(ElementState::CHECKED) || el.has_attr("checked"))
}

fn extract_document_title(doc: &Document) -> String {
    let Some(head) = doc.head() else {
        return String::new();
    };
    let Ok(children) = doc.children(head) else {
        return String::new();
    };
    for child in children {
        if let Some(el) = doc.as_element(child)
            && el.is_html_named("title")
        {
            return collect_composed_text(doc, child);
        }
    }
    String::new()
}

fn collect_composed_text(doc: &Document, root: NodeId) -> String {
    let mut parts = Vec::new();
    let mut visited = HashSet::new();
    collect_composed_text_inner(doc, root, &mut visited, &mut parts);
    normalize_whitespace(&parts.join(" "))
}

fn collect_composed_text_inner(
    doc: &Document,
    node_id: NodeId,
    visited: &mut HashSet<NodeId>,
    parts: &mut Vec<String>,
) {
    if !visited.insert(node_id) {
        return;
    }
    let Ok(data) = doc.data(node_id) else {
        return;
    };
    match data {
        NodeData::Text(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        NodeData::Element(el) => {
            if el.has_attr("hidden")
                || el
                    .attr("aria-hidden")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            {
                return;
            }
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    collect_composed_text_inner(doc, child, visited, parts);
                }
            }
        }
        NodeData::DocumentFragment | NodeData::Document => {
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    collect_composed_text_inner(doc, child, visited, parts);
                }
            }
        }
        _ => {}
    }
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
