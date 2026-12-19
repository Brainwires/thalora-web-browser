// Article metadata extraction (title, author, date)

use anyhow::Result;
use serde::{Deserialize, Serialize};
use thalora_dom::Document;

/// Metadata extracted from the content
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContentMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub publication_date: Option<String>,
    pub word_count: u32,
    pub reading_time_minutes: u32,
    pub main_image: Option<String>,
    pub tags: Vec<String>,
    pub description: Option<String>,
}

/// Extract metadata from the HTML document
pub(super) fn extract_metadata(document: &Document, base_url: &str) -> Result<ContentMetadata> {
    Ok(ContentMetadata {
        title: extract_title(document),
        author: extract_author(document),
        publication_date: extract_publication_date(document),
        main_image: extract_main_image(document, base_url),
        description: extract_description(document),
        tags: extract_tags(document),
        ..Default::default()
    })
}

/// Extract title from various sources
pub(super) fn extract_title(document: &Document) -> Option<String> {
    let root = document.document();

    // Try h1 first
    if let Some(h1) = document.query_selector(root, "h1").ok().flatten() {
        let title = super::text_extraction::get_text_content(document, h1);
        if !title.is_empty() && title.len() > 10 && title.len() < 200 {
            return Some(title);
        }
    }

    // Try title tag
    if let Some(title_elem) = document.query_selector(root, "title").ok().flatten() {
        let title = super::text_extraction::get_text_content(document, title_elem);
        if !title.is_empty() {
            return Some(title);
        }
    }

    // Try Open Graph title
    if let Some(og_title) = document
        .query_selector(root, r#"meta[property="og:title"]"#)
        .ok()
        .flatten()
        && let Some(content) = document
            .as_element(og_title)
            .and_then(|e| e.attr("content"))
    {
        return Some(content.to_string());
    }

    None
}

/// Extract author information
pub(super) fn extract_author(document: &Document) -> Option<String> {
    let root = document.document();
    // Try various author selectors
    let author_selectors = [
        r#"meta[name="author"]"#,
        r#"meta[property="article:author"]"#,
        r#".author"#,
        r#".byline"#,
        r#"[rel="author"]"#,
    ];

    for selector_str in &author_selectors {
        if let Some(element) = document.query_selector(root, selector_str).ok().flatten() {
            if let Some(content) = document.as_element(element).and_then(|e| e.attr("content")) {
                return Some(content.to_string());
            } else {
                let text = super::text_extraction::get_text_content(document, element);
                if !text.is_empty() && text.len() < 100 {
                    return Some(text);
                }
            }
        }
    }

    None
}

/// Extract publication date
pub(super) fn extract_publication_date(document: &Document) -> Option<String> {
    let root = document.document();
    let date_selectors = [
        r#"meta[property="article:published_time"]"#,
        r#"meta[name="publishdate"]"#,
        r#"time[datetime]"#,
        r#".date"#,
        r#".published"#,
    ];

    for selector_str in &date_selectors {
        if let Some(element) = document.query_selector(root, selector_str).ok().flatten()
            && let Some(el_data) = document.as_element(element)
        {
            if let Some(datetime) = el_data.attr("datetime") {
                return Some(datetime.to_string());
            } else if let Some(content) = el_data.attr("content") {
                return Some(content.to_string());
            }
        }
    }

    None
}

/// Extract main image
pub(super) fn extract_main_image(document: &Document, base_url: &str) -> Option<String> {
    let root = document.document();

    // Try Open Graph image first
    if let Some(og_image) = document
        .query_selector(root, r#"meta[property="og:image"]"#)
        .ok()
        .flatten()
        && let Some(content) = document
            .as_element(og_image)
            .and_then(|e| e.attr("content"))
        && let Ok(url) = super::resolve_url(content, base_url)
    {
        return Some(url);
    }

    // Try first significant image in content
    if let Ok(imgs) = document.query_selector_all(root, "img") {
        for img in imgs {
            if let Some(el_data) = document.as_element(img)
                && let Some(src) = el_data.attr("src")
                && let Ok(url) = super::resolve_url(src, base_url)
            {
                // Basic size filtering to avoid icons
                match el_data.attr("width").and_then(|w| w.parse::<u32>().ok()) {
                    Some(w) if w >= 200 => return Some(url),
                    Some(_) => {}
                    None => return Some(url),
                }
            }
        }
    }

    None
}

/// Extract description/summary
pub(super) fn extract_description(document: &Document) -> Option<String> {
    let root = document.document();

    // Try meta description
    if let Some(desc) = document
        .query_selector(root, r#"meta[name="description"]"#)
        .ok()
        .flatten()
        && let Some(content) = document.as_element(desc).and_then(|e| e.attr("content"))
    {
        return Some(content.to_string());
    }

    // Try Open Graph description
    if let Some(og_desc) = document
        .query_selector(root, r#"meta[property="og:description"]"#)
        .ok()
        .flatten()
        && let Some(content) = document.as_element(og_desc).and_then(|e| e.attr("content"))
    {
        return Some(content.to_string());
    }

    None
}

/// Extract tags/keywords
pub(super) fn extract_tags(document: &Document) -> Vec<String> {
    let root = document.document();
    let mut tags = Vec::new();

    // Try meta keywords
    if let Some(keywords) = document
        .query_selector(root, r#"meta[name="keywords"]"#)
        .ok()
        .flatten()
        && let Some(content) = document
            .as_element(keywords)
            .and_then(|e| e.attr("content"))
    {
        tags.extend(content.split(',').map(|s| s.trim().to_string()));
    }

    // Try article tags
    if let Ok(tag_elems) = document.query_selector_all(root, r#"meta[property="article:tag"]"#) {
        for tag_elem in tag_elems {
            if let Some(content) = document
                .as_element(tag_elem)
                .and_then(|e| e.attr("content"))
            {
                tags.push(content.to_string());
            }
        }
    }

    tags
}
