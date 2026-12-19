use thalora_dom::{DirtyFlags, Document, DomError, DomRange, ElementState, ShadowRootMode};

#[test]
fn shadow_dom_slots_and_composed_children() {
    let mut doc = Document::parse_html(
        r#"<div id="host"><span slot="title">Hello</span><em>Body</em></div>"#,
    );
    let host = doc.get_element_by_id("host").unwrap();
    let sr = doc.attach_shadow(host, ShadowRootMode::Open).unwrap();

    // Attaching a second shadow root fails with NotSupported
    assert_eq!(
        doc.attach_shadow(host, ShadowRootMode::Open),
        Err(DomError::NotSupported)
    );
    assert_eq!(doc.shadow_root(host).unwrap(), Some(sr));
    assert_eq!(doc.shadow_mode(sr).unwrap(), Some(ShadowRootMode::Open));
    assert_eq!(doc.shadow_host(sr).unwrap(), Some(host));
    assert!(doc.is_shadow_root(sr));
    assert!(doc.is_shadow_including_connected(sr).unwrap());

    // Build shadow tree: <header><slot name="title"></slot></header><slot></slot><slot name="empty">fallback</slot>
    let header = doc.create_element("header").unwrap();
    let title_slot = doc.create_element("slot").unwrap();
    doc.set_attribute(title_slot, "name", "title").unwrap();
    doc.append_child(header, title_slot).unwrap();
    doc.append_child(sr, header).unwrap();

    let default_slot = doc.create_element("slot").unwrap();
    doc.append_child(sr, default_slot).unwrap();

    let fallback_slot = doc.create_element("slot").unwrap();
    doc.set_attribute(fallback_slot, "name", "empty").unwrap();
    let fallback_text = doc.create_text_node("fallback");
    doc.append_child(fallback_slot, fallback_text).unwrap();
    doc.append_child(sr, fallback_slot).unwrap();

    // Composed children of host are the shadow root's children
    let host_composed = doc.composed_children(host).unwrap();
    assert_eq!(host_composed, vec![header, default_slot, fallback_slot]);

    // Named slot gets <span slot="title">
    let assigned_title = doc.assigned_slot_nodes(title_slot).unwrap();
    assert_eq!(assigned_title.len(), 1);
    assert_eq!(
        doc.text_content(assigned_title[0]).unwrap().as_deref(),
        Some("Hello")
    );

    // Default slot gets <em>Body</em>
    let assigned_default = doc.composed_children(default_slot).unwrap();
    assert_eq!(assigned_default.len(), 1);
    assert_eq!(
        doc.text_content(assigned_default[0]).unwrap().as_deref(),
        Some("Body")
    );

    // Unmatched slot falls back to its own children
    let fallback_composed = doc.composed_children(fallback_slot).unwrap();
    assert_eq!(fallback_composed, vec![fallback_text]);

    // Shadow tree element is shadow-including connected
    assert!(doc.is_shadow_including_connected(header).unwrap());
}

#[test]
fn live_element_state_matches_dynamic_pseudo_classes() {
    let mut doc = Document::parse_html(
        r#"<!DOCTYPE html><div id="wrap"><input id="cb" type="checkbox"><button id="btn">Go</button></div>"#,
    );
    let wrap = doc.get_element_by_id("wrap").unwrap();
    let cb = doc.get_element_by_id("cb").unwrap();
    let btn = doc.get_element_by_id("btn").unwrap();

    assert!(!doc.matches(btn, ":hover").unwrap());
    assert!(!doc.matches(wrap, ":focus-within").unwrap());

    // Hover + Focus on button propagates :focus-within to #wrap
    doc.set_element_state(btn, ElementState::HOVER.union(ElementState::FOCUS))
        .unwrap();
    assert!(doc.matches(btn, ":hover").unwrap());
    assert!(doc.matches(btn, ":focus").unwrap());
    assert!(doc.matches(wrap, ":focus-within").unwrap());

    // Live checked override beats missing `checked` content attribute
    assert!(!doc.matches(cb, ":checked").unwrap());
    doc.set_element_state(
        cb,
        ElementState::CHECKED.union(ElementState::CHECKED_OVERRIDDEN),
    )
    .unwrap();
    assert!(doc.matches(cb, ":checked").unwrap());

    // Clearing focus clears :focus-within on ancestor
    doc.set_element_state(btn, ElementState::EMPTY).unwrap();
    assert!(!doc.matches(btn, ":focus").unwrap());
    assert!(!doc.matches(wrap, ":focus-within").unwrap());
}

#[test]
fn dirty_flags_propagate_on_mutation_and_clear() {
    let mut doc = Document::parse_html(r#"<div id="outer"><p id="inner">Hi</p></div>"#);
    let root = doc.document();
    let outer = doc.get_element_by_id("outer").unwrap();
    let inner = doc.get_element_by_id("inner").unwrap();

    assert!(doc.has_dirty_nodes());
    doc.clear_dirty_subtree(root).unwrap();
    assert!(!doc.has_dirty_nodes());
    assert!(doc.dirty_flags(outer).unwrap().is_clean());

    doc.set_attribute(inner, "class", "active").unwrap();
    assert!(doc.dirty_flags(inner).unwrap().contains(DirtyFlags::STYLE));
    assert!(
        doc.dirty_flags(outer)
            .unwrap()
            .contains(DirtyFlags::SUBTREE_STYLE)
    );
    assert!(doc.has_dirty_nodes());
}

#[test]
fn normalize_merges_adjacent_and_drops_empty_text_nodes() {
    let mut doc = Document::parse_html(r#"<p id="p"></p>"#);
    let p = doc.get_element_by_id("p").unwrap();
    let t1 = doc.create_text_node("Hello ");
    let empty = doc.create_text_node("");
    let t2 = doc.create_text_node("world");
    doc.append_child(p, t1).unwrap();
    doc.append_child(p, empty).unwrap();
    doc.append_child(p, t2).unwrap();
    assert_eq!(doc.children(p).unwrap().count(), 3);

    doc.normalize(p).unwrap();
    let kids: Vec<_> = doc.children(p).unwrap().collect();
    assert_eq!(kids.len(), 1);
    assert_eq!(
        doc.text_content(kids[0]).unwrap().as_deref(),
        Some("Hello world")
    );
}

#[test]
fn dom_range_extracts_text_across_nodes() {
    let doc = Document::parse_html(r#"<p id="p">Hello <b>brave</b> world</p>"#);
    let p = doc.get_element_by_id("p").unwrap();
    let kids: Vec<_> = doc.children(p).unwrap().collect();
    let start_text = kids[0];
    let end_text = kids[2];

    let range = DomRange::new(start_text, 2, end_text, 4);
    assert!(!range.is_collapsed());
    assert_eq!(range.common_ancestor(&doc).unwrap(), Some(p));
    assert_eq!(range.extract_text(&doc).unwrap(), "llo brave wor");
}
