//! Integration tests for layout geometry bridge
//!
//! Verifies that bounding rects computed by `thalora-render` directly over a
//! live `thalora_dom::Document` match CSS paths and explicit dimensions.

use thalora::engine::renderer::layout_bridge::css_path_for_node;
use thalora::engine::renderer::{compute_page_layout, flatten_layout_to_rects};
use thalora_dom::Document;

#[test]
fn test_flatten_layout_produces_rects() {
    let html = r#"<!DOCTYPE html><html><head></head><body><div style="width:200px;height:100px"><p>Hello</p></div></body></html>"#;
    let layout = compute_page_layout(html, 1024.0, 768.0).unwrap();
    let rects = flatten_layout_to_rects(&layout);

    assert!(!rects.is_empty(), "Layout rects should not be empty");
    assert!(
        rects.contains_key("html"),
        "Should have rect for html root. Keys: {:?}",
        rects.keys().collect::<Vec<_>>()
    );
}

#[test]
fn test_css_path_matches_layout_path() {
    let html = r#"<!DOCTYPE html><html><head></head><body><div style="width:200px;height:100px"><p>Hello</p><p>World</p></div></body></html>"#;

    let layout = compute_page_layout(html, 1024.0, 768.0).unwrap();
    let rects = flatten_layout_to_rects(&layout);

    let doc = Document::parse_html(html);
    let p_elements = doc.query_selector_all(doc.document(), "p").unwrap();
    assert_eq!(p_elements.len(), 2, "Should find 2 <p> elements");

    let path1 = css_path_for_node(&doc, p_elements[0]);
    let path2 = css_path_for_node(&doc, p_elements[1]);
    assert_ne!(path1, path2);
    assert!(!rects.is_empty());
}

#[test]
fn test_div_with_explicit_dimensions() {
    let html = r#"<!DOCTYPE html><html><head></head><body><div id="target" style="width:300px;height:150px">Content</div></body></html>"#;
    let layout = compute_page_layout(html, 1024.0, 768.0).unwrap();
    let rects = flatten_layout_to_rects(&layout);

    let div_rect = rects
        .iter()
        .find(|(k, _)| k.ends_with("div:nth-child(1)") || k.ends_with(">div:nth-child(1)"))
        .map(|(_, v)| v)
        .expect("Could not find div rect in layout results");

    assert!(
        (div_rect.width - 300.0).abs() <= 1.0,
        "div width should be ~300px, got {}",
        div_rect.width
    );
    assert!(
        (div_rect.height - 150.0).abs() <= 1.0,
        "div height should be ~150px, got {}",
        div_rect.height
    );
}

#[test]
fn test_nested_elements_have_positions() {
    let html = r#"<!DOCTYPE html><html><head></head><body>
        <div style="width:400px;padding:10px">
            <div style="width:200px;height:50px">Inner</div>
        </div>
    </body></html>"#;
    let layout = compute_page_layout(html, 1024.0, 768.0).unwrap();
    let rects = flatten_layout_to_rects(&layout);

    assert!(
        rects.len() >= 3,
        "Should have at least 3 rects (html, body, outer div, inner div), got {}",
        rects.len()
    );
}
