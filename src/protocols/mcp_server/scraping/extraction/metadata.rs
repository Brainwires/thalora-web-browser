use serde_json::Value;
use thalora_dom::{Document, NodeId};

fn joined_text(doc: &Document, id: NodeId) -> String {
    doc.descendant_texts(id)
        .map(|texts| texts.collect::<Vec<_>>().join(" ").trim().to_string())
        .unwrap_or_default()
}

fn element_text_or_meta_content(doc: &Document, id: NodeId) -> String {
    if let Some(el) = doc.as_element(id)
        && &**el.local_name() == "meta"
    {
        return el.attr("content").unwrap_or("").to_string();
    }
    joined_text(doc, id)
}

/// Extract article metadata (author, publish date, tags) from HTML content
pub fn extract(html: &str) -> Value {
    let document = Document::parse_html(html);
    let root = document.document();
    let mut metadata = serde_json::json!({
        "title": null,
        "author": null,
        "publish_date": null,
        "tags": [],
        "description": null,
        "canonical_url": null
    });

    // Extract title
    if let Ok(Some(title_element)) = document.query_selector(
        root,
        "title, h1, .title, .article-title, [property='og:title'], [name='twitter:title']",
    ) {
        let title = element_text_or_meta_content(&document, title_element);
        if !title.is_empty() {
            metadata["title"] = Value::String(title);
        }
    }

    // Extract author
    let author_selectors = [
        "[name='author']",
        "[property='article:author']",
        "[rel='author']",
        ".author",
        ".byline",
        ".article-author",
        ".post-author",
    ];

    for selector_str in &author_selectors {
        if let Ok(Some(author_element)) = document.query_selector(root, selector_str) {
            let author = element_text_or_meta_content(&document, author_element);
            if !author.is_empty() {
                metadata["author"] = Value::String(author);
                break;
            }
        }
    }

    // Extract publish date
    let date_selectors = [
        "[property='article:published_time']",
        "[name='publish_date']",
        "[name='date']",
        "time[datetime]",
        ".publish-date",
        ".date",
        ".article-date",
        ".post-date",
    ];

    for selector_str in &date_selectors {
        if let Ok(Some(date_element)) = document.query_selector(root, selector_str) {
            let date = if let Some(datetime) = document
                .as_element(date_element)
                .and_then(|el| el.attr("datetime"))
            {
                datetime.to_string()
            } else if let Some(content) = document
                .as_element(date_element)
                .and_then(|el| el.attr("content"))
            {
                content.to_string()
            } else {
                joined_text(&document, date_element)
            };
            if !date.is_empty() {
                metadata["publish_date"] = Value::String(date);
                break;
            }
        }
    }

    // Extract tags/keywords
    let tag_selectors = [
        "[name='keywords']",
        "[property='article:tag']",
        ".tags a",
        ".tag",
        ".article-tags a",
        ".post-tags a",
    ];

    let mut tags = Vec::new();
    for selector_str in &tag_selectors {
        if let Ok(tag_elements) = document.query_selector_all(root, selector_str) {
            for tag_element in tag_elements {
                let tag = element_text_or_meta_content(&document, tag_element);

                if !tag.is_empty() {
                    // Split comma-separated keywords
                    if tag.contains(',') {
                        for t in tag.split(',') {
                            let clean_tag = t.trim().to_string();
                            if !clean_tag.is_empty() && !tags.contains(&clean_tag) {
                                tags.push(clean_tag);
                            }
                        }
                    } else if !tags.contains(&tag) {
                        tags.push(tag);
                    }
                }
            }
        }
    }

    if !tags.is_empty() {
        metadata["tags"] = Value::Array(tags.into_iter().map(Value::String).collect());
    }

    // Extract description
    let desc_selectors = [
        "[name='description']",
        "[property='og:description']",
        "[name='twitter:description']",
        ".description",
        ".summary",
    ];

    for selector_str in &desc_selectors {
        if let Ok(Some(desc_element)) = document.query_selector(root, selector_str) {
            let description = element_text_or_meta_content(&document, desc_element);
            if !description.is_empty() {
                metadata["description"] = Value::String(description);
                break;
            }
        }
    }

    // Extract canonical URL
    if let Ok(Some(canonical_element)) = document.query_selector(root, "[rel='canonical']")
        && let Some(href) = document
            .as_element(canonical_element)
            .and_then(|el| el.attr("href"))
    {
        metadata["canonical_url"] = Value::String(href.to_string());
    }

    metadata
}
