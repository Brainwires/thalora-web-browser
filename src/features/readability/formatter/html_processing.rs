// HTML parsing, DOM traversal, tag handling

use anyhow::Result;
use thalora_dom::{Document, NodeData, NodeId, Selector};

/// Convert HTML to structured JSON
pub(super) fn to_structured(document: &Document, base_url: &str) -> Result<String> {
    let mut sections = Vec::new();
    let root = document.document();

    if let Ok(selector) = Selector::parse("h1, h2, h3, h4, h5, h6, p, blockquote, img")
        && let Ok(elements) = document.select_all(root, &selector)
    {
        for element in elements {
            let Some(el_data) = document.as_element(element) else {
                continue;
            };
            let tag_name = &**el_data.local_name();
            match tag_name {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag_name
                        .chars()
                        .nth(1)
                        .and_then(|c| c.to_digit(10))
                        .unwrap_or(1) as u8;
                    sections.push(serde_json::json!({
                        "type": "heading",
                        "level": level,
                        "content": super::text_extraction::get_text_content(document, element)
                    }));
                }
                "p" => {
                    let content = super::text_extraction::get_text_content(document, element);
                    if !content.trim().is_empty() {
                        sections.push(serde_json::json!({
                            "type": "paragraph",
                            "content": content
                        }));
                    }
                }
                "blockquote" => {
                    sections.push(serde_json::json!({
                        "type": "quote",
                        "content": super::text_extraction::get_text_content(document, element)
                    }));
                }
                "img" => {
                    if let Some(src) = el_data.attr("src")
                        && let Ok(resolved_url) = super::resolve_url(src, base_url)
                    {
                        sections.push(serde_json::json!({
                            "type": "image",
                            "src": resolved_url,
                            "alt": el_data.attr("alt").unwrap_or(""),
                            "title": el_data.attr("title").unwrap_or("")
                        }));
                    }
                }
                _ => {}
            }
        }
    }

    let structured = serde_json::json!({
        "sections": sections
    });

    serde_json::to_string_pretty(&structured)
        .map_err(|e| anyhow::anyhow!("Failed to serialize structured content: {}", e))
}

/// Recursively process element tree to maintain proper document structure
pub(super) fn process_element_tree(
    document: &Document,
    element: NodeId,
    output: &mut String,
    base_url: &str,
) -> Result<()> {
    let Some(el_data) = document.as_element(element) else {
        return Ok(());
    };
    let tag_name = &**el_data.local_name();

    match tag_name {
        "h1" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("# {}\n\n", content));
            }
        }
        "h2" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("## {}\n\n", content));
            }
        }
        "h3" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("### {}\n\n", content));
            }
        }
        "h4" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("#### {}\n\n", content));
            }
        }
        "h5" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("##### {}\n\n", content));
            }
        }
        "h6" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("###### {}\n\n", content));
            }
        }
        "p" => {
            let content = process_paragraph(document, element, base_url)?;
            if !content.trim().is_empty() {
                output.push_str(&format!("{}\n\n", content));
            }
        }
        "blockquote" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("> {}\n\n", content));
            }
        }
        "pre" => {
            let content = super::text_extraction::get_text_content(document, element);
            if !content.trim().is_empty() {
                output.push_str(&format!("```\n{}\n```\n\n", content));
            }
        }
        "img" => {
            if let Some(img_md) = format_image(document, element, base_url)? {
                output.push_str(&format!("{}\n\n", img_md));
            }
        }
        "ul" => {
            if let Ok(children) = document.element_children(element) {
                for child_element in children {
                    if document
                        .as_element(child_element)
                        .is_some_and(|e| &**e.local_name() == "li")
                    {
                        let content = process_paragraph(document, child_element, base_url)?;
                        if !content.trim().is_empty() {
                            output.push_str(&format!("- {}\n", content));
                        }
                    }
                }
            }
            output.push('\n');
        }
        "ol" => {
            let mut counter = 1;
            if let Ok(children) = document.element_children(element) {
                for child_element in children {
                    if document
                        .as_element(child_element)
                        .is_some_and(|e| &**e.local_name() == "li")
                    {
                        let content = process_paragraph(document, child_element, base_url)?;
                        if !content.trim().is_empty() {
                            output.push_str(&format!("{}. {}\n", counter, content));
                            counter += 1;
                        }
                    }
                }
            }
            output.push('\n');
        }
        // For container elements, process children
        "div" | "section" | "article" | "main" | "aside" | "nav" | "header" | "footer" | "body"
        | "html" => {
            if let Ok(children) = document.element_children(element) {
                for child_element in children {
                    process_element_tree(document, child_element, output, base_url)?;
                }
            }
        }
        // Skip other elements but don't process their children
        _ => {}
    }

    Ok(())
}

/// Process a paragraph element, handling inline formatting
fn process_paragraph(document: &Document, element: NodeId, base_url: &str) -> Result<String> {
    let mut content = String::new();

    // Recursively process all child nodes to handle nested formatting
    process_inline_content(document, element, &mut content, base_url)?;

    // Clean up whitespace and return
    Ok(content.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Process inline content recursively to handle nested formatting properly
fn process_inline_content(
    document: &Document,
    element: NodeId,
    output: &mut String,
    base_url: &str,
) -> Result<()> {
    if let Ok(children) = document.children(element) {
        for node in children {
            if let Ok(data) = document.data(node) {
                match data {
                    NodeData::Element(child_el) => match &**child_el.local_name() {
                        "strong" | "b" => {
                            output.push_str("**");
                            process_inline_content(document, node, output, base_url)?;
                            output.push_str("**");
                        }
                        "em" | "i" => {
                            output.push('*');
                            process_inline_content(document, node, output, base_url)?;
                            output.push('*');
                        }
                        "code" => {
                            output.push('`');
                            output.push_str(&super::text_extraction::get_text_content(
                                document, node,
                            ));
                            output.push('`');
                        }
                        "a" => {
                            let text = super::text_extraction::get_text_content(document, node);
                            if let Some(href) = child_el.attr("href")
                                && let Ok(url) = super::resolve_url(href, base_url)
                            {
                                output.push_str(&format!("[{}]({})", text, url));
                            } else {
                                output.push_str(&text);
                            }
                        }
                        "br" => {
                            output.push(' ');
                        }
                        "span" | "div" => {
                            // Process content of span/div elements inline
                            process_inline_content(document, node, output, base_url)?;
                        }
                        _ => {
                            // For other inline elements, just include the text content
                            output.push_str(&super::text_extraction::get_text_content(
                                document, node,
                            ));
                        }
                    },
                    NodeData::Text(text) => {
                        output.push_str(text);
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

/// Format an image element for markdown
fn format_image(document: &Document, element: NodeId, base_url: &str) -> Result<Option<String>> {
    let Some(el_data) = document.as_element(element) else {
        return Ok(None);
    };
    if let Some(src) = el_data.attr("src")
        && let Ok(resolved_url) = super::resolve_url(src, base_url)
    {
        let alt = el_data.attr("alt").unwrap_or("");
        let title = el_data.attr("title").unwrap_or("");

        let markdown = if !title.is_empty() {
            format!("![{}]({} \"{}\")", alt, resolved_url, title)
        } else {
            format!("![{}]({})", alt, resolved_url)
        };

        Ok(Some(markdown))
    } else {
        Ok(None)
    }
}
