use serde_json::Value;
use thalora_dom::{Document, NodeId, Selector};

/// Safety limits for colspan/rowspan to prevent DoS
const MAX_COLSPAN: usize = 100;
const MAX_ROWSPAN: usize = 1000;

/// Extract tables from HTML content using a 2D grid algorithm
/// that properly handles colspan and rowspan attributes.
pub fn extract(html: &str) -> Vec<Value> {
    let document = Document::parse_html(html);
    let mut tables = Vec::new();

    if let Ok(table_nodes) = document.query_selector_all(document.document(), "table") {
        for table in table_nodes {
            if let Some(data) = extract_single_table(&document, table) {
                tables.push(data);
            }
        }
    }

    tables
}

/// Extract a single table element into structured JSON
fn extract_single_table(doc: &Document, table: NodeId) -> Option<Value> {
    let mut table_data = serde_json::json!({
        "headers": [],
        "rows": [],
        "caption": null
    });

    // Extract caption if present (direct child only)
    if let Ok(captions) = doc.query_selector_all(table, "caption") {
        for caption in captions {
            // Only consider direct child captions (not from nested tables)
            if is_direct_child_of_table(doc, caption, table) {
                let text = doc
                    .descendant_texts(caption)
                    .map(|texts| texts.collect::<Vec<_>>().join(" ").trim().to_string())
                    .unwrap_or_default();
                table_data["caption"] = Value::String(text);
                break;
            }
        }
    }

    // Collect all direct-child rows (not from nested tables)
    let all_rows = collect_direct_rows(doc, table);
    if all_rows.is_empty() {
        return None;
    }

    // Determine which rows are header rows
    let (header_row_count, has_thead) = detect_header_rows(doc, table, &all_rows);

    // Build the 2D grid
    let grid = build_grid(doc, &all_rows);
    if grid.is_empty() {
        return None;
    }

    // Split into headers and data rows
    let header_rows = if header_row_count > 0 && header_row_count <= grid.len() {
        header_row_count
    } else if !has_thead {
        // If first row is all <th> cells, treat as header
        if is_all_th(doc, all_rows[0]) { 1 } else { 0 }
    } else {
        0
    };

    if header_rows > 0 {
        // Use the first header row as headers (flatten multiple header rows)
        let headers: Vec<Value> = grid[0]
            .iter()
            .map(|cell| Value::String(cell.clone().unwrap_or_default()))
            .collect();
        table_data["headers"] = Value::Array(headers);
    }

    // Data rows
    let data_start = if header_rows > 0 { header_rows } else { 0 };
    let mut rows = Vec::new();
    for row in grid.iter().skip(data_start) {
        let cells: Vec<Value> = row
            .iter()
            .map(|cell| Value::String(cell.clone().unwrap_or_default()))
            .collect();

        // Skip entirely empty rows
        if !cells
            .iter()
            .all(|c| c.as_str().is_none_or(|s| s.is_empty()))
        {
            rows.push(Value::Array(cells));
        }
    }

    table_data["rows"] = Value::Array(rows);

    // Only include tables with meaningful content
    if table_data["rows"].as_array().is_none_or(|r| r.is_empty())
        && table_data["headers"]
            .as_array()
            .is_none_or(|h| h.is_empty())
    {
        return None;
    }

    Some(table_data)
}

/// Check if an element is a direct child of the given table
/// (not inside a nested table)
fn is_direct_child_of_table(doc: &Document, element: NodeId, table: NodeId) -> bool {
    if let Ok(ancestors) = doc.ancestor_elements(element) {
        for ancestor in ancestors {
            if let Some(el) = doc.as_element(ancestor)
                && &**el.local_name() == "table"
            {
                return ancestor == table;
            }
        }
    }
    false
}

/// Collect all direct <tr> elements from a table, respecting
/// thead/tbody/tfoot structure but excluding nested table rows
fn collect_direct_rows(doc: &Document, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();

    if let Ok(trs) = doc.query_selector_all(table, "tr") {
        for tr in trs {
            // Only include rows that are direct children of this table
            // (not rows from nested tables)
            if is_direct_child_of_table(doc, tr, table) {
                rows.push(tr);
            }
        }
    }

    rows
}

/// Detect how many header rows exist
fn detect_header_rows(doc: &Document, table: NodeId, rows: &[NodeId]) -> (usize, bool) {
    // Check for <thead>
    let has_thead = matches!(doc.query_selector(table, "thead"), Ok(Some(_)));

    if has_thead {
        // Count rows inside thead
        let thead_row_count = doc
            .query_selector_all(table, "thead > tr")
            .map(|trs| {
                trs.into_iter()
                    .filter(|&tr| is_direct_child_of_table(doc, tr, table))
                    .count()
            })
            .unwrap_or(0);
        return (thead_row_count, true);
    }

    // No thead - check if first row is all <th>
    if !rows.is_empty() && is_all_th(doc, rows[0]) {
        return (1, false);
    }

    (0, false)
}

/// Check if all cells in a row are <th> elements
fn is_all_th(doc: &Document, row: NodeId) -> bool {
    let Ok(cells) = doc.query_selector_all(row, "td, th") else {
        return false;
    };

    let mut has_cells = false;
    for cell in cells {
        has_cells = true;
        if doc
            .as_element(cell)
            .is_none_or(|el| &**el.local_name() != "th")
        {
            return false;
        }
    }
    has_cells
}

/// Build a 2D grid from table rows, handling colspan and rowspan
fn build_grid(doc: &Document, rows: &[NodeId]) -> Vec<Vec<Option<String>>> {
    if rows.is_empty() {
        return Vec::new();
    }

    let Ok(cell_selector) = Selector::parse("td, th") else {
        return Vec::new();
    };

    // First pass: determine the max number of columns
    let mut max_cols = 0;
    for &row in rows {
        let mut col_count = 0;
        if let Ok(cells) = doc.select_all(row, &cell_selector) {
            for cell in cells {
                let colspan = parse_span_attr(doc, cell, "colspan").min(MAX_COLSPAN);
                col_count += colspan;
            }
        }
        if col_count > max_cols {
            max_cols = col_count;
        }
    }

    if max_cols == 0 {
        return Vec::new();
    }

    // Safety limit on columns
    max_cols = max_cols.min(MAX_COLSPAN);

    let num_rows = rows.len();
    // Initialize grid with None (empty cells)
    let mut grid: Vec<Vec<Option<String>>> = vec![vec![None; max_cols]; num_rows];

    // Second pass: fill the grid with cell contents
    for (row_idx, &row) in rows.iter().enumerate() {
        let Ok(cells) = doc.select_all(row, &cell_selector) else {
            continue;
        };

        let mut col_idx = 0;

        for cell in cells {
            // Skip columns already occupied by prior rowspans
            while col_idx < max_cols && grid[row_idx][col_idx].is_some() {
                col_idx += 1;
            }

            if col_idx >= max_cols {
                break;
            }

            let colspan = parse_span_attr(doc, cell, "colspan").min(MAX_COLSPAN);
            let rowspan = parse_span_attr(doc, cell, "rowspan").min(MAX_ROWSPAN);

            let text = doc
                .descendant_texts(cell)
                .map(|texts| texts.collect::<Vec<_>>().join(" ").trim().to_string())
                .unwrap_or_default();

            // Fill grid positions for this cell's span
            for dr in 0..rowspan {
                let target_row = row_idx + dr;
                if target_row >= num_rows {
                    break;
                }
                for dc in 0..colspan {
                    let target_col = col_idx + dc;
                    if target_col >= max_cols {
                        break;
                    }
                    if grid[target_row][target_col].is_none() {
                        if dr == 0 && dc == 0 {
                            grid[target_row][target_col] = Some(text.clone());
                        } else {
                            // Spanned cells get empty string (not the content)
                            grid[target_row][target_col] = Some(String::new());
                        }
                    }
                }
            }

            col_idx += colspan;
        }
    }

    // Fill any remaining None cells with empty string
    for row in &mut grid {
        for cell in row.iter_mut() {
            if cell.is_none() {
                *cell = Some(String::new());
            }
        }
    }

    grid
}

/// Parse a colspan or rowspan attribute value, defaulting to 1
fn parse_span_attr(doc: &Document, cell: NodeId, attr_name: &str) -> usize {
    doc.as_element(cell)
        .and_then(|el| el.attr(attr_name))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1) // Minimum span is 1
}
