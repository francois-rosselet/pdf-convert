//! Markdown → JSON.
//!
//! Rules:
//! - Headings become keys; their content becomes the value. Nesting follows
//!   heading levels (`#` > `##` > `###` …). Skipped levels are fine.
//! - A section with only text becomes a string; with only one table, an
//!   array of row objects; with only one list, an array.
//! - Otherwise a section is an object: subsection keys plus `_text`,
//!   `_list` and `_tables` for its own content.
//! - Tables are arrays of objects keyed by the header row. A table that
//!   directly continues a table with the same headers (typically across a
//!   page break) is merged into it.
//! - Lists and multi-line paragraphs where *every* line is `Label: value`
//!   become key/value pairs on the section.
//! - Repeated keys get a suffix: `Item`, `Item (2)`, …

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value};

#[derive(Default)]
struct Section {
    title: String,
    level: u8,
    text: Vec<String>,
    list: Vec<Value>,
    tables: Vec<Table>,
    fields: Vec<(String, Value)>,
    children: Vec<Section>,
    /// Headers of the table that was the last block, for continuation merging.
    open_table: Option<usize>,
}

struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

#[derive(Default)]
struct ListItem {
    text: String,
    children: Vec<ListItem>,
}

/// Convert Markdown into a JSON value following the rules above.
pub fn markdown_to_json(markdown: &str) -> Value {
    let parser = Parser::new_ext(markdown, Options::ENABLE_TABLES);

    // Stack of open sections; index 0 is the untitled document root.
    let mut stack: Vec<Section> = vec![Section::default()];
    let mut buf = String::new();
    let mut para_lines: Vec<String> = Vec::new();

    // Lists: stack of open items per nesting level.
    let mut list_stack: Vec<Vec<ListItem>> = Vec::new();
    let mut item_stack: Vec<ListItem> = Vec::new();

    // Tables
    let mut in_table = false;
    let mut header: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut in_head = false;

    for event in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => buf.clear(),
            Event::End(TagEnd::Heading(level)) => {
                let level = heading_level(level);
                let title = clean_key(&std::mem::take(&mut buf));
                close_sections(&mut stack, level);
                stack.push(Section { title, level, ..Default::default() });
            }

            Event::Start(Tag::Paragraph) => {
                if item_stack.is_empty() {
                    buf.clear();
                    para_lines.clear();
                }
            }
            Event::End(TagEnd::Paragraph) => {
                if item_stack.is_empty() {
                    para_lines.push(std::mem::take(&mut buf));
                    let lines: Vec<String> = para_lines
                        .drain(..)
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect();
                    let cur = stack.last_mut().unwrap();
                    cur.open_table = None;
                    match key_values(&lines) {
                        Some(kv) if lines.len() > 1 => cur.fields.extend(kv),
                        _ if !lines.is_empty() => cur.text.push(lines.join(" ")),
                        _ => {}
                    }
                } else if let Some(item) = item_stack.last_mut() {
                    // Loose list: paragraphs inside an item
                    if !item.text.is_empty() {
                        item.text.push(' ');
                    }
                    item.text.push_str(buf.trim());
                    buf.clear();
                }
            }

            Event::Start(Tag::CodeBlock(_)) => buf.clear(),
            Event::End(TagEnd::CodeBlock) => {
                let cur = stack.last_mut().unwrap();
                cur.open_table = None;
                cur.text.push(std::mem::take(&mut buf).trim_end().to_string());
            }

            Event::Start(Tag::List(_)) => {
                flush_item_text(&mut item_stack, &mut buf);
                list_stack.push(Vec::new());
            }
            Event::Start(Tag::Item) => {
                flush_item_text(&mut item_stack, &mut buf);
                item_stack.push(ListItem::default());
            }
            Event::End(TagEnd::Item) => {
                flush_item_text(&mut item_stack, &mut buf);
                if let (Some(item), Some(level)) = (item_stack.pop(), list_stack.last_mut()) {
                    level.push(item);
                }
            }
            Event::End(TagEnd::List(_)) => {
                let items = list_stack.pop().unwrap_or_default();
                if let Some(parent) = item_stack.last_mut() {
                    parent.children.extend(items);
                } else {
                    let cur = stack.last_mut().unwrap();
                    cur.open_table = None;
                    let texts: Vec<String> = items.iter().map(|i| i.text.clone()).collect();
                    match key_values(&texts) {
                        Some(kv) if items.iter().all(|i| i.children.is_empty()) => {
                            cur.fields.extend(kv)
                        }
                        _ => cur.list.extend(items.into_iter().map(list_item_value)),
                    }
                }
            }

            Event::Start(Tag::Table(_)) => {
                in_table = true;
                header.clear();
                rows.clear();
            }
            Event::Start(Tag::TableHead) => {
                in_head = true;
                row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_head = false;
                header = std::mem::take(&mut row);
            }
            Event::Start(Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableRow) => {
                if !in_head && row.iter().any(|c| !c.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                }
            }
            Event::Start(Tag::TableCell) => buf.clear(),
            Event::End(TagEnd::TableCell) => row.push(std::mem::take(&mut buf).trim().to_string()),
            Event::End(TagEnd::Table) => {
                in_table = false;
                let cur = stack.last_mut().unwrap();
                let headers = unique_headers(&header);
                match cur.open_table {
                    Some(i) if cur.tables[i].headers == headers => {
                        cur.tables[i].rows.append(&mut rows)
                    }
                    _ => {
                        cur.tables.push(Table { headers, rows: std::mem::take(&mut rows) });
                        cur.open_table = Some(cur.tables.len() - 1);
                    }
                }
            }

            Event::Text(t) | Event::Code(t) => buf.push_str(&t),
            Event::SoftBreak | Event::HardBreak => {
                if item_stack.is_empty() && !in_table {
                    // keep line structure for `Label: value` detection
                    para_lines.push(std::mem::take(&mut buf));
                } else {
                    buf.push(' ');
                }
            }
            Event::InlineHtml(h) if h.trim().eq_ignore_ascii_case("<br>") => buf.push(' '),
            _ => {}
        }
    }

    close_sections(&mut stack, 0);
    let root = stack.pop().unwrap();
    section_value(root)
}

fn heading_level(level: HeadingLevel) -> u8 {
    level as u8
}

/// Pop every open section at or below `level`, attaching each to its parent.
fn close_sections(stack: &mut Vec<Section>, level: u8) {
    while stack.len() > 1 && stack.last().unwrap().level >= level.max(1) {
        let done = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(done);
    }
    if level == 0 {
        while stack.len() > 1 {
            let done = stack.pop().unwrap();
            stack.last_mut().unwrap().children.push(done);
        }
    }
}

fn flush_item_text(items: &mut [ListItem], buf: &mut String) {
    if let Some(item) = items.last_mut() {
        let t = buf.trim();
        if !t.is_empty() {
            if !item.text.is_empty() {
                item.text.push(' ');
            }
            item.text.push_str(t);
        }
    }
    buf.clear();
}

fn list_item_value(item: ListItem) -> Value {
    if item.children.is_empty() {
        Value::String(item.text)
    } else {
        let mut m = Map::new();
        m.insert("_text".into(), Value::String(item.text));
        m.insert("_list".into(), item.children.into_iter().map(list_item_value).collect());
        Value::Object(m)
    }
}

/// `Some` only if every line is `Label: value` with a short label.
fn key_values(lines: &[String]) -> Option<Vec<(String, Value)>> {
    if lines.is_empty() {
        return None;
    }
    lines
        .iter()
        .map(|l| {
            let (k, v) = l.split_once(':')?;
            let (k, v) = (k.trim(), v.trim());
            let plausible = !k.is_empty()
                && !v.is_empty()
                && k.chars().count() <= 40
                && k.split_whitespace().count() <= 5
                && !k.contains("://")
                && !v.starts_with("//");
            plausible.then(|| (clean_key(k), Value::String(v.to_string())))
        })
        .collect()
}

fn unique_headers(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for (i, h) in raw.iter().enumerate() {
        let base = if h.trim().is_empty() { format!("col_{}", i + 1) } else { clean_key(h) };
        out.push(dedupe(&base, |k| out.iter().any(|o| o == k)));
    }
    out
}

fn table_value(t: Table) -> Value {
    t.rows
        .into_iter()
        .map(|cells| {
            let mut m = Map::new();
            for (i, cell) in cells.into_iter().enumerate() {
                let key = t.headers.get(i).cloned().unwrap_or_else(|| format!("col_{}", i + 1));
                m.insert(key, Value::String(cell));
            }
            Value::Object(m)
        })
        .collect()
}

fn section_value(s: Section) -> Value {
    let only_content = s.children.is_empty() && s.fields.is_empty();
    let kinds = (!s.text.is_empty()) as u8 + (!s.list.is_empty()) as u8 + (!s.tables.is_empty()) as u8;

    if only_content && kinds <= 1 {
        if !s.text.is_empty() {
            return Value::String(s.text.join("\n\n"));
        }
        if !s.list.is_empty() {
            return Value::Array(s.list);
        }
        if s.tables.len() == 1 {
            return table_value(s.tables.into_iter().next().unwrap());
        }
        if s.tables.is_empty() {
            return Value::Null; // heading with no content
        }
    }

    let mut m = Map::new();
    if !s.text.is_empty() {
        m.insert("_text".into(), Value::String(s.text.join("\n\n")));
    }
    for (k, v) in s.fields {
        insert_unique(&mut m, k, v);
    }
    if !s.list.is_empty() {
        m.insert("_list".into(), Value::Array(s.list));
    }
    if !s.tables.is_empty() {
        m.insert("_tables".into(), s.tables.into_iter().map(table_value).collect());
    }
    for child in s.children {
        let key = if child.title.is_empty() { "Untitled".to_string() } else { child.title.clone() };
        let value = section_value(child);
        // An empty heading that reads `Label: value` (common in OCR output,
        // where large text becomes a heading) is really a field.
        if value.is_null() {
            if let Some(mut kv) = key_values(std::slice::from_ref(&key)) {
                let (k, v) = kv.remove(0);
                insert_unique(&mut m, k, v);
                continue;
            }
        }
        insert_unique(&mut m, key, value);
    }
    Value::Object(m)
}

fn insert_unique(m: &mut Map<String, Value>, key: String, v: Value) {
    let key = dedupe(&key, |k| m.contains_key(k));
    m.insert(key, v);
}

fn dedupe(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} ({n})")).find(|k| !taken(k)).unwrap()
}

fn clean_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(':')
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hierarchy_tables_and_fields() {
        let md = "\
Intro line.

# Invoice 2026-0457

- Customer: Alpine Widgets AG
- Due: 2027-01-12

## Items

| Item | Qty | Price |
|---|---|---|
| Widget | 2 | 100.00 |

| Item | Qty | Price |
|---|---|---|
| Gadget | 1 | 50.00 |

## Notes

Pay within 30 days.

## Notes

Second notes block.

### Deep

- a
- b
";
        let v = markdown_to_json(md);
        assert_eq!(
            v,
            json!({
                "_text": "Intro line.",
                "Invoice 2026-0457": {
                    "Customer": "Alpine Widgets AG",
                    "Due": "2027-01-12",
                    "Items": [
                        {"Item": "Widget", "Qty": "2", "Price": "100.00"},
                        {"Item": "Gadget", "Qty": "1", "Price": "50.00"}
                    ],
                    "Notes": "Pay within 30 days.",
                    "Notes (2)": {
                        "_text": "Second notes block.",
                        "Deep": ["a", "b"]
                    }
                }
            })
        );
    }

    #[test]
    fn multiline_key_values_and_skipped_levels() {
        let md = "# A\n\nName: Bob\nCity: Bern\n\n### C\n\ntext\n\n## B\n\nx\n";
        let v = markdown_to_json(md);
        assert_eq!(v, json!({"A": {"Name": "Bob", "City": "Bern", "C": "text", "B": "x"}}));
    }

    #[test]
    fn empty_label_headings_become_fields() {
        let md = "# Note\n\n## Received by: M. Keller\n\n## Date: 2026-12-01\n\n## Empty\n";
        assert_eq!(
            markdown_to_json(md),
            json!({"Note": {"Received by": "M. Keller", "Date": "2026-12-01", "Empty": null}})
        );
    }

    #[test]
    fn prose_with_colon_stays_text() {
        let md = "# T\n\nNote: this sentence has a colon but is a single line.\n";
        assert_eq!(
            markdown_to_json(md),
            json!({"T": "Note: this sentence has a colon but is a single line."})
        );
    }

    #[test]
    fn nested_lists_and_ragged_tables() {
        let md = "# L\n\n- parent\n  - child\n- solo\n\n| A | |\n|---|---|\n| 1 | 2 | 3 |\n";
        assert_eq!(
            markdown_to_json(md),
            json!({"L": {
                "_list": [{"_text": "parent", "_list": ["child"]}, "solo"],
                "_tables": [[{"A": "1", "col_2": "2"}]]
            }})
        );
    }
}
