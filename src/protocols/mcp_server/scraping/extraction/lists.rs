use serde_json::Value;
use thalora_dom::{Document, NodeData, Selector};

/// Extract lists (ul, ol) from HTML content
pub fn extract(html: &str) -> Vec<Value> {
    let document = Document::parse_html(html);
    let mut lists = Vec::new();

    let Ok(item_selector) = Selector::parse("li") else {
        return lists;
    };

    // Select all lists
    if let Ok(list_nodes) = document.query_selector_all(document.document(), "ul, ol") {
        for list in list_nodes {
            let list_type = document
                .as_element(list)
                .map(|el| &**el.local_name())
                .unwrap_or("");
            let mut list_data = serde_json::json!({
                "type": list_type,
                "items": []
            });

            // Extract list items
            if let Ok(li_nodes) = document.select_all(list, &item_selector) {
                let items: Vec<String> = li_nodes
                    .into_iter()
                    .map(|li| {
                        // Get text content, handling nested lists
                        let mut text = String::new();
                        if let Ok(children) = document.children(li) {
                            for node in children {
                                if let Ok(data) = document.data(node) {
                                    match data {
                                        NodeData::Element(element) => {
                                            let name = &**element.local_name();
                                            if name != "ul" && name != "ol" {
                                                let child_text = document
                                                    .descendant_texts(node)
                                                    .map(|texts| {
                                                        texts
                                                            .collect::<Vec<_>>()
                                                            .join(" ")
                                                            .trim()
                                                            .to_string()
                                                    })
                                                    .unwrap_or_default();
                                                text.push_str(&child_text);
                                                text.push(' ');
                                            }
                                        }
                                        NodeData::Text(text_node) => {
                                            text.push_str(text_node.trim());
                                            text.push(' ');
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        text.trim().to_string()
                    })
                    .filter(|item| !item.is_empty())
                    .collect();

                if !items.is_empty() {
                    list_data["items"] =
                        Value::Array(items.into_iter().map(Value::String).collect());
                    lists.push(list_data);
                }
            }
        }
    }

    lists
}
