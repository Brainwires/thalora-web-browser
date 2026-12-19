//! DOM `Range` and `TreeWalker` primitives over [`Document`].

use crate::node::NodeData;
use crate::{Document, DomError, DomResult, NodeId};

/// A DOM range spanning from `(start_container, start_offset)` to
/// `(end_container, end_offset)` in a [`Document`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomRange {
    /// Start boundary node.
    pub start_container: NodeId,
    /// Character offset (for text/comment) or child index (for elements/documents).
    pub start_offset: usize,
    /// End boundary node.
    pub end_container: NodeId,
    /// Character offset (for text/comment) or child index (for elements/documents).
    pub end_offset: usize,
}

impl DomRange {
    /// Creates a collapsed range at the beginning of `node`.
    pub fn collapsed_at(node: NodeId, offset: usize) -> Self {
        Self {
            start_container: node,
            start_offset: offset,
            end_container: node,
            end_offset: offset,
        }
    }

    /// Creates a range spanning `start`..`end`.
    pub fn new(
        start_container: NodeId,
        start_offset: usize,
        end_container: NodeId,
        end_offset: usize,
    ) -> Self {
        Self {
            start_container,
            start_offset,
            end_container,
            end_offset,
        }
    }

    /// Whether the start and end boundary points are identical.
    pub fn is_collapsed(&self) -> bool {
        self.start_container == self.end_container && self.start_offset == self.end_offset
    }

    /// Deepest inclusive ancestor common to both boundary containers.
    pub fn common_ancestor(&self, doc: &Document) -> DomResult<Option<NodeId>> {
        let mut ancestors = vec![self.start_container];
        ancestors.extend(doc.ancestors(self.start_container)?);
        if ancestors.contains(&self.end_container) {
            return Ok(Some(self.end_container));
        }
        for anc in doc.ancestors(self.end_container)? {
            if ancestors.contains(&anc) {
                return Ok(Some(anc));
            }
        }
        Ok(None)
    }

    /// Extracts the plain text covered by this range in tree order.
    pub fn extract_text(&self, doc: &Document) -> DomResult<String> {
        if self.is_collapsed() {
            return Ok(String::new());
        }
        if self.start_container == self.end_container {
            if let NodeData::Text(text) = doc.data(self.start_container)? {
                let chars: Vec<char> = text.chars().collect();
                let start = self.start_offset.min(chars.len());
                let end = self.end_offset.min(chars.len());
                if start >= end {
                    return Ok(String::new());
                }
                return Ok(chars[start..end].iter().collect());
            }
            let children: Vec<NodeId> = doc.children(self.start_container)?.collect();
            let start = self.start_offset.min(children.len());
            let end = self.end_offset.min(children.len());
            let mut out = String::new();
            for &child in &children[start..end] {
                if let Some(t) = doc.text_content(child)? {
                    out.push_str(&t);
                }
            }
            return Ok(out);
        }

        let Some(root) = self.common_ancestor(doc)? else {
            return Err(DomError::NotFound);
        };

        let mut out = String::new();
        let mut in_range = false;
        let nodes: Vec<NodeId> = std::iter::once(root)
            .chain(doc.descendants(root)?)
            .collect();

        for node in nodes {
            if node == self.start_container {
                in_range = true;
                if let NodeData::Text(text) = doc.data(node)? {
                    let chars: Vec<char> = text.chars().collect();
                    let start = self.start_offset.min(chars.len());
                    out.extend(&chars[start..]);
                }
                continue;
            }
            if node == self.end_container {
                if let NodeData::Text(text) = doc.data(node)? {
                    let chars: Vec<char> = text.chars().collect();
                    let end = self.end_offset.min(chars.len());
                    out.extend(&chars[..end]);
                }
                break;
            }
            if in_range && let NodeData::Text(text) = doc.data(node)? {
                out.push_str(text);
            }
        }
        Ok(out)
    }
}
