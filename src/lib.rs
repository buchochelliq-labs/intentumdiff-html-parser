//! HTML parser plugin - full-parse mode.
//!
//! Handles `.html`, `.htm`, `.xhtml` files.
//! Parses source with tree-sitter-html directly.

use intentumdiff_plugin_sdk::{
    cst::CstNode,
    hash::structural_hash_with_memo,
    tree::{SemanticNode, SemanticNodeBuilder},
};

wit_bindgen::generate!({
    path: "wit/plugin.wit",
    world: "parser-plugin",
});

use crate::exports::intentdiff::plugin::parser::ExamplePair;
use crate::exports::intentdiff::plugin::parser::Guest;
use crate::exports::intentdiff::plugin::parser::LanguageInfoRecord;
use crate::exports::intentdiff::plugin::parser::ParserMode;

const PLUGIN_METADATA: &str = include_str!("../plugin_metadata.info");

fn language_info_for(ids: Vec<String>) -> Vec<LanguageInfoRecord> {
    let metadata = intentumdiff_plugin_sdk::metadata::parse_plugin_metadata(PLUGIN_METADATA);
    ids.into_iter()
        .map(|language_id| {
            let info = metadata.language_or_default(&language_id);
            LanguageInfoRecord {
                language_id: info.language_id,
                language_name: info.language_name,
                language_short_name: info.language_short_name,
                monaco_language: info.monaco_language,
                default_filename: info.default_filename,
                language_file_extensions: info.language_file_extensions,
                author: metadata.author().to_string(),
                plugin_version: metadata.plugin_version().to_string(),
                last_updated: metadata.last_updated().to_string(),
            }
        })
        .collect()
}
struct HtmlParser;

/// HTML void elements that never have end tags and where the self-closing
/// slash (`<br/>` vs `<br>`) is semantically irrelevant.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta",
    "param", "source", "track", "wbr",
];

/// HTML boolean attributes where the presence of the attribute matters, not
/// its value. `disabled`, `disabled="disabled"`, and `disabled=""` are all
/// equivalent truthy spellings per the HTML specification.
const BOOLEAN_ATTRIBUTES: &[&str] = &[
    "allowfullscreen", "async", "autofocus", "autoplay", "checked", "controls",
    "default", "defer", "disabled", "formnovalidate", "hidden", "ismap",
    "itemscope", "loop", "multiple", "muted", "nomodule", "novalidate", "open",
    "playsinline", "readonly", "required", "reversed", "selected", "truespeed",
];

/// Nodes that carry no semantic information and should be dropped.
const TRIVIA: &[&str] = &["comment"];

/// Raw text content in HTML is deliberately excluded from SEMANTIC_TYPES so
/// that prose / copy edits don't generate noise in structural diffs.
/// They will still appear as MODIFICATION changes on the parent `element`
/// node when the text changes, which is the correct granularity for code review.
const SEMANTIC_TYPES: &[&str] = &[
    "document",
    "doctype",
    // Element structure — the core diff units
    "element",
    "start_tag",
    "self_closing_tag",
    "attribute",
    // Embedded code blocks (treated as opaque structural children)
    "script_element",
    "style_element",
    // Error recovery node — preserve so errors are visible in diffs
    "erroneous_end_tag",
];

fn is_semantic(node_type: &str) -> bool {
    SEMANTIC_TYPES.contains(&node_type)
}

fn label_for(node: &CstNode) -> String {
    if node.is_leaf() {
        return node.text_or_empty().to_string();
    }
    // Literal containers label with their captured source text (SDK-shared, issue #47).
    if let Some(label) = intentumdiff_plugin_sdk::ts_convert::literal_label(node) {
        return label;
    }
    match node.node_type.as_str() {
        "element" | "script_element" | "style_element" => {
            // Label is the tag name from the start_tag child
            for child in &node.children {
                if child.node_type == "start_tag" || child.node_type == "self_closing_tag" {
                    return tag_name_from_tag(child);
                }
            }
            // Fallback to doctype or direct tag_name
            for child in &node.children {
                if child.node_type == "tag_name" {
                    return child.text_or_empty().to_string();
                }
            }
        }
        "start_tag" | "self_closing_tag" => {
            return tag_name_from_tag(node);
        }
        "attribute" => {
            // "class", "id", "href", etc.
            for child in &node.children {
                if child.node_type == "attribute_name" {
                    return child.text_or_empty().to_string();
                }
                if child.is_leaf() {
                    let t = child.text_or_empty();
                    if !t.is_empty() && t != "=" {
                        return t.to_string();
                    }
                }
            }
        }
        "doctype" => return "doctype".to_string(),
        "erroneous_end_tag" => {
            for child in &node.children {
                if child.is_leaf() {
                    let t = child.text_or_empty();
                    if !t.is_empty() {
                        return format!("/{}", t);
                    }
                }
            }
        }
        _ => {}
    }
    node.node_type.clone()
}

fn tag_name_from_tag(tag_node: &CstNode) -> String {
    for child in &tag_node.children {
        if child.node_type == "tag_name" {
            return child.text_or_empty().to_string();
        }
        if child.is_leaf() {
            let t = child.text_or_empty();
            if !t.is_empty() && t != "<" && t != ">" && t != "/" {
                return t.to_string();
            }
        }
    }
    tag_node.node_type.clone()
}

fn convert(
    node: &CstNode,
    id_prefix: &str,
    memo: &mut std::collections::HashMap<usize, String>,
) -> Option<SemanticNode> {
    convert_semantic_strict(
        node,
        id_prefix,
        memo,
        &|t| TRIVIA.contains(&t),
        &is_semantic,
        &label_for,
    )
}



use intentumdiff_plugin_sdk::ts_convert::{convert_semantic_strict, node_to_cst};

fn parse_source(source: &str) -> Result<CstNode, String> {
    let mut parser = tree_sitter::Parser::new();
    let lang = tree_sitter_html::LANGUAGE.into();
    parser
        .set_language(&lang)
        .map_err(|_| "Failed to load HTML grammar".to_string())?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| "Parse failed".to_string())?;
    Ok(node_to_cst(tree.root_node(), source.as_bytes()))
}

/// Extract the tag name from a `start_tag` or `self_closing_tag` CST node.
fn tag_name_of(node: &CstNode) -> Option<String> {
    for child in &node.children {
        if child.node_type == "tag_name" {
            return Some(child.text_or_empty().to_string());
        }
    }
    None
}

/// Extract the attribute name from an `attribute` CST node.
fn attribute_name_of(node: &CstNode) -> Option<String> {
    for child in &node.children {
        if child.node_type == "attribute_name" {
            return Some(child.text_or_empty().to_string());
        }
    }
    None
}

/// The SVG tag names that have capitals. HTML ignores the case of a tag name in the source, and
/// gives these names their capitals back (HTML Standard, "The rules for parsing tokens in foreign
/// content").
const SVG_TAG_NAMES: &[&str] = &[
    "altGlyph", "altGlyphDef", "altGlyphItem", "animateColor", "animateMotion",
    "animateTransform", "clipPath", "feBlend", "feColorMatrix", "feComponentTransfer",
    "feComposite", "feConvolveMatrix", "feDiffuseLighting", "feDisplacementMap",
    "feDistantLight", "feDropShadow", "feFlood", "feFuncA", "feFuncB", "feFuncG", "feFuncR",
    "feGaussianBlur", "feImage", "feMerge", "feMergeNode", "feMorphology", "feOffset",
    "fePointLight", "feSpecularLighting", "feSpotLight", "feTile", "feTurbulence",
    "foreignObject", "glyphRef", "linearGradient", "radialGradient", "textPath",
];

/// A tag name as HTML names the element, whatever its case in the source.
fn canonical_tag_name(name: &str) -> String {
    SVG_TAG_NAMES
        .iter()
        .find(|known| known.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_ascii_lowercase(), |known| known.to_string())
}

/// The children of a node, with each `ERROR` node replaced by what it holds.
///
/// The grammar puts the rest of the document in an `ERROR` node when, for example, a `<script>`
/// or `<style>` has no end tag. The strict conversion drops that node with all its content, so an
/// edit there would be lost. The unclosed `<script>` or `<style>` becomes the element that a
/// browser makes of it: it ends where the `ERROR` node ends.
fn children_without_errors(children: &[CstNode]) -> Vec<CstNode> {
    let mut result = Vec::with_capacity(children.len());
    for child in children {
        if child.node_type != "ERROR" || child.is_leaf() {
            result.push(child.clone());
            continue;
        }
        let mut content = children_without_errors(&child.children);
        // A tag that never ends, as after an unclosed quote, leaves its attributes loose.
        for attributes in content.chunk_by_mut(|a, b| a.node_type == b.node_type) {
            if attributes[0].node_type == "attribute" {
                attributes.sort_by_cached_key(attribute_key);
            }
        }
        let raw = content.iter().position(|node| {
            node.node_type == "start_tag"
                && tag_name_of(node).is_some_and(|name| {
                    name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style")
                })
        });
        if let Some(raw) = raw {
            let inner = content.split_off(raw);
            let name = tag_name_of(&inner[0]).unwrap_or_default().to_ascii_lowercase();
            let mut element = child.clone();
            element.node_type = format!("{name}_element");
            element.named = true;
            element.start_line = inner[0].start_line;
            element.start_col = inner[0].start_col;
            element.children = inner;
            content.push(element);
        }
        result.append(&mut content);
    }
    result
}

/// The children of a node, with what the grammar put inside an element without content moved
/// behind it. The grammar ends a `<br>` only at the next tag, so in `<br>text<b>` the text was in
/// the `br`, and in `<br/>text<b>` it was not.
fn children_after_void_elements(children: Vec<CstNode>) -> Vec<CstNode> {
    let mut result = Vec::with_capacity(children.len());
    for mut child in children {
        let is_void = child.node_type == "element"
            && child.children.first().is_some_and(|tag| {
                tag.node_type == "start_tag"
                    && tag_name_of(tag).is_some_and(|name| VOID_ELEMENTS.contains(&name.to_ascii_lowercase().as_str()))
            });
        if !is_void {
            result.push(child);
            continue;
        }
        let content = child.children.split_off(1);
        (child.end_line, child.end_col) = (child.children[0].end_line, child.children[0].end_col);
        result.push(child);
        result.extend(children_after_void_elements(content));
    }
    result
}

/// Put the attributes of a tag in name order, after its other children. Of two attributes with
/// one name the first counts, so they keep their order.
fn sort_attributes(tag: &mut CstNode) {
    let (mut attributes, others): (Vec<CstNode>, Vec<CstNode>) =
        tag.children.drain(..).partition(|child| child.node_type == "attribute");
    attributes.sort_by_cached_key(attribute_key);
    tag.children = others;
    tag.children.append(&mut attributes);
}

/// The name of an attribute as HTML compares it.
fn attribute_key(attribute: &CstNode) -> String {
    attribute_name_of(attribute)
        .unwrap_or_else(|| {
            let source = attribute.text_or_empty();
            source.split('=').next().unwrap_or(source).trim().to_string()
        })
        .to_ascii_lowercase()
}

/// Normalize the CST so that semantically-equivalent HTML forms produce
/// identical structural hashes.
///
/// - Void elements: `<br/>` (`self_closing_tag`) and `<br>` (`start_tag`)
///   become the same `start_tag` node type.
/// - Boolean attributes: `disabled="disabled"`, `disabled=""`, and `disabled`
///   all collapse to just the attribute name, stripping value children or
///   normalising leaf text.
/// - Tag names have the case that HTML gives them, because it ignores their case in the source.
/// - The attributes of a tag are in name order, because their order has no meaning.
/// - The nodes that the grammar put in an `ERROR` node belong to its parent, see
///   [`children_without_errors`].
fn normalize_cst(node: &CstNode) -> CstNode {
    let mut normalized = node.clone();

    normalized.children = children_after_void_elements(children_without_errors(&normalized.children))
        .iter()
        .map(normalize_cst)
        .collect();

    match normalized.node_type.as_str() {
        "tag_name" | "erroneous_end_tag_name" => {
            normalized.text = normalized.text.map(|name| canonical_tag_name(&name));
        }
        "start_tag" => sort_attributes(&mut normalized),
        "self_closing_tag" => {
            sort_attributes(&mut normalized);
            if let Some(tag) = tag_name_of(&normalized) {
                if VOID_ELEMENTS.contains(&tag.as_str()) {
                    normalized.node_type = "start_tag".to_string();
                }
            }
        }
        "attribute" => {
            let attr_name = if normalized.is_leaf() {
                // tree-sitter-html represents attributes as leaf nodes whose
                // text is the full source spelling: `disabled="disabled"`,
                // `type="checkbox"`, or just `disabled`.
                let raw = normalized.text_or_empty();
                raw.split('=').next().unwrap_or(raw).trim().to_string()
            } else {
                attribute_name_of(&normalized).unwrap_or_default()
            };
            if BOOLEAN_ATTRIBUTES.contains(&attr_name.to_lowercase().as_str()) {
                if normalized.is_leaf() {
                    // Collapse the leaf text to just the attribute name so
                    // all boolean spellings hash identically.
                    normalized.text = Some(attr_name);
                } else {
                    normalized
                        .children
                        .retain(|c| c.node_type == "attribute_name");
                }
            }
        }
        _ => {}
    }

    normalized
}

fn process_impl(source: &str) -> String {
    let root: CstNode = match parse_source(source) {
        Ok(n) => n,
        Err(e) => return format!(r#"{{"error":"{}"}}"#, e),
    };
    let root = normalize_cst(&root);
    let mut memo: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    let sem = match convert(&root, "0", &mut memo) {
        Some(n) => n,
        None => return r#"{"error":"Empty semantic tree"}"#.to_string(),
    };
    match serde_json::to_string(&sem) {
        Ok(s) => s,
        Err(e) => format!(r#"{{"error":"Serialisation error: {}"}}"#, e),
    }
}

impl Guest for HtmlParser {
    fn get_parser_mode() -> ParserMode {
        ParserMode::FullParse
    }
    fn grammar_id() -> String {
        "html".to_string()
    }
    fn detect_language(filename: String, _content: String) -> String {
        let lower = filename.to_lowercase();
        if lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".xhtml") {
            return "html".to_string();
        }
        String::new()
    }
    fn preprocess_source(source: String) -> String {
        source
    }
    fn example(_language: String) -> ExamplePair {
        ExamplePair {
            old: "<!DOCTYPE html>\n<html>\n<head>\n  <title>My Page</title>\n</head>\n<body>\n  <h1>Hello World</h1>\n  <p>Welcome to my site.</p>\n</body>\n</html>\n".to_string(),
            new: "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"UTF-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  <title>My Page</title>\n</head>\n<body>\n  <header>\n    <h1>Hello World</h1>\n  </header>\n  <main>\n    <p>Welcome to my site.</p>\n  </main>\n</body>\n</html>\n".to_string(),
        }
    }
    fn process(input: String, _language: String, _filename: String) -> String {
        process_impl(&input)
    }
    fn trivia_node_types() -> Vec<String> {
        TRIVIA.iter().map(|s| s.to_string()).collect()
    }
    fn language_ids() -> Vec<String> {
        vec!["html".to_string()]
    }
    fn language_info() -> Vec<LanguageInfoRecord> {
        language_info_for(Self::language_ids())
    }
    fn priority() -> i32 {
        0
    }
}

export!(HtmlParser);

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn compliance_process(source: &str) -> String {
        HtmlParser::process(source.to_string(), "html".to_string(), String::new())
    }

    fn compliance_detect(filename: &str, content: &str) -> String {
        HtmlParser::detect_language(filename.to_string(), content.to_string())
    }

    intentumdiff_plugin_sdk::plugin_compliance_tests! {
        process: compliance_process,
        detect_fn: compliance_detect,
        detect_cases: [
            ("example.html", "", "html"),
            ("example.htm", "", "html"),
            ("example.xhtml", "", "html"),
            ("INDEX.HTML", "", "html"),
            ("notes.unrecognised-extension", "", ""),
        ],
        grammar_id: "html",
        language_ids: ["html"],
        samples: [
            &HtmlParser::example("html".to_string()).old,
            &HtmlParser::example("html".to_string()).new,
        ],
        exported_grammar_id: HtmlParser::grammar_id,
        exported_language_ids: HtmlParser::language_ids,
    }
    use crate::exports::intentdiff::plugin::parser::Guest;
    use intentumdiff_plugin_sdk::testing as t;

    #[test]
    fn grammar_id_nonempty() {
        assert!(!HtmlParser::grammar_id().is_empty());
    }

    #[test]
    fn language_ids_contain_grammar_id() {
        let gid = HtmlParser::grammar_id();
        let ids = HtmlParser::language_ids();
        assert!(
            ids.contains(&gid),
            "language_ids {:?} must contain {:?}",
            ids,
            gid
        );
    }

    #[test]
    fn detect_language_html() {
        assert_eq!(
            HtmlParser::detect_language("index.html".to_string(), "".to_string()),
            "html"
        );
    }

    #[test]
    fn detect_language_htm() {
        assert_eq!(
            HtmlParser::detect_language("page.htm".to_string(), "".to_string()),
            "html"
        );
    }

    #[test]
    fn detect_language_xhtml() {
        assert_eq!(
            HtmlParser::detect_language("app.xhtml".to_string(), "".to_string()),
            "html"
        );
    }

    #[test]
    fn detect_language_unknown() {
        let r = HtmlParser::detect_language("main.py".to_string(), "".to_string());
        assert_eq!(r.as_str(), "");
    }

    #[test]
    fn process_impl_empty_returns_valid_json() {
        let out = process_impl("");
        t::assert_valid_json(&out, "process(empty)");
    }

    #[test]
    fn process_impl_whitespace_returns_valid_json() {
        let out = process_impl("   \n  ");
        t::assert_valid_json(&out, "process(whitespace)");
    }

    /// The grammar puts the text after a `<br>` into it.
    #[test]
    fn content_after_a_void_element_is_not_inside_it() {
        fn outline(node: &SemanticNode) -> String {
            let children: Vec<String> = node.children.iter().map(outline).collect();
            let at = &node.position;
            format!("{} {}:{}-{}:{} [{}]", node.label, at.start_line, at.start_col, at.end_line, at.end_col, children.join(", "))
        }
        let read = |source: &str| {
            let root = normalize_cst(&parse_source(source).unwrap());
            let tree = convert(&root, "0", &mut std::collections::HashMap::new()).unwrap();
            (outline(&tree), tree.structural_hash)
        };
        let (tree, _) = read("<div>a<br>b<IMG>c</div>\n");
        assert_eq!(
            tree,
            "document 0:0-1:0 [div 0:0-0:23 [div 0:0-0:5 [], br 0:6-0:10 [br 0:6-0:10 []], img 0:11-0:16 [img 0:11-0:16 []]]]"
        );
        for (bare, closed) in [
            ("<div>a<br>b</div>\n", "<div>a<br/>b</div>\n"),
            ("<p>a<br>b <i>c</i> d<br>\ne</p>\n", "<p>a<br />b <i>c</i> d<br/>\ne</p>\n"),
            ("<br>\na\n", "<br/>\na\n"),
        ] {
            assert_eq!(read(bare).1, read(closed).1, "{bare}");
        }
        assert_ne!(read("<div>a<br>b</div>").1, read("<div>ab<br></div>").1);
    }

    #[test]
    fn void_element_self_closing_and_bare_produce_same_hash() {
        let bare = parse_source("<br>\n").unwrap();
        let self_closing = parse_source("<br />\n").unwrap();
        let bare_norm = normalize_cst(&bare);
        let sc_norm = normalize_cst(&self_closing);
        let bare_hash = structural_hash_with_memo(&bare_norm, &mut std::collections::HashMap::new());
        let sc_hash = structural_hash_with_memo(&sc_norm, &mut std::collections::HashMap::new());
        assert_eq!(bare_hash, sc_hash, "void element <br> and <br/> must hash identically");
    }

    #[test]
    fn void_element_hr_self_closing_and_bare_produce_same_hash() {
        let bare = parse_source("<hr>\n").unwrap();
        let self_closing = parse_source("<hr/>\n").unwrap();
        let bare_hash = structural_hash_with_memo(
            &normalize_cst(&bare),
            &mut std::collections::HashMap::new(),
        );
        let sc_hash = structural_hash_with_memo(
            &normalize_cst(&self_closing),
            &mut std::collections::HashMap::new(),
        );
        assert_eq!(bare_hash, sc_hash);
    }

    #[test]
    fn boolean_attribute_value_variants_produce_same_hash() {
        let with_value = parse_source(r#"<input disabled="disabled">"#).unwrap();
        let bare = parse_source("<input disabled>").unwrap();
        let empty = parse_source(r#"<input disabled="">"#).unwrap();

        let h1 = structural_hash_with_memo(
            &normalize_cst(&with_value),
            &mut std::collections::HashMap::new(),
        );
        let h2 = structural_hash_with_memo(
            &normalize_cst(&bare),
            &mut std::collections::HashMap::new(),
        );
        let h3 = structural_hash_with_memo(
            &normalize_cst(&empty),
            &mut std::collections::HashMap::new(),
        );
        assert_eq!(h1, h2, "disabled='disabled' must equal disabled");
        assert_eq!(h1, h3, "disabled='disabled' must equal disabled=''");
    }

    fn tree(source: &str) -> serde_json::Value {
        serde_json::from_str(&process_impl(source)).unwrap()
    }

    #[test]
    fn tag_name_case_and_attribute_order_do_not_change_the_hash() {
        for (a, b) in [
            ("<p>a</p>\n", "<P>a</P>\n"),
            ("<p>a<b>x</b></p>\n", "<p>a<B>x</b></p>\n"),
            ("<a><p></a></p>\n", "<A><P></A></p>\n"),
            (r#"<b a="1" c="2">x</b>"#, r#"<b c="2" a="1">x</b>"#),
            (r#"<input a=1 disabled C="2"/>"#, r#"<input C="2" disabled a=1>"#),
            // The quote is never closed, so the tag has no end.
            (r#"<img b="1" a="2" c="><p>x</p>"#, r#"<img a="2" b="1" c="><p>x</p>"#),
        ] {
            assert_eq!(tree(a)["structural_hash"], tree(b)["structural_hash"], "{a:?} and {b:?}");
        }
        // SVG names keep the capitals that readers know.
        for source in ["<svg><linearGradient></linearGradient></svg>", "<SVG><LINEARGRADIENT></LINEARGRADIENT></SVG>"] {
            assert_eq!(tree(source)["children"][0]["children"][1]["label"], "linearGradient");
        }
        // The first of two attributes with one name counts.
        assert_ne!(
            tree(r#"<b a="1" a="2">x</b>"#)["structural_hash"],
            tree(r#"<b a="2" a="1">x</b>"#)["structural_hash"]
        );
        // The position is still that of the attribute in the source.
        let tag = &tree(r#"<b c="2" a="1">x</b>"#)["children"][0]["children"][0];
        assert_eq!(tag["children"][0]["position"]["start_col"], 9, "{tag}");
    }

    #[test]
    fn an_unclosed_script_or_style_is_an_element() {
        for (source, element, parent, end) in [
            ("<p>a</p>\n<script src=\"a.js\">\n", "script_element", 1, (2, 0)),
            ("<STYLE media=\"a\">x", "style_element", 0, (0, 18)),
        ] {
            let tree = tree(source);
            let node = &tree["children"][parent];
            assert_eq!(node["node_type"], element, "{tree}");
            assert_eq!(node["children"][0]["children"][0]["node_type"], "attribute", "{tree}");
            let position = &node["position"];
            assert_eq!(position["start_col"], 0, "{tree}");
            assert_eq!((position["end_line"].as_u64(), position["end_col"].as_u64()), (Some(end.0), Some(end.1)));
        }
    }

    #[test]
    fn what_the_grammar_could_not_place_is_kept() {
        let hash = |source: &str| tree(source)["structural_hash"].clone();
        assert_ne!(hash("<div id=\"a\"><style>x\n"), hash("<div id=\"b\"><style>x\n"));
        let tree = tree("<div id=\"a\"><style>x\n");
        assert_eq!(tree["children"][0]["node_type"], "start_tag", "{tree}");
        assert_eq!(tree["children"][0]["label"], "div", "{tree}");
    }

    #[test]
    fn non_void_self_closing_element_keeps_node_type() {
        let root = parse_source("<div/>").unwrap();
        let normalized = normalize_cst(&root);
        let tag = normalized
            .walk()
            .find(|n| n.node_type == "self_closing_tag" || n.node_type == "start_tag");
        assert!(tag.is_some(), "div should have a tag child");
        assert_eq!(
            tag.unwrap().node_type, "self_closing_tag",
            "non-void self-closing elements must keep their node type"
        );
    }
}
