//! Agent-facing page snapshot with stable element refs.
//!
//! Renders the current page as a compact, indented outline of interactive
//! elements (with refs such as `e12`) plus enough structure and text to
//! orient an agent:
//!
//! ```text
//! - heading "Sign in" [level=1]
//! - form
//!   - textbox "Username" [ref=e1]
//!   - textbox "Password" (password) [ref=e2]
//!   - checkbox "Remember me" [checked] [ref=e3]
//!   - button "Sign in" [ref=e4]
//! - link "About" -> /about [ref=e5]
//! ```
//!
//! Refs are backed by generation-checked [`NodeId`]s in the live
//! `thalora_dom::Document`. A ref stays attached to the exact same DOM node
//! across snapshots even when siblings are inserted or reordered, and becomes
//! stale (`stale_ref`, never silently resolving to a different element) when
//! the node is detached or the page navigates.
//!
//! Pass `diff: true` in [`SnapshotOptions`] to receive only the lines added or
//! removed since the previous snapshot of the same page and scope.

use super::accessibility::{
    attr_map, compute_accessible_name, heading_level, implicit_role, text_of,
};
use std::collections::HashMap;
use thalora_dom::{Document, NodeId};

/// Tags whose subtree never appears in a snapshot.
const SKIP_TAGS: &[&str] = &[
    "head", "script", "style", "template", "noscript", "svg", "math", "iframe", "object",
];

/// Interactive tags whose descendants are summarised by the element itself.
const LEAF_TAGS: &[&str] = &[
    "a", "button", "input", "select", "textarea", "option", "summary",
];

/// Roles shown as structure (without refs unless also interactive).
const STRUCTURE_ROLES: &[&str] = &[
    "heading",
    "navigation",
    "main",
    "form",
    "dialog",
    "banner",
    "contentinfo",
    "complementary",
    "search",
    "region",
    "article",
];

/// Block elements whose own text is shown as `- text "..."` lines.
const TEXT_TAGS: &[&str] = &[
    "p",
    "li",
    "td",
    "th",
    "dd",
    "dt",
    "blockquote",
    "figcaption",
    "pre",
    "caption",
];

const MAX_NAME_CHARS: usize = 100;
const MAX_TEXT_CHARS: usize = 160;
/// Upper bound on DP table cells (`prev_mid * curr_mid`) for exact LCS diffing.
const MAX_LCS_CELLS: usize = 250_000;

/// Options for [`build_snapshot`].
#[derive(Debug, Clone, Copy)]
pub struct SnapshotOptions {
    /// Approximate output budget in tokens (~4 characters per token).
    pub max_tokens: usize,
    /// Only list interactive elements (no headings, landmarks or text).
    pub interactive_only: bool,
    /// Return only changes since the previous snapshot of the same page and scope.
    /// Falls back to a full snapshot if no prior baseline exists.
    pub diff: bool,
    /// Append layout bounding boxes `[box=x,y,w,h]` (and `[offscreen]` when
    /// outside the viewport) computed directly from the live DOM via `thalora-render`.
    pub include_boxes: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            max_tokens: 4000,
            interactive_only: false,
            diff: false,
            include_boxes: false,
        }
    }
}

/// A rendered snapshot (full or incremental diff).
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub text: String,
    /// Interactive elements present in the current snapshot view.
    pub ref_count: usize,
    /// Whether lines were dropped to fit `max_tokens`.
    pub truncated: bool,
    /// True when `text` is an incremental diff against the previous snapshot.
    pub is_diff: bool,
    /// True when `is_diff` is true and nothing changed since the previous snapshot.
    pub unchanged: bool,
}

#[derive(Debug, Clone)]
struct RefTarget {
    node: NodeId,
    tag: String,
}

#[derive(Debug, Clone)]
struct LastSnapshot {
    root: NodeId,
    interactive_only: bool,
    lines: Vec<String>,
}

/// Refs and diff baseline issued for one version of a page.
#[derive(Debug, Default, Clone)]
pub struct RefTable {
    /// Page version the refs belong to (see `PageDom::version_key`).
    page: Option<String>,
    by_node: HashMap<NodeId, String>,
    by_ref: HashMap<String, RefTarget>,
    next: u32,
    last_snapshot: Option<LastSnapshot>,
}

impl RefTable {
    /// Start a new ref namespace if `page` differs from the current one.
    fn enter_page(&mut self, page: &str) {
        if self.page.as_deref() != Some(page) {
            *self = Self {
                page: Some(page.to_string()),
                ..Self::default()
            };
        }
    }

    fn ref_for(&mut self, node: NodeId, tag: &str) -> String {
        if let Some(existing) = self.by_node.get(&node) {
            return existing.clone();
        }
        self.next += 1;
        let r = format!("e{}", self.next);
        self.by_node.insert(node, r.clone());
        self.by_ref.insert(
            r.clone(),
            RefTarget {
                node,
                tag: tag.to_string(),
            },
        );
        r
    }

    /// Resolve `r` to its live [`NodeId`] for page version `page` in `doc`.
    /// Fails with a `stale_ref` message if the ref wasn't issued for this page
    /// version, the node was detached/freed, or its tag no longer matches.
    pub fn resolve_node(&self, page: &str, r: &str, doc: &Document) -> Result<NodeId, String> {
        let stale = || {
            format!(
                "stale_ref: '{r}' is not a ref on the current page (the page changed or the \
                 ref came from an older snapshot). Take a new browser_snapshot."
            )
        };
        if self.page.as_deref() != Some(page) {
            return Err(stale());
        }
        let target = self.by_ref.get(r).ok_or_else(stale)?;
        if !doc.is_connected(target.node).unwrap_or(false) {
            return Err(stale());
        }
        match doc.as_element(target.node) {
            Some(el) if **el.local_name() == *target.tag => Ok(target.node),
            _ => Err(stale()),
        }
    }

    /// Resolve `r` to a current structural CSS selector for the live element in
    /// `doc`. Because refs are backed by [`NodeId`], the returned selector
    /// reflects the element's *current* position even after sibling insertions.
    pub fn resolve(&self, page: &str, r: &str, doc: &Document) -> Result<String, String> {
        let node = self.resolve_node(page, r, doc)?;
        Ok(css_path(doc, node))
    }

    /// Returns all currently issued `(ref_label, NodeId)` pairs for `page`
    /// sorted by ref index.
    pub fn entries(&self, page: &str) -> Vec<(String, NodeId)> {
        if self.page.as_deref() != Some(page) {
            return Vec::new();
        }
        let mut out: Vec<(u32, String, NodeId)> = self
            .by_ref
            .iter()
            .map(|(k, v)| {
                let num = k
                    .strip_prefix('e')
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(u32::MAX);
                (num, k.clone(), v.node)
            })
            .collect();
        out.sort_by_key(|(num, _, _)| *num);
        out.into_iter().map(|(_, k, node)| (k, node)).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Interactive,
    Structure,
    Text,
}

struct Line {
    depth: usize,
    kind: LineKind,
    text: String,
}

/// Build a snapshot of `doc`, issuing refs in `table` for page `page`.
/// With `focus`, only the subtree of the element matching that selector is
/// rendered.
pub fn build_snapshot(
    doc: &Document,
    page: &str,
    table: &mut RefTable,
    options: SnapshotOptions,
    focus: Option<&str>,
) -> Result<Snapshot, String> {
    build_snapshot_with_state(doc, page, table, options, focus, &LiveForms::new())
}

/// The live value and checkedness of form controls, by node, on a page
/// running JavaScript (see `PageDom::live_form_states`). A control that is
/// not in the map is described from its attributes.
pub type LiveForms = HashMap<NodeId, (String, bool)>;

/// [`build_snapshot`], describing form controls by their live state where
/// `live` has it (what the user typed, checked or chose, and what page
/// scripts set) instead of their markup.
pub fn build_snapshot_with_state(
    doc: &Document,
    page: &str,
    table: &mut RefTable,
    options: SnapshotOptions,
    focus: Option<&str>,
    live: &LiveForms,
) -> Result<Snapshot, String> {
    table.enter_page(page);

    let root = match focus {
        Some(selector) => doc
            .query_selector(doc.document(), selector)
            .map_err(|_| "invalid focus selector".to_string())?
            .ok_or_else(|| "focus element not found".to_string())?,
        None => match doc.document_element() {
            Some(root) => root,
            None => {
                return Ok(Snapshot {
                    text: String::new(),
                    ref_count: 0,
                    truncated: false,
                    is_diff: false,
                    unchanged: false,
                });
            }
        },
    };

    build_snapshot_from_root(doc, root, table, options, live, None)
}

fn build_snapshot_from_root(
    doc: &Document,
    root: NodeId,
    table: &mut RefTable,
    options: SnapshotOptions,
    live: &LiveForms,
    layout: Option<&thalora_render::LayoutTree>,
) -> Result<Snapshot, String> {
    let mut lines = Vec::new();
    walk(root, doc, 0, table, options, live, layout, &mut lines);

    let max_chars = options.max_tokens.saturating_mul(4);
    let (rendered_lines, full_snapshot) = render_lines(lines, max_chars);

    let previous = table.last_snapshot.replace(LastSnapshot {
        root,
        interactive_only: options.interactive_only,
        lines: rendered_lines.clone(),
    });

    if options.diff
        && let Some(prev) = previous
        && prev.root == root
        && prev.interactive_only == options.interactive_only
    {
        return Ok(render_diff(
            &prev.lines,
            &rendered_lines,
            full_snapshot.ref_count,
            max_chars,
        ));
    }

    Ok(full_snapshot)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    el: NodeId,
    doc: &Document,
    depth: usize,
    table: &mut RefTable,
    options: SnapshotOptions,
    live: &LiveForms,
    layout: Option<&thalora_render::LayoutTree>,
    lines: &mut Vec<Line>,
) {
    let Some(data) = doc.as_element(el) else {
        return;
    };
    let tag = &**data.local_name();
    if SKIP_TAGS.contains(&tag) || is_hidden(doc, el) {
        return;
    }
    if let Some(tree) = layout
        && !tree.is_node_visible(el)
    {
        return;
    }
    let attrs = attr_map(doc, el);
    let role = attrs
        .get("role")
        .copied()
        .filter(|r| !r.is_empty())
        .or_else(|| implicit_role(tag, &attrs));
    let interactive = is_interactive(tag, &attrs, role);
    let structural =
        !options.interactive_only && role.is_some_and(|r| STRUCTURE_ROLES.contains(&r));

    let mut child_depth = depth;
    if interactive || structural {
        let role_label = role.unwrap_or(if interactive { "generic" } else { tag });
        let mut line = format!("- {role_label}");
        let mut name = clean(&compute_accessible_name(doc, el), MAX_NAME_CHARS);
        if name.is_empty() && interactive && !matches!(tag, "input" | "select" | "textarea") {
            // e.g. <div role="button">Save</div>: fall back to the text content
            name = clean(&text_of(doc, el), MAX_NAME_CHARS);
        }
        if !name.is_empty() {
            line.push_str(&format!(" \"{name}\""));
        }
        line.push_str(&describe(tag, &attrs, doc, el, live));
        if interactive {
            let r = table.ref_for(el, tag);
            line.push_str(&format!(" [ref={r}]"));
        }
        if options.include_boxes
            && let Some(tree) = layout
            && let Some(rect) = tree.rect_of(el)
        {
            line.push_str(&format!(
                " [box={},{},{},{}]",
                rect.x.round() as i32,
                rect.y.round() as i32,
                rect.width.round() as i32,
                rect.height.round() as i32
            ));
            if !tree.is_in_viewport(el) {
                line.push_str(" [offscreen]");
            }
        }
        lines.push(Line {
            depth,
            kind: if interactive {
                LineKind::Interactive
            } else {
                LineKind::Structure
            },
            text: line,
        });
        child_depth = depth + 1;
        if interactive && LEAF_TAGS.contains(&tag) {
            return;
        }
    } else if !options.interactive_only && TEXT_TAGS.contains(&tag) {
        let own_text = doc.child_text_content(el).unwrap_or_default();
        let text = clean(&own_text, MAX_TEXT_CHARS);
        if !text.is_empty() {
            lines.push(Line {
                depth,
                kind: LineKind::Text,
                text: format!("- text \"{text}\""),
            });
        }
    }

    let children: Vec<NodeId> = match doc.composed_children(el) {
        Ok(children) => children
            .into_iter()
            .filter(|&c| doc.as_element(c).is_some())
            .collect(),
        Err(_) => return,
    };
    for child in children {
        walk(child, doc, child_depth, table, options, live, layout, lines);
    }
}

fn is_hidden(doc: &Document, el: NodeId) -> bool {
    let Some(v) = doc.as_element(el) else {
        return false;
    };
    if v.has_attr("hidden") || v.attr("aria-hidden") == Some("true") {
        return true;
    }
    if &**v.local_name() == "input"
        && v.attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
    {
        return true;
    }
    if let Some(style) = v.attr("style") {
        let style: String = style
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if style.contains("display:none") || style.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

fn is_interactive(tag: &str, attrs: &HashMap<&str, &str>, role: Option<&str>) -> bool {
    match tag {
        "a" => attrs.contains_key("href"),
        "button" | "select" | "textarea" | "summary" => true,
        "input" => attrs
            .get("type")
            .is_none_or(|t| !t.eq_ignore_ascii_case("hidden")),
        _ => {
            role.is_some_and(|r| {
                matches!(
                    r,
                    "button"
                        | "link"
                        | "checkbox"
                        | "radio"
                        | "switch"
                        | "tab"
                        | "menuitem"
                        | "menuitemcheckbox"
                        | "menuitemradio"
                        | "option"
                        | "textbox"
                        | "searchbox"
                        | "combobox"
                        | "slider"
                        | "spinbutton"
                        | "treeitem"
                )
            }) || attrs.contains_key("onclick")
                || attrs.get("contenteditable").is_some_and(|v| *v != "false")
                || attrs
                    .get("tabindex")
                    .and_then(|t| t.trim().parse::<i32>().ok())
                    .is_some_and(|t| t >= 0)
        }
    }
}

/// Extra state shown after the name: level, input type, value, checked, …
fn describe(
    tag: &str,
    attrs: &HashMap<&str, &str>,
    doc: &Document,
    el: NodeId,
    live: &LiveForms,
) -> String {
    let mut out = String::new();
    if let Some(level) = heading_level(tag) {
        out.push_str(&format!(" [level={level}]"));
    }
    if tag == "input" {
        let input_type = attrs.get("type").map(|t| t.to_ascii_lowercase());
        let is_password = input_type.as_deref() == Some("password");
        if let Some(t) = input_type.as_deref()
            && !matches!(
                t,
                "text" | "checkbox" | "radio" | "submit" | "button" | "search" | "range" | "number"
            )
        {
            out.push_str(&format!(" ({t})"));
        }
        let value = match live.get(&el) {
            Some((value, _)) => Some(value.as_str()),
            None => attrs.get("value").copied(),
        };
        if let Some(value) = value.filter(|v| !v.is_empty())
            && !matches!(
                input_type.as_deref(),
                Some("checkbox" | "radio" | "submit" | "button" | "image" | "reset")
            )
        {
            if is_password {
                out.push_str(" value=\"•••\"");
            } else {
                out.push_str(&format!(" value=\"{}\"", clean(value, 60)));
            }
        }
    }
    if tag == "select" {
        let options: Vec<NodeId> = doc
            .descendant_elements(el)
            .map(|it| {
                it.filter(|&o| {
                    doc.as_element(o)
                        .is_some_and(|o| &**o.local_name() == "option")
                })
                .collect()
            })
            .unwrap_or_default();
        let chosen = options
            .iter()
            .find(|&&o| match live.get(&o) {
                Some((_, selected)) => *selected,
                None => doc.as_element(o).is_some_and(|o| o.has_attr("selected")),
            })
            .or(options.first());
        if let Some(&chosen) = chosen {
            let text = text_of(doc, chosen);
            out.push_str(&format!(" value=\"{}\"", clean(&text, 60)));
        }
        out.push_str(&format!(" ({} options)", options.len()));
    }
    if tag == "a"
        && let Some(href) = attrs.get("href")
    {
        out.push_str(&format!(" -> {}", clean(href, 80)));
    }
    for (attr, label) in [
        ("checked", "checked"),
        ("disabled", "disabled"),
        ("required", "required"),
        ("readonly", "readonly"),
    ] {
        let set = match live.get(&el) {
            Some((_, checked)) if attr == "checked" => *checked,
            _ => attrs.contains_key(attr),
        };
        if set {
            out.push_str(&format!(" [{label}]"));
        }
    }
    match attrs.get("aria-expanded").copied() {
        Some("true") => out.push_str(" [expanded]"),
        Some("false") => out.push_str(" [collapsed]"),
        _ => {}
    }
    if attrs.get("aria-checked") == Some(&"true") {
        out.push_str(" [checked]");
    }
    if attrs.get("aria-selected") == Some(&"true") {
        out.push_str(" [selected]");
    }
    out
}

/// Collapse whitespace, escape quotes and truncate to `max` characters.
fn clean(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped = collapsed.replace('"', "\\\"");
    if escaped.chars().count() > max {
        format!("{}…", escaped.chars().take(max).collect::<String>())
    } else {
        escaped
    }
}

/// Exact structural selector: `html > body:nth-child(2) > div:nth-child(1) …`.
fn css_path(doc: &Document, el: NodeId) -> String {
    let mut parts = Vec::new();
    let mut current = Some(el);
    while let Some(e) = current {
        let Some(data) = doc.as_element(e) else {
            break;
        };
        let tag = &**data.local_name();
        let parent = doc.parent_element(e).ok().flatten();
        match parent {
            Some(p) => {
                let index = doc
                    .element_children(p)
                    .ok()
                    .and_then(|mut children| children.position(|c| c == e))
                    .map_or(1, |i| i + 1);
                parts.push(format!("{tag}:nth-child({index})"));
            }
            None => parts.push(tag.to_string()),
        }
        current = parent;
    }
    parts.reverse();
    parts.join(" > ")
}

/// Join lines within `max_chars`, dropping text, then structure, then
/// trailing interactive lines if needed. Returns the formatted lines and the
/// rendered full [`Snapshot`].
fn render_lines(mut lines: Vec<Line>, max_chars: usize) -> (Vec<String>, Snapshot) {
    let size =
        |lines: &[Line]| -> usize { lines.iter().map(|l| l.depth * 2 + l.text.len() + 1).sum() };
    let mut truncated = false;

    for kind in [LineKind::Text, LineKind::Structure] {
        while size(&lines) > max_chars {
            let Some(pos) = lines.iter().rposition(|l| l.kind == kind) else {
                break;
            };
            lines.remove(pos);
            truncated = true;
        }
    }

    let total_interactive = lines
        .iter()
        .filter(|l| l.kind == LineKind::Interactive)
        .count();
    let mut dropped = 0;
    while size(&lines) > max_chars && !lines.is_empty() {
        lines.pop();
        dropped += 1;
        truncated = true;
    }
    let ref_count = lines
        .iter()
        .filter(|l| l.kind == LineKind::Interactive)
        .count();

    let formatted: Vec<String> = lines
        .iter()
        .map(|line| format!("{}{}", "  ".repeat(line.depth), line.text))
        .collect();

    let mut text = String::new();
    for line in &formatted {
        text.push_str(line);
        text.push('\n');
    }
    if dropped > 0 {
        text.push_str(&format!(
            "… {} more interactive elements not shown (raise max_tokens or use focus_ref)\n",
            total_interactive - ref_count
        ));
    } else if truncated {
        text.push_str("… some text and structure omitted to fit max_tokens\n");
    }
    let snapshot = Snapshot {
        text,
        ref_count,
        truncated,
        is_diff: false,
        unchanged: false,
    };
    (formatted, snapshot)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp<'a> {
    Equal(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

/// Compute a minimal line-level diff between `prev` and `curr`, trimming
/// identical prefix/suffix lines first and using LCS on the remaining span.
fn compute_diff<'a>(prev: &'a [String], curr: &'a [String]) -> Vec<DiffOp<'a>> {
    let mut prefix = 0;
    while prefix < prev.len() && prefix < curr.len() && prev[prefix] == curr[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < prev.len() - prefix
        && suffix < curr.len() - prefix
        && prev[prev.len() - 1 - suffix] == curr[curr.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let prev_mid = &prev[prefix..prev.len() - suffix];
    let curr_mid = &curr[prefix..curr.len() - suffix];

    let mut ops = Vec::with_capacity(prev.len().max(curr.len()));
    for line in &prev[..prefix] {
        ops.push(DiffOp::Equal(line));
    }

    if !prev_mid.is_empty()
        && !curr_mid.is_empty()
        && prev_mid.len() * curr_mid.len() <= MAX_LCS_CELLS
    {
        let n = prev_mid.len();
        let m = curr_mid.len();
        let mut dp = vec![0u32; (n + 1) * (m + 1)];
        let idx = |i: usize, j: usize| i * (m + 1) + j;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[idx(i, j)] = if prev_mid[i] == curr_mid[j] {
                    dp[idx(i + 1, j + 1)] + 1
                } else {
                    dp[idx(i + 1, j)].max(dp[idx(i, j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if prev_mid[i] == curr_mid[j] {
                ops.push(DiffOp::Equal(&prev_mid[i]));
                i += 1;
                j += 1;
            } else if dp[idx(i + 1, j)] >= dp[idx(i, j + 1)] {
                ops.push(DiffOp::Remove(&prev_mid[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Add(&curr_mid[j]));
                j += 1;
            }
        }
        while i < n {
            ops.push(DiffOp::Remove(&prev_mid[i]));
            i += 1;
        }
        while j < m {
            ops.push(DiffOp::Add(&curr_mid[j]));
            j += 1;
        }
    } else {
        for line in prev_mid {
            ops.push(DiffOp::Remove(line));
        }
        for line in curr_mid {
            ops.push(DiffOp::Add(line));
        }
    }

    for line in &prev[prev.len() - suffix..] {
        ops.push(DiffOp::Equal(line));
    }

    ops
}

/// Render a compact incremental diff with 1 line of unchanged context around
/// each changed hunk.
fn render_diff(prev: &[String], curr: &[String], ref_count: usize, max_chars: usize) -> Snapshot {
    if prev == curr {
        return Snapshot {
            text: "(no changes since last snapshot)\n".to_string(),
            ref_count,
            truncated: false,
            is_diff: true,
            unchanged: true,
        };
    }

    let ops = compute_diff(prev, curr);
    let mut keep = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        if !matches!(op, DiffOp::Equal(_)) {
            keep[i] = true;
            if i > 0 {
                keep[i - 1] = true;
            }
            if i + 1 < ops.len() {
                keep[i + 1] = true;
            }
        }
    }

    let mut text = String::new();
    let mut truncated = false;
    let mut prev_emitted = false;
    let mut skipped_gap = false;

    for (i, op) in ops.iter().enumerate() {
        if !keep[i] {
            if prev_emitted {
                skipped_gap = true;
            }
            continue;
        }
        if skipped_gap {
            if text.len() + 4 > max_chars {
                truncated = true;
                break;
            }
            text.push_str("...\n");
            skipped_gap = false;
        }
        let line = match op {
            DiffOp::Equal(s) => format!("  {s}\n"),
            DiffOp::Remove(s) => format!("- {s}\n"),
            DiffOp::Add(s) => format!("+ {s}\n"),
        };
        if text.len() + line.len() > max_chars && !text.is_empty() {
            truncated = true;
            break;
        }
        text.push_str(&line);
        prev_emitted = true;
    }

    if truncated {
        text.push_str(
            "… diff truncated to fit max_tokens (request full snapshot with diff: false)\n",
        );
    }

    Snapshot {
        text,
        ref_count,
        truncated,
        is_diff: true,
        unchanged: false,
    }
}

#[cfg(feature = "core")]
impl super::HeadlessWebBrowser {
    /// Snapshot the current page, issuing refs for its interactive elements.
    /// `focus_ref` limits the snapshot to that element's subtree.
    pub fn snapshot(
        &mut self,
        options: SnapshotOptions,
        focus_ref: Option<&str>,
    ) -> anyhow::Result<Snapshot> {
        if self.page.is_empty() {
            return Err(anyhow::anyhow!("No page loaded. Navigate to a page first."));
        }
        let page = self.page.version_key();
        let focus_node = match focus_ref {
            Some(r) => Some(self.resolve_ref_node(r)?),
            None => None,
        };
        // On a page running JavaScript, values and checkedness are state of
        // the controls, not markup
        let live = self.page.live_form_states();
        let external_css = &self.external_stylesheets;
        let render_engine = &self.render_engine;
        let media = self.media_context();
        let refs = &mut self.snapshot_refs;
        let mut snap = self
            .page
            .with_doc(|doc| {
                refs.enter_page(&page);
                let root = match focus_node {
                    Some(node) => node,
                    None => match doc.document_element() {
                        Some(root) => root,
                        None => {
                            return Ok(Snapshot {
                                text: String::new(),
                                ref_count: 0,
                                truncated: false,
                                is_diff: false,
                                unchanged: false,
                            });
                        }
                    },
                };
                let layout = if options.include_boxes {
                    Some(render_engine.layout(doc, external_css, media))
                } else {
                    None
                };
                build_snapshot_from_root(doc, root, refs, options, &live, layout.as_ref())
            })
            .map_err(|e| anyhow::anyhow!(e))?;

        // Include child `<iframe>` snapshots (with frame-scoped refs `f1:e1`)
        // when taking a full-page (non-focused, non-diff) snapshot.
        if focus_node.is_none() && !snap.is_diff {
            if self.frames.frames().is_empty() {
                self.refresh_frames();
            }
            let (frame_text, frame_refs) = self.frames.render_snapshots(options);
            if !frame_text.is_empty() {
                snap.text.push_str(&frame_text);
                snap.ref_count += frame_refs;
            }
        }
        Ok(snap)
    }

    /// Resolve a ref from [`snapshot`](Self::snapshot) to its live [`NodeId`].
    pub fn resolve_ref_node(&self, r: &str) -> anyhow::Result<NodeId> {
        let page = self.page.version_key();
        self.page
            .with_doc(|doc| self.snapshot_refs.resolve_node(&page, r, doc))
            .map_err(|e| anyhow::anyhow!(e))
    }

    /// Resolve a ref from [`snapshot`](Self::snapshot) to a CSS selector
    /// (supports both top-level `eN` and frame-scoped `f1:eN` refs).
    pub fn resolve_ref(&self, r: &str) -> anyhow::Result<String> {
        if let Some((_frame_id, sel)) = self
            .frames
            .resolve_scoped_ref(r)
            .map_err(|e| anyhow::anyhow!(e))?
        {
            return Ok(sel);
        }
        let page = self.page.version_key();
        self.page
            .with_doc(|doc| self.snapshot_refs.resolve(&page, r, doc))
            .map_err(|e| anyhow::anyhow!(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!DOCTYPE html><html><head><title>T</title><script>var x;</script></head>
    <body>
      <h1>Sign in</h1>
      <p>Welcome back. Please log in.</p>
      <form id="login">
        <input type="hidden" name="csrf" value="secret">
        <label for="u">Username</label><input id="u" name="user" value="ann">
        <label for="p">Password</label><input id="p" type="password" name="pass" value="hunter2">
        <input type="checkbox" name="remember" checked aria-label="Remember me">
        <select name="lang"><option>English</option><option selected>French</option></select>
        <button type="submit">Sign <b>in</b></button>
      </form>
      <div style="display: none"><a href="/hidden">Hidden</a></div>
      <a href="/about"><span>About us</span></a>
      <div role="button" tabindex="0">Custom</div>
    </body></html>"#;

    fn page_doc() -> Document {
        Document::parse_html(PAGE)
    }

    fn snap(table: &mut RefTable, options: SnapshotOptions) -> Snapshot {
        build_snapshot(&page_doc(), "page-1", table, options, None).unwrap()
    }

    #[test]
    fn renders_interactive_elements_with_refs_and_structure() {
        let mut table = RefTable::default();
        let s = snap(&mut table, SnapshotOptions::default());
        let text = &s.text;
        assert!(text.contains("- heading \"Sign in\" [level=1]"), "{text}");
        assert!(
            text.contains("- text \"Welcome back. Please log in.\""),
            "{text}"
        );
        assert!(
            text.contains("textbox \"Username\" value=\"ann\" [ref="),
            "{text}"
        );
        assert!(
            text.contains("textbox \"Password\" (password) value=\"•••\" [ref="),
            "{text}"
        );
        assert!(!text.contains("hunter2"), "password leaked: {text}");
        assert!(!text.contains("secret"), "hidden input shown: {text}");
        assert!(
            text.contains("checkbox \"Remember me\" [checked] [ref="),
            "{text}"
        );
        assert!(
            text.contains("combobox value=\"French\" (2 options) [ref="),
            "{text}"
        );
        assert!(text.contains("button \"Sign in\" [ref="), "{text}");
        assert!(text.contains("link \"About us\" -> /about [ref="), "{text}");
        assert!(text.contains("button \"Custom\" [ref="), "{text}");
        assert!(!text.contains("Hidden"), "display:none shown: {text}");
        assert!(!text.contains("var x"), "script shown: {text}");
        // form controls are nested under the form
        assert!(text.contains("\n  - textbox \"Username\""), "{text}");
        assert_eq!(s.ref_count, 7, "{text}");
        assert!(!s.truncated);
        assert!(!s.is_diff);
        assert!(!s.unchanged);
    }

    #[test]
    fn refs_are_stable_and_resolve_to_the_element() {
        let mut table = RefTable::default();
        let first = snap(&mut table, SnapshotOptions::default()).text;
        let second = snap(&mut table, SnapshotOptions::default()).text;
        assert_eq!(first, second);

        let line = first
            .lines()
            .find(|l| l.contains("button \"Sign in\""))
            .unwrap();
        let r = line.rsplit("[ref=").next().unwrap().trim_end_matches(']');
        let doc = page_doc();
        let selector = table.resolve("page-1", r, &doc).unwrap();
        let el = doc
            .query_selector(doc.document(), &selector)
            .unwrap()
            .unwrap();
        assert_eq!(&**doc.as_element(el).unwrap().local_name(), "button");
    }

    #[test]
    fn node_id_refs_survive_sibling_insertion_and_detect_detachment() {
        let mut doc =
            Document::parse_html(r#"<div id="box"><button id="save">Save</button></div>"#);
        let mut table = RefTable::default();
        let first =
            build_snapshot(&doc, "page-1", &mut table, SnapshotOptions::default(), None).unwrap();
        let line = first.text.lines().find(|l| l.contains("Save")).unwrap();
        let save_ref = line.rsplit("[ref=").next().unwrap().trim_end_matches(']');
        let save_node = doc.get_element_by_id("save").unwrap();

        // Insert a new button *before* #save — its nth-child index shifts from 1 to 2
        let box_node = doc.get_element_by_id("box").unwrap();
        let cancel = doc.create_element("button").unwrap();
        doc.set_attribute(cancel, "id", "cancel").unwrap();
        doc.set_text_content(cancel, "Cancel").unwrap();
        doc.insert_before(box_node, cancel, Some(save_node))
            .unwrap();

        // Resolving save_ref still points directly to #save (never aliased to #cancel)
        assert_eq!(
            table.resolve_node("page-1", save_ref, &doc).unwrap(),
            save_node
        );
        let updated_selector = table.resolve("page-1", save_ref, &doc).unwrap();
        assert_eq!(
            doc.query_selector(doc.document(), &updated_selector)
                .unwrap(),
            Some(save_node)
        );

        // Next snapshot keeps the exact same ref for #save and issues a new ref for #cancel
        let second =
            build_snapshot(&doc, "page-1", &mut table, SnapshotOptions::default(), None).unwrap();
        assert!(
            second
                .text
                .contains(&format!("button \"Save\" [ref={save_ref}]")),
            "{}",
            second.text
        );

        // Detaching #save makes save_ref stale immediately
        doc.remove(save_node).unwrap();
        let err = table.resolve("page-1", save_ref, &doc).unwrap_err();
        assert!(err.starts_with("stale_ref"), "{err}");
    }

    #[test]
    fn refs_from_another_page_version_are_stale() {
        let mut table = RefTable::default();
        snap(&mut table, SnapshotOptions::default());
        let doc = page_doc();
        let err = table.resolve("page-2", "e1", &doc).unwrap_err();
        assert!(err.starts_with("stale_ref"), "{err}");
        let err = table.resolve("page-1", "e999", &doc).unwrap_err();
        assert!(err.starts_with("stale_ref"), "{err}");
    }

    #[test]
    fn diff_mode_returns_full_first_then_unchanged_then_minimal_delta() {
        let mut doc = Document::parse_html(
            r#"<h1>Shop</h1>
               <p>Items in cart</p>
               <p id="qty">Quantity: 1</p>
               <button id="inc">Add</button>
               <a href="/help">Help</a>"#,
        );
        let mut table = RefTable::default();
        let diff_opts = SnapshotOptions {
            diff: true,
            ..SnapshotOptions::default()
        };

        // First call with diff: true has no baseline → full snapshot
        let first = build_snapshot(&doc, "page-1", &mut table, diff_opts, None).unwrap();
        assert!(!first.is_diff);
        assert!(!first.unchanged);
        assert!(first.text.contains("Quantity: 1"), "{}", first.text);

        // Second call with no mutations → unchanged diff
        let unchanged = build_snapshot(&doc, "page-1", &mut table, diff_opts, None).unwrap();
        assert!(unchanged.is_diff);
        assert!(unchanged.unchanged);
        assert!(unchanged.text.contains("no changes"), "{}", unchanged.text);

        // Mutate just #qty → compact delta containing only the changed line + context
        let qty = doc.get_element_by_id("qty").unwrap();
        doc.set_text_content(qty, "Quantity: 2").unwrap();
        let delta = build_snapshot(&doc, "page-1", &mut table, diff_opts, None).unwrap();
        assert!(delta.is_diff);
        assert!(!delta.unchanged);
        assert!(
            delta.text.contains("- - text \"Quantity: 1\""),
            "{}",
            delta.text
        );
        assert!(
            delta.text.contains("+ - text \"Quantity: 2\""),
            "{}",
            delta.text
        );
        // Unrelated lines far from the change are omitted
        assert!(!delta.text.contains("heading \"Shop\""), "{}", delta.text);
        assert!(!delta.text.contains("link \"Help\""), "{}", delta.text);
    }

    #[test]
    fn live_form_state_wins_over_markup() {
        let doc = Document::parse_html(
            r#"<input id="t" value="markup"><input id="c" type="checkbox" checked>
               <input id="p" type="password">
               <select id="s"><option id="a" selected>A</option><option id="b">B</option></select>"#,
        );
        let id = |name: &str| doc.get_element_by_id(name).unwrap();
        let mut live = LiveForms::new();
        live.insert(id("t"), ("typed".to_string(), false));
        live.insert(id("c"), ("on".to_string(), false));
        live.insert(id("p"), ("hunter2".to_string(), false));
        live.insert(id("a"), ("A".to_string(), false));
        live.insert(id("b"), ("B".to_string(), true));
        let mut table = RefTable::default();
        let text = build_snapshot_with_state(
            &doc,
            "page-1",
            &mut table,
            SnapshotOptions::default(),
            None,
            &live,
        )
        .unwrap()
        .text;
        assert!(text.contains(r#"value="typed""#), "{text}");
        assert!(!text.contains("markup"), "{text}");
        assert!(!text.contains("[checked]"), "{text}");
        assert!(text.contains(r#"value="•••""#), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains(r#"value="B" (2 options)"#), "{text}");
    }

    #[test]
    fn interactive_only_drops_text_and_structure() {
        let mut table = RefTable::default();
        let s = snap(
            &mut table,
            SnapshotOptions {
                interactive_only: true,
                ..SnapshotOptions::default()
            },
        );
        assert!(!s.text.contains("heading"), "{}", s.text);
        assert!(!s.text.contains("- text \""), "{}", s.text);
        assert_eq!(s.ref_count, 7, "{}", s.text);
    }

    #[test]
    fn budget_drops_text_before_interactive_elements() {
        let mut table = RefTable::default();
        let s = snap(
            &mut table,
            SnapshotOptions {
                max_tokens: 80,
                interactive_only: false,
                diff: false,
                include_boxes: false,
            },
        );
        assert!(s.truncated, "{}", s.text);
        // Text and structure go first; interactive refs survive
        assert!(!s.text.contains("- text \""), "{}", s.text);
        assert!(!s.text.contains("- heading"), "{}", s.text);
        assert!(s.text.contains("[ref=e1]"), "{}", s.text);
        assert!(s.text.len() <= 80 * 4 + 120, "{}", s.text);
    }

    #[test]
    fn snapshot_traverses_shadow_dom_and_slotted_children() {
        let mut doc = Document::parse_html(
            r#"<!DOCTYPE html><body><user-card id="c"><button slot="action">Follow</button></user-card></body>"#,
        );
        let host = doc.get_element_by_id("c").unwrap();
        let shadow = doc
            .attach_shadow(host, thalora_dom::ShadowRootMode::Open)
            .unwrap();
        let h2 = doc.create_element("h2").unwrap();
        let title = doc.create_text_node("Ada");
        doc.append_child(h2, title).unwrap();
        let slot = doc.create_element("slot").unwrap();
        doc.set_attribute(slot, "name", "action").unwrap();
        doc.append_child(shadow, h2).unwrap();
        doc.append_child(shadow, slot).unwrap();

        let mut table = RefTable::default();
        let snap = build_snapshot(
            &doc,
            "shadow-1",
            &mut table,
            SnapshotOptions::default(),
            None,
        )
        .unwrap();
        assert!(
            snap.text.contains(r#"heading "Ada" [level=2]"#),
            "{}",
            snap.text
        );
        assert!(
            snap.text.contains(r#"button "Follow" [ref=e1]"#),
            "{}",
            snap.text
        );
        assert_eq!(snap.ref_count, 1);
    }

    #[test]
    fn snapshot_with_layout_filters_css_hidden_and_emits_boxes() {
        let doc = Document::parse_html(
            r#"<!DOCTYPE html><html><head><style>
                .secret { display: none; }
                #buy { width: 120px; height: 40px; }
            </style></head><body>
                <button class="secret">Hidden Trap</button>
                <button id="buy">Buy</button>
            </body></html>"#,
        );
        let engine = thalora_render::RenderEngine::new();
        let layout = engine.layout(&doc, &[], thalora_render::MediaContext::default());
        let mut table = RefTable::default();
        table.enter_page("layout-1");
        let snap = build_snapshot_from_root(
            &doc,
            doc.document_element().unwrap(),
            &mut table,
            SnapshotOptions {
                include_boxes: true,
                ..SnapshotOptions::default()
            },
            &LiveForms::new(),
            Some(&layout),
        )
        .unwrap();
        assert!(!snap.text.contains("Hidden Trap"), "{}", snap.text);
        assert!(
            snap.text.contains(r#"button "Buy" [ref=e1] [box="#),
            "{}",
            snap.text
        );
        assert_eq!(snap.ref_count, 1);
    }
}
