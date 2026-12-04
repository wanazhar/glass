//! Syntax-based test selection. Dynamic test names deliberately have no target.
use crate::development::{TextPosition, editor::text_position_offset};
use tree_sitter::{Node, Parser};

fn parse(path: &str, source: &str) -> Option<tree_sitter::Tree> {
    if source.len() > 2 * 1024 * 1024 {
        return None;
    }
    let python = path.ends_with(".py");
    let language = if python {
        tree_sitter_python::LANGUAGE.into()
    } else if path.ends_with(".tsx") {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    } else if path.ends_with(".ts") {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    } else if [".js", ".jsx", ".mjs", ".cjs"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
    {
        tree_sitter_javascript::LANGUAGE.into()
    } else {
        return None;
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    parser.parse(source, None)
}

pub(crate) fn script_test_at(path: &str, source: &str, position: TextPosition) -> Option<String> {
    let tree = parse(path, source)?;
    at(path, source, position, &tree)
}
fn at(
    path: &str,
    source: &str,
    position: TextPosition,
    tree: &tree_sitter::Tree,
) -> Option<String> {
    let python = path.ends_with(".py");
    let offset = text_position_offset(source, position)?;
    let line_start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    let line = source[line_start..].split('\n').next()?;
    let offset = offset.max(line_start + line.len() - line.trim_start().len());
    let mut node = tree
        .root_node()
        .named_descendant_for_byte_range(offset, offset)?;
    let target = if python {
        while node.kind() != "function_definition" {
            if node.kind() == "decorated_definition" {
                node = node.child_by_field_name("definition")?;
            } else {
                node = node.parent()?;
            }
        }
        let name = node
            .child_by_field_name("name")?
            .utf8_text(source.as_bytes())
            .ok()?;
        if !name.starts_with("test_") {
            return None;
        }
        let mut names = vec![name.to_owned()];
        while let Some(parent) = node.parent() {
            node = parent;
            if node.kind() == "function_definition" {
                return None;
            }
            if node.kind() == "class_definition" {
                let name = node
                    .child_by_field_name("name")?
                    .utf8_text(source.as_bytes())
                    .ok()?;
                if !name.starts_with("Test") {
                    return None;
                }
                names.push(name.to_owned());
            }
        }
        names.reverse();
        names.join("::")
    } else {
        let mut names = Vec::new();
        let mut found = false;
        loop {
            if node.kind() == "call_expression"
                && let Some((kind, each)) = callee(node.child_by_field_name("function")?, source)
            {
                if matches!(kind, "it" | "test") && !found {
                    if let Some(name) = test_name(node, source, each) {
                        names.push(name);
                        found = true;
                    }
                } else if kind == "describe" && found {
                    names.push(test_name(node, source, each)?);
                }
            }
            let Some(parent) = node.parent() else { break };
            node = parent;
        }
        if !found {
            return None;
        }
        names.reverse();
        format!("^{}$", names.join("(?: > | )"))
    };
    let filter = format!("{path}::{target}");
    (filter.len() <= 256 && !filter.chars().any(char::is_control)).then_some(filter)
}

/// Parse a script once and index literal test declarations in source order.
pub(super) fn cases(path: &str, source: &str) -> Vec<(String, u32)> {
    let Some(tree) = parse(path, source) else {
        return Vec::new();
    };
    let mut stack = vec![tree.root_node()];
    let mut result = Vec::new();
    let mut visited = 0;
    while let Some(node) = stack.pop() {
        visited += 1;
        if visited > 200_000 || result.len() >= 4097 {
            break;
        }
        if node.kind() == "call_expression"
            && node
                .child_by_field_name("function")
                .and_then(|n| callee(n, source))
                .is_some_and(|(kind, _)| matches!(kind, "it" | "test"))
            && let Some(position) =
                crate::development::editor::text_position_at_offset(source, node.start_byte())
            && let Some(filter) = at(path, source, position, &tree)
        {
            result.push((filter, position.line));
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    result.sort_by_key(|r| r.1);
    result.dedup_by(|a, b| a.0 == b.0);
    result
}

fn callee<'a>(node: Node<'_>, source: &'a str) -> Option<(&'a str, bool)> {
    match node.kind() {
        "identifier" => {
            let name = node.utf8_text(source.as_bytes()).ok()?;
            matches!(name, "it" | "test" | "describe").then_some((name, false))
        }
        "call_expression" => callee(node.child_by_field_name("function")?, source),
        "member_expression" => {
            let property = node
                .child_by_field_name("property")?
                .utf8_text(source.as_bytes())
                .ok()?;
            if !matches!(property, "each" | "only" | "skip" | "concurrent" | "todo") {
                return None;
            }
            let (name, each) = callee(node.child_by_field_name("object")?, source)?;
            Some((name, each || property == "each"))
        }
        _ => None,
    }
}
fn test_name(node: Node<'_>, source: &str, each: bool) -> Option<String> {
    let args = node.child_by_field_name("arguments")?;
    let name = args.named_child(0)?;
    if !matches!(name.kind(), "string" | "template_string") {
        return None;
    }
    let raw = name.utf8_text(source.as_bytes()).ok()?;
    if raw.contains("${") {
        return None;
    }
    let mut text = String::new();
    let mut chars = raw.get(1..raw.len().checked_sub(1)?)?.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            if !matches!(escaped, '\\' | '\'' | '"' | '`') {
                return None;
            }
            text.push(escaped);
        } else {
            text.push(ch);
        }
    }
    if text.is_empty() {
        return None;
    }
    if !each {
        return Some(regex::escape(&text));
    }
    let placeholders = regex::Regex::new(r"%%|%[sidfjop#]|\$(?:#|[a-zA-Z_][a-zA-Z0-9_.]*)").ok()?;
    let mut result = String::new();
    let mut end = 0;
    for hit in placeholders.find_iter(&text) {
        result.push_str(&regex::escape(&text[end..hit.start()]));
        result.push_str(if hit.as_str() == "%%" { "%" } else { ".*" });
        end = hit.end();
    }
    result.push_str(&regex::escape(&text[end..]));
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn case_index_collects_nested_literal_names_once_and_skips_dynamic_names() {
        let source = "describe('suite', () => {\n test('first',()=>{});\n it('second',()=>{});\n test(name,()=>{});\n});";
        let rows = cases("sample.test.ts", source);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ("sample.test.ts::^suite(?: > | )first$".into(), 2));
        assert_eq!(
            rows[1],
            ("sample.test.ts::^suite(?: > | )second$".into(), 3)
        );
    }

    #[test]
    fn cursor_targets_python_classes_and_parameterized_javascript_without_guessing_dynamic_names() {
        let source = "class TestMath:\n    @pytest.mark.parametrize('x', [1, 2])\n    def test_add(self, x):\n        assert x > 0\n\ndef helper():\n    pass\n";
        assert_eq!(
            script_test_at(
                "tests/test_math.py",
                source,
                TextPosition { line: 4, column: 9 }
            )
            .as_deref(),
            Some("tests/test_math.py::TestMath::test_add")
        );
        assert!(
            script_test_at(
                "tests/test_math.py",
                source,
                TextPosition { line: 7, column: 5 }
            )
            .is_none()
        );
        let source = "describe('math [x]', () => {\n  test.each([1, 2])('adds %s', (x) => {\n    expect(x).toBe(x);\n  });\n});\n";
        let target =
            script_test_at("math.test.ts", source, TextPosition { line: 3, column: 5 }).unwrap();
        let (_, pattern) = target.split_once("::").unwrap();
        assert!(
            regex::Regex::new(pattern)
                .unwrap()
                .is_match("math [x] adds 2")
        );
        assert!(
            regex::Regex::new(pattern)
                .unwrap()
                .is_match("math [x] > adds 1")
        );
        assert!(!regex::Regex::new(pattern).unwrap().is_match("other adds 2"));
        assert!(
            script_test_at(
                "math.test.js",
                "test(dynamicName, () => { expect(1); });",
                TextPosition {
                    line: 1,
                    column: 30
                }
            )
            .is_none()
        );
        assert!(
            script_test_at(
                "math.test.js",
                "// test('fake', () => {});",
                TextPosition {
                    line: 1,
                    column: 10
                }
            )
            .is_none()
        );
    }
}
