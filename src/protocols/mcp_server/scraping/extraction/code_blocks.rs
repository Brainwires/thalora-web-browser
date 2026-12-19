use serde_json::Value;
use thalora_dom::Document;

/// Extract code blocks from HTML content
pub fn extract(html: &str) -> Vec<Value> {
    let document = Document::parse_html(html);
    let mut code_blocks = Vec::new();

    // Extract pre/code blocks
    let selectors = [
        "pre",
        "code",
        "pre code",
        ".highlight",
        ".code",
        ".sourceCode",
        ".language-*",
        "[class*='lang-']",
    ];

    for selector_str in &selectors {
        if let Ok(elements) = document.query_selector_all(document.document(), selector_str) {
            for element in elements {
                let code_text = document
                    .descendant_texts(element)
                    .map(|texts| texts.collect::<Vec<_>>().join("\n").trim().to_string())
                    .unwrap_or_default();

                if !code_text.is_empty() && code_text.len() > 10 {
                    // Try to detect language from class attributes
                    let mut language = None;
                    if let Some(class_attr) =
                        document.as_element(element).and_then(|el| el.attr("class"))
                    {
                        for class in class_attr.split_whitespace() {
                            if let Some(lang) = class.strip_prefix("language-") {
                                language = Some(lang.to_string());
                                break;
                            } else if let Some(lang) = class.strip_prefix("lang-") {
                                language = Some(lang.to_string());
                                break;
                            }
                        }
                    }

                    let element_type = document
                        .as_element(element)
                        .map(|el| &**el.local_name())
                        .unwrap_or("");

                    let code_block = serde_json::json!({
                        "code": code_text,
                        "language": language,
                        "element_type": element_type
                    });

                    // Avoid duplicates by checking if we already have this exact code
                    let is_duplicate = code_blocks.iter().any(|existing: &Value| {
                        existing["code"].as_str() == Some(code_text.as_str())
                    });

                    if !is_duplicate {
                        code_blocks.push(code_block);
                    }
                }
            }
        }
    }

    code_blocks
}
