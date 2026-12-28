//! Tree-sitter parsing, shared by the graph and the syntax rung.

use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

/// Most errors reported for one file.
pub(crate) const MAX_ERRORS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// 1-based.
    pub line: usize,
    pub column: usize,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Lang {
    Rust,
    Python,
    Js,
    Ts,
    Tsx,
    Go,
}

impl Lang {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        Some(match path.extension()?.to_str()? {
            "rs" => Self::Rust,
            "py" | "pyi" => Self::Python,
            "js" | "jsx" | "mjs" | "cjs" => Self::Js,
            "ts" | "mts" | "cts" => Self::Ts,
            "tsx" => Self::Tsx,
            "go" => Self::Go,
            _ => return None,
        })
    }

    pub(crate) fn parse(self, source: &str) -> Option<Tree> {
        let language = match self {
            Self::Rust => tree_sitter_rust::LANGUAGE,
            Self::Python => tree_sitter_python::LANGUAGE,
            Self::Js => tree_sitter_javascript::LANGUAGE,
            Self::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
            Self::Go => tree_sitter_go::LANGUAGE,
        };
        let mut parser = Parser::new();
        parser.set_language(&language.into()).ok()?;
        parser.parse(source, None)
    }
}

/// `None` when the language is not supported. An empty list means it parses.
pub fn check(path: &Path, source: &str) -> Option<Vec<SyntaxError>> {
    let tree = Lang::of(path)?.parse(source)?;
    let mut errors = Vec::new();
    // Explicit stack: deeply nested input must not overflow.
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if errors.len() == MAX_ERRORS {
            break;
        }
        if node.is_missing() {
            errors.push(error_at(node, source, format!("missing `{}`", node.kind())));
        } else if node.is_error() {
            let text = source.get(node.byte_range()).unwrap_or("");
            let near: String = text.lines().next().unwrap_or("").chars().take(40).collect();
            errors.push(error_at(
                node,
                source,
                format!("syntax error near `{near}`"),
            ));
        } else if node.has_error() {
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
        }
    }
    Some(errors)
}

fn error_at(node: Node, source: &str, message: String) -> SyntaxError {
    let start = node.start_byte();
    let line_start = start.saturating_sub(node.start_position().column);
    let column = source
        .get(line_start..start)
        .map_or(0, |s| s.chars().count())
        + 1;
    SyntaxError {
        line: node.start_position().row + 1,
        column,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_and_broken_sources_in_every_language() {
        let cases = [
            ("a.rs", "fn a() {}\n", "fn a( {\n"),
            ("a.py", "def a():\n    pass\n", "def a(:\n"),
            ("a.js", "function a() {}\n", "function a( {\n"),
            ("a.jsx", "const a = <div/>;\n", "const a = <div>;\n"),
            ("a.ts", "const a: number = 1;\n", "const a: = ;\n"),
            ("a.tsx", "const a = <p>x</p>;\n", "const a = <p>;\n"),
            ("a.go", "package a\nfunc a() {}\n", "package a\nfunc a( {\n"),
        ];
        for (name, good, bad) in cases {
            assert_eq!(check(Path::new(name), good), Some(vec![]), "{name}");
            assert!(!check(Path::new(name), bad).unwrap().is_empty(), "{name}");
        }
        assert_eq!(check(Path::new("a.md"), "("), None);
    }

    #[test]
    fn positions_are_one_based_and_bounded() {
        let errors = check(Path::new("a.py"), "x = 1\ny = )\n").unwrap();
        assert_eq!(errors[0].line, 2);
        assert!(errors[0].column >= 1);
        let many = "let = ;\n".repeat(200);
        assert!(check(Path::new("a.js"), &many).unwrap().len() <= MAX_ERRORS);
    }
}
