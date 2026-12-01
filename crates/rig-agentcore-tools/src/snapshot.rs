//! Renders an accessibility tree as indented text with element refs.
//!
//! A ref is `e<backendDOMNodeId>`. The id is stable for the life of the
//! document and needs no script in the page, so a ref maps straight back to
//! its node through CDP.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::error::BrowserError;
use crate::json::field;

/// Roles a model can act on. Other focusable nodes also get a ref.
const INTERACTIVE: &[&str] = &[
    "link",
    "button",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "menuitem",
    "tab",
    "option",
    "switch",
    "slider",
    "spinbutton",
    "listbox",
];

/// Names longer than this are cut, so one long paragraph cannot fill the snapshot.
const MAX_NAME_CHARS: usize = 200;

/// Deeper nodes are not rendered. Real pages stay far below this.
const MAX_DEPTH: usize = 64;

/// A rendered snapshot.
pub(crate) struct Rendered {
    /// The text, one node per line, cut on a line boundary to the cap.
    pub text: String,
    /// True when lines were left out.
    pub truncated: bool,
    /// The backend node ids of the refs that appear in `text`.
    pub refs: HashSet<i64>,
}

struct Line {
    text: String,
    reference: Option<i64>,
}

/// Renders the result of `Accessibility.getFullAXTree`, cut to `max_chars`.
pub(crate) fn render(ax: &Value, max_chars: usize) -> Rendered {
    let nodes = field(ax, "nodes")
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|node| field(node, "nodeId").as_str().map(|id| (id, node)))
        .collect();
    let mut lines = Vec::new();
    if let Some(root) = nodes.first() {
        walk(root, 0, "", &by_id, &mut lines, 0);
    }

    let mut text = String::new();
    let mut refs = HashSet::new();
    let mut count = 0;
    let mut truncated = false;
    for line in lines {
        let length = line.text.chars().count() + 1;
        if count + length > max_chars {
            truncated = true;
            break;
        }
        count += length;
        text.push_str(&line.text);
        text.push('\n');
        if let Some(reference) = line.reference {
            refs.insert(reference);
        }
    }
    if truncated {
        text.push_str(&format!(
            "[snapshot truncated: more than {max_chars} characters]\n"
        ));
    }
    Rendered {
        text: text.trim_end().to_owned(),
        truncated,
        refs,
    }
}

/// Parses a ref such as `e18` into its backend node id.
pub(crate) fn parse_ref(raw: &str) -> Result<i64, BrowserError> {
    raw.strip_prefix('e')
        .and_then(|digits| digits.parse::<i64>().ok())
        .filter(|id| *id >= 0)
        .ok_or_else(|| BrowserError::UnknownRef(raw.to_owned()))
}

fn walk<'a>(
    node: &'a Value,
    depth: usize,
    parent_name: &str,
    by_id: &HashMap<&'a str, &'a Value>,
    lines: &mut Vec<Line>,
    guard: usize,
) {
    if guard > MAX_DEPTH {
        return;
    }
    let role = field(field(node, "role"), "value").as_str().unwrap_or("");
    let name = clean(field(field(node, "name"), "value").as_str().unwrap_or(""));
    let children = || {
        field(node, "childIds")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().and_then(|id| by_id.get(id).copied()))
    };

    // Ignored nodes and the folded containers keep their children at the same depth.
    if field(node, "ignored").as_bool().unwrap_or(false) || role == "InlineTextBox" {
        if role != "InlineTextBox" {
            for child in children() {
                walk(child, depth, parent_name, by_id, lines, guard + 1);
            }
        }
        return;
    }
    if role == "RootWebArea" {
        for child in children() {
            walk(child, 0, &name, by_id, lines, guard + 1);
        }
        return;
    }
    if role == "StaticText" {
        // Text that only repeats the parent's name adds nothing.
        if !name.is_empty() && name != parent_name {
            lines.push(Line {
                text: format!("{}- text \"{}\"", indent(depth), name),
                reference: None,
            });
        }
        return;
    }
    if (role == "generic" || role == "none") && name.is_empty() {
        for child in children() {
            walk(child, depth, parent_name, by_id, lines, guard + 1);
        }
        return;
    }

    let properties = properties(node);
    let mut text = format!("{}- {}", indent(depth), role);
    if !name.is_empty() {
        text.push_str(&format!(" \"{name}\""));
    }
    if let Some(value) = properties.get("value") {
        let value = clean(value);
        if !value.is_empty() {
            text.push_str(&format!(" [value=\"{value}\"]"));
        }
    }
    match properties.get("checked").map(String::as_str) {
        Some("true") => text.push_str(" [checked]"),
        Some("mixed") => text.push_str(" [checked=mixed]"),
        _ => {}
    }
    if properties.get("selected").map(String::as_str) == Some("true") {
        text.push_str(" [selected]");
    }
    if properties.get("disabled").map(String::as_str) == Some("true") {
        text.push_str(" [disabled]");
    }
    if properties.get("expanded").map(String::as_str) == Some("true") {
        text.push_str(" [expanded]");
    }
    if let Some(level) = properties.get("level") {
        text.push_str(&format!(" [level={level}]"));
    }

    let focusable = properties.get("focusable").map(String::as_str) == Some("true");
    let backend = field(node, "backendDOMNodeId").as_i64();
    let reference = match backend {
        Some(id) if INTERACTIVE.contains(&role) || focusable => {
            text.push_str(&format!(" [ref=e{id}]"));
            Some(id)
        }
        _ => None,
    };
    lines.push(Line { text, reference });

    for child in children() {
        walk(child, depth + 1, &name, by_id, lines, guard + 1);
    }
}

/// The node's properties as name to text. Booleans and numbers become text too.
fn properties(node: &Value) -> HashMap<&str, String> {
    field(node, "properties")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|property| {
            let name = field(property, "name").as_str()?;
            let value = match &field(field(property, "value"), "value") {
                Value::String(text) => text.clone(),
                Value::Bool(flag) => flag.to_string(),
                Value::Number(number) => number.to_string(),
                _ => return None,
            };
            Some((name, value))
        })
        .collect()
}

/// Joins whitespace, quotes the text safely and cuts long names.
fn clean(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let quoted = joined.replace('"', "\\\"");
    if quoted.chars().count() <= MAX_NAME_CHARS {
        quoted
    } else {
        let cut: String = quoted.chars().take(MAX_NAME_CHARS).collect();
        format!("{cut}...")
    }
}

fn indent(depth: usize) -> String {
    "  ".repeat(depth)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::{parse_ref, render};

    /// A small page: a heading, a paragraph, a link, a form with a text box and a button.
    fn page() -> serde_json::Value {
        json!({"nodes": [
            {"nodeId": "1", "role": {"type": "role", "value": "RootWebArea"},
             "name": {"type": "computedString", "value": "Example Domain"},
             "childIds": ["2", "3", "4", "9"]},
            {"nodeId": "2", "role": {"type": "role", "value": "heading"},
             "name": {"type": "computedString", "value": "Example Domain"},
             "properties": [{"name": "level", "value": {"type": "integer", "value": 1}}],
             "childIds": ["20"]},
            {"nodeId": "20", "role": {"type": "role", "value": "StaticText"},
             "name": {"type": "computedString", "value": "Example Domain"}, "childIds": []},
            {"nodeId": "3", "role": {"type": "role", "value": "generic"},
             "name": {"type": "computedString", "value": ""},
             "childIds": ["5", "6"]},
            {"nodeId": "5", "role": {"type": "role", "value": "StaticText"},
             "name": {"type": "computedString", "value": "This domain is for use in examples."},
             "childIds": []},
            {"nodeId": "6", "role": {"type": "role", "value": "link"},
             "name": {"type": "computedString", "value": "More information"},
             "backendDOMNodeId": 18, "properties": [
                {"name": "focusable", "value": {"type": "booleanOrUndefined", "value": true}}],
             "childIds": ["7"]},
            {"nodeId": "7", "role": {"type": "role", "value": "InlineTextBox"},
             "name": {"type": "computedString", "value": "More information"}, "childIds": []},
            {"nodeId": "9", "role": {"type": "role", "value": "generic"}, "ignored": true,
             "name": {"type": "computedString", "value": ""}, "childIds": ["10"]},
            {"nodeId": "10", "role": {"type": "role", "value": "textbox"},
             "name": {"type": "computedString", "value": "Search"},
             "backendDOMNodeId": 31, "properties": [
                {"name": "value", "value": {"type": "string", "value": "rust"}},
                {"name": "disabled", "value": {"type": "booleanOrUndefined", "value": true}}],
             "childIds": []},
            {"nodeId": "11", "role": {"type": "role", "value": "checkbox"},
             "name": {"type": "computedString", "value": "Agree"},
             "backendDOMNodeId": 40, "properties": [
                {"name": "checked", "value": {"type": "tristate", "value": "true"}}],
             "childIds": []}
        ]})
    }

    #[test]
    fn renders_roles_names_states_and_refs() {
        let rendered = render(&page(), 10_000);
        let expected = "- heading \"Example Domain\" [level=1]\n\
            - text \"This domain is for use in examples.\"\n\
            - link \"More information\" [ref=e18]\n\
            - textbox \"Search\" [value=\"rust\"] [disabled] [ref=e31]";
        assert_eq!(rendered.text, expected);
        assert!(!rendered.truncated);
        assert!(rendered.refs.contains(&18) && rendered.refs.contains(&31));
        assert_eq!(rendered.refs.len(), 2);
    }

    #[test]
    fn checked_state_and_a_plain_checkbox_render() {
        let mut ax = page();
        *ax.pointer_mut("/nodes/0/childIds").unwrap() = json!(["11"]);
        let rendered = render(&ax, 10_000);
        assert_eq!(rendered.text, "- checkbox \"Agree\" [checked] [ref=e40]");
    }

    #[test]
    fn cuts_on_a_line_boundary_and_keeps_only_visible_refs() {
        let full = render(&page(), 10_000).text;
        let cut_at = full
            .lines()
            .take(2)
            .map(|line| line.len() + 1)
            .sum::<usize>();
        let rendered = render(&page(), cut_at);
        assert!(rendered.truncated);
        assert!(rendered.text.contains("[snapshot truncated"));
        assert!(rendered.refs.is_empty(), "refs past the cut must not count");
        assert!(
            rendered
                .text
                .lines()
                .next()
                .unwrap()
                .starts_with("- heading")
        );
    }

    #[test]
    fn parses_refs_and_rejects_others() {
        assert_eq!(parse_ref("e18").unwrap(), 18);
        for raw in ["18", "e", "e-1", "eX", "", "x18"] {
            assert!(parse_ref(raw).is_err(), "{raw} should be rejected");
        }
    }

    #[test]
    fn names_are_quoted_and_capped() {
        let mut ax = page();
        *ax.pointer_mut("/nodes/0/childIds").unwrap() = json!(["12"]);
        ax.pointer_mut("/nodes")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(json!({
            "nodeId": "12", "role": {"value": "button"},
            "name": {"value": format!("say \"hi\"\n{}", "x".repeat(300))},
            "backendDOMNodeId": 5, "childIds": []}));
        let text = render(&ax, 10_000).text;
        assert!(text.starts_with("- button \"say \\\"hi\\\" xxx"));
        assert!(text.ends_with("...\" [ref=e5]"));
    }
}
