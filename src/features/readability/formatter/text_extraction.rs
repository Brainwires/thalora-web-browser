// Text extraction, whitespace normalization

use anyhow::Result;
use thalora_dom::{Document, NodeData, NodeId};

/// Convert HTML to plain text
pub(super) fn to_text(document: &Document) -> Result<String> {
    let mut text = String::new();
    let root = document.document();

    if let Ok(elements) = document.query_selector_all(root, "h1, h2, h3, h4, h5, h6, p, blockquote")
    {
        for element in elements {
            let content = get_text_content(document, element);
            if !content.trim().is_empty() {
                text.push_str(&format!("{}\n\n", content));
            }
        }
    }

    Ok(text.trim().to_string())
}

/// Get clean text content from an element, preserving word boundaries
pub(super) fn get_text_content(document: &Document, element: NodeId) -> String {
    get_text_with_spacing(document, element)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Get text content while preserving proper spacing around inline elements
pub(super) fn get_text_with_spacing(document: &Document, element: NodeId) -> String {
    let mut result = String::new();

    if let Ok(children) = document.children(element) {
        for node in children {
            if let Ok(data) = document.data(node) {
                match data {
                    NodeData::Element(child_el) => {
                        // For inline elements that might break words, ensure spacing
                        match &**child_el.local_name() {
                            "a" | "span" | "em" | "strong" | "i" | "b" | "code" => {
                                // Add space before if needed
                                if !result.is_empty() && !result.ends_with(' ') {
                                    result.push(' ');
                                }
                                result.push_str(&get_text_with_spacing(document, node));
                                // Add space after if needed
                                if !result.ends_with(' ') {
                                    result.push(' ');
                                }
                            }
                            _ => {
                                result.push_str(&get_text_with_spacing(document, node));
                            }
                        }
                    }
                    NodeData::Text(text) => {
                        result.push_str(text);
                    }
                    _ => {}
                }
            }
        }
    }

    result
}

/// Normalize whitespace in text
pub(super) fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove excessive newlines from text
pub(super) fn remove_extra_newlines(text: &str) -> String {
    text.lines()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\n\n\n", "\n\n")
        .trim()
        .to_string()
}
