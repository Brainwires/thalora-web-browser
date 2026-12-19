//! Child `<iframe>` document tracking, HTML `sandbox` flag parsing, and
//! frame-scoped element ref syntax (`f1:e4`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thalora_dom::{Document, NodeId};

use super::snapshot::{RefTable, Snapshot, SnapshotOptions, build_snapshot};

/// Parsed HTML `<iframe sandbox="...">` permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSandboxFlags {
    /// True when the `sandbox` attribute is absent (normal unrestricted iframe).
    pub unsandboxed: bool,
    pub allow_scripts: bool,
    pub allow_same_origin: bool,
    pub allow_forms: bool,
    pub allow_popups: bool,
    pub allow_top_navigation: bool,
    pub allow_modals: bool,
}

impl FrameSandboxFlags {
    /// No `sandbox` attribute present — standard iframe permissions.
    pub const fn unsandboxed() -> Self {
        Self {
            unsandboxed: true,
            allow_scripts: true,
            allow_same_origin: true,
            allow_forms: true,
            allow_popups: true,
            allow_top_navigation: true,
            allow_modals: true,
        }
    }

    /// Parses an HTML `sandbox` attribute value (present with empty value means
    /// all restrictions enforced).
    pub fn parse(attr: Option<&str>) -> Self {
        let Some(raw) = attr else {
            return Self::unsandboxed();
        };
        let mut flags = Self {
            unsandboxed: false,
            allow_scripts: false,
            allow_same_origin: false,
            allow_forms: false,
            allow_popups: false,
            allow_top_navigation: false,
            allow_modals: false,
        };
        for tok in raw.split_whitespace() {
            match tok.to_ascii_lowercase().as_str() {
                "allow-scripts" => flags.allow_scripts = true,
                "allow-same-origin" => flags.allow_same_origin = true,
                "allow-forms" => flags.allow_forms = true,
                "allow-popups" => flags.allow_popups = true,
                "allow-top-navigation" | "allow-top-navigation-by-user-activation" => {
                    flags.allow_top_navigation = true;
                }
                "allow-modals" => flags.allow_modals = true,
                _ => {}
            }
        }
        flags
    }
}

/// One nested `<iframe>` child document.
#[derive(Debug)]
pub struct ChildFrame {
    pub frame_id: String,
    pub owner_node: NodeId,
    pub name: Option<String>,
    pub title: Option<String>,
    pub src: Option<String>,
    pub sandbox: FrameSandboxFlags,
    pub document: Document,
    pub version_key: String,
    pub refs: RefTable,
}

/// Parses a possibly frame-scoped ref (`"f1:e4"` -> `(Some("f1"), "e4")`,
/// `"e4"` -> `(None, "e4")`).
pub fn parse_scoped_ref(r: &str) -> (Option<&str>, &str) {
    if let Some((frame, inner)) = r.split_once(':')
        && frame.starts_with('f')
        && frame[1..].chars().all(|c| c.is_ascii_digit())
        && !frame[1..].is_empty()
    {
        return (Some(frame), inner);
    }
    (None, r)
}

/// Collection of child `<iframe>` documents owned by a top-level page.
#[derive(Debug, Default)]
pub struct FrameTree {
    frames: Vec<ChildFrame>,
    by_id: HashMap<String, usize>,
}

impl FrameTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.by_id.clear();
    }

    /// Scans `parent_doc` for `<iframe>` elements, initializing `srcdoc`
    /// frames immediately and recording external `src` frames ready for fetch.
    pub fn discover_from_document(&mut self, parent_doc: &Document, base_url: Option<&str>) {
        self.clear();
        let Ok(iframes) = parent_doc.query_selector_all(parent_doc.document(), "iframe") else {
            return;
        };
        let base = base_url.and_then(|u| url::Url::parse(u).ok());
        for (idx, node) in iframes.into_iter().enumerate() {
            let Some(el) = parent_doc.as_element(node) else {
                continue;
            };
            let frame_id = format!("f{}", idx + 1);
            let name = el.attr("name").map(str::to_string);
            let title = el.attr("title").map(str::to_string);
            let sandbox = FrameSandboxFlags::parse(el.attr("sandbox"));
            let src = el.attr("src").map(|raw| {
                base.as_ref()
                    .and_then(|b| b.join(raw).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| raw.to_string())
            });
            let document = match el.attr("srcdoc") {
                Some(html) => Document::parse_html(html),
                None => Document::parse_html("<!DOCTYPE html><html><body></body></html>"),
            };
            let version_key = format!("{frame_id}:{}", src.as_deref().unwrap_or("about:srcdoc"));
            let pos = self.frames.len();
            self.by_id.insert(frame_id.clone(), pos);
            self.frames.push(ChildFrame {
                frame_id,
                owner_node: node,
                name,
                title,
                src,
                sandbox,
                document,
                version_key,
                refs: RefTable::default(),
            });
        }
    }

    /// Populates the parsed HTML document for frame `frame_id`.
    pub fn set_frame_html(&mut self, frame_id: &str, url: &str, html: &str) -> bool {
        let Some(&idx) = self.by_id.get(frame_id) else {
            return false;
        };
        let frame = &mut self.frames[idx];
        frame.document = Document::parse_html(html);
        frame.src = Some(url.to_string());
        frame.version_key = format!("{frame_id}:{url}");
        frame.refs = RefTable::default();
        true
    }

    pub fn frames(&self) -> &[ChildFrame] {
        &self.frames
    }

    pub fn get(&self, frame_id: &str) -> Option<&ChildFrame> {
        self.by_id.get(frame_id).map(|&i| &self.frames[i])
    }

    pub fn get_mut(&mut self, frame_id: &str) -> Option<&mut ChildFrame> {
        self.by_id.get(frame_id).map(|&i| &mut self.frames[i])
    }

    /// Resolves a frame-scoped ref (`f1:e2`) to `(frame_id, css_selector)`.
    pub fn resolve_scoped_ref(&self, scoped_ref: &str) -> Result<Option<(String, String)>, String> {
        let (Some(frame_id), local_ref) = parse_scoped_ref(scoped_ref) else {
            return Ok(None);
        };
        let frame = self
            .get(frame_id)
            .ok_or_else(|| format!("stale_ref: unknown frame '{frame_id}' in '{scoped_ref}'"))?;
        let selector = frame
            .refs
            .resolve(&frame.version_key, local_ref, &frame.document)?;
        Ok(Some((frame_id.to_string(), selector)))
    }

    /// Renders compact indented snapshots of all non-empty child frames with
    /// frame-scoped refs (`[ref=f1:e1]`), ready to append to a page snapshot.
    pub fn render_snapshots(&mut self, options: SnapshotOptions) -> (String, usize) {
        let mut out = String::new();
        let mut total_refs = 0usize;
        let frame_opts = SnapshotOptions {
            max_tokens: (options.max_tokens / 4).max(200),
            interactive_only: options.interactive_only,
            diff: false,
            include_boxes: false,
        };
        for frame in &mut self.frames {
            let Ok(Snapshot {
                text, ref_count, ..
            }) = build_snapshot(
                &frame.document,
                &frame.version_key,
                &mut frame.refs,
                frame_opts,
                None,
            )
            else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            let label = frame
                .title
                .as_deref()
                .or(frame.name.as_deref())
                .or(frame.src.as_deref())
                .unwrap_or("srcdoc");
            out.push_str(&format!(
                "\n- iframe \"{label}\" [frame={}]",
                frame.frame_id
            ));
            if !frame.sandbox.unsandboxed {
                out.push_str(" [sandboxed]");
            }
            out.push('\n');
            for line in text.lines() {
                // Prefix `[ref=eN]` -> `[ref=f1:eN]`
                let rewritten = line.replace("[ref=e", &format!("[ref={}:e", frame.frame_id));
                out.push_str("  ");
                out.push_str(&rewritten);
                out.push('\n');
            }
            total_refs += ref_count;
        }
        (out, total_refs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sandbox_flags_accurately() {
        let unrestricted = FrameSandboxFlags::parse(None);
        assert!(unrestricted.unsandboxed && unrestricted.allow_scripts);

        let strict = FrameSandboxFlags::parse(Some(""));
        assert!(!strict.unsandboxed);
        assert!(!strict.allow_scripts);
        assert!(!strict.allow_forms);

        let partial = FrameSandboxFlags::parse(Some("allow-scripts allow-forms"));
        assert!(!partial.unsandboxed);
        assert!(partial.allow_scripts);
        assert!(partial.allow_forms);
        assert!(!partial.allow_same_origin);
    }

    #[test]
    fn srcdoc_iframe_snapshots_and_resolves_scoped_refs() {
        let parent = Document::parse_html(
            r#"<!DOCTYPE html><body>
                <iframe title="Checkout" sandbox="allow-forms"
                    srcdoc="<form><button id='pay'>Pay Now</button></form>">
                </iframe>
            </body>"#,
        );
        let mut tree = FrameTree::new();
        tree.discover_from_document(&parent, Some("https://shop.example/"));
        assert_eq!(tree.frames().len(), 1);
        assert!(!tree.frames()[0].sandbox.allow_scripts);
        assert!(tree.frames()[0].sandbox.allow_forms);

        let (text, refs) = tree.render_snapshots(SnapshotOptions::default());
        assert_eq!(refs, 1);
        assert!(
            text.contains(r#"- iframe "Checkout" [frame=f1] [sandboxed]"#),
            "{text}"
        );
        assert!(text.contains(r#"button "Pay Now" [ref=f1:e1]"#), "{text}");

        let resolved = tree.resolve_scoped_ref("f1:e1").unwrap().unwrap();
        assert_eq!(resolved.0, "f1");
        assert!(resolved.1.contains("button"), "{}", resolved.1);
    }
}
