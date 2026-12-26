//! Definitions and identifier references of one file.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use tree_sitter::Node;

use super::syntax::Lang;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Def {
    pub name: String,
    pub line: usize,
    /// The source line that declares it, trimmed.
    pub signature: String,
}

pub(super) fn extract(lang: Lang, source: &str) -> (Vec<Def>, BTreeSet<String>) {
    let mut defs = Vec::new();
    let mut refs = BTreeSet::new();
    let Some(tree) = lang.parse(source) else {
        return (defs, refs);
    };
    let lines: Vec<&str> = source.lines().collect();
    let mut stack = vec![tree.root_node()];
    let mut definition_names = BTreeSet::new();
    while let Some(node) = stack.pop() {
        if let Some(name) = definition_name(lang, node)
            && let Some(text) = source.get(name.byte_range())
            && (node.kind() != "assignment" || !text.chars().any(char::is_lowercase))
        {
            definition_names.insert(name.start_byte());
            let row = name.start_position().row;
            let line = lines
                .get(row)
                .map_or("", |l| l.trim())
                .trim_end_matches(['{', ' ', ':']);
            defs.push(Def {
                name: text.to_string(),
                line: row + 1,
                signature: line.chars().take(160).collect(),
            });
        }
        // A parent is visited before its name child, so definitions never count as references.
        if node.kind().ends_with("identifier")
            && node.child_count() == 0
            && !definition_names.contains(&node.start_byte())
            && let Some(text) = source.get(node.byte_range())
            && text.len() > 2
        {
            refs.insert(text.to_string());
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    (defs, refs)
}

fn definition_name(lang: Lang, node: Node) -> Option<Node> {
    let named = match lang {
        Lang::Rust => matches!(
            node.kind(),
            "function_item"
                | "function_signature_item"
                | "struct_item"
                | "enum_item"
                | "union_item"
                | "trait_item"
                | "type_item"
                | "const_item"
                | "static_item"
                | "macro_definition"
        ),
        Lang::Python => {
            if node.kind() == "assignment" {
                // Module-level names; `extract` keeps only the UPPER_CASE ones.
                let top = node
                    .parent()
                    .and_then(|p| p.parent())
                    .is_some_and(|p| p.kind() == "module");
                return node
                    .child_by_field_name("left")
                    .filter(|l| top && l.kind() == "identifier");
            }
            matches!(node.kind(), "function_definition" | "class_definition")
        }
        Lang::Js | Lang::Ts | Lang::Tsx => {
            if node.kind() == "variable_declarator" {
                let top = node
                    .parent()
                    .and_then(|p| p.parent())
                    .is_some_and(|p| matches!(p.kind(), "program" | "export_statement"));
                return node
                    .child_by_field_name("name")
                    .filter(|n| top && n.kind() == "identifier");
            }
            matches!(
                node.kind(),
                "function_declaration"
                    | "generator_function_declaration"
                    | "function_signature"
                    | "class_declaration"
                    | "abstract_class_declaration"
                    | "method_definition"
                    | "method_signature"
                    | "interface_declaration"
                    | "type_alias_declaration"
                    | "enum_declaration"
            )
        }
        Lang::Go => matches!(
            node.kind(),
            "function_declaration" | "method_declaration" | "type_spec" | "const_spec"
        ),
    };
    if named {
        node.child_by_field_name("name")
    } else {
        None
    }
}
