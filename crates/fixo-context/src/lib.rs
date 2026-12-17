//! Native source inspection. Construct a parser per request so grammar state never leaks.
pub mod tokens;
use anyhow::{Context, Result};
use std::path::Path;
use tree_sitter::{Language, Parser};

fn grammar(ext: &str) -> Option<Language> {
    Some(match ext {
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "jsx" | "cjs" | "mjs" => tree_sitter_javascript::LANGUAGE.into(),
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "py" => tree_sitter_python::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "sh" | "bash" => tree_sitter_bash::LANGUAGE.into(),
        _ => return None,
    })
}
/// Start positions for language server requests use UTF-16 code units.
/// Tree-sitter reports byte offsets, including for names after non-ASCII text.
pub fn declarations(path: &Path, source: &str) -> Result<Vec<(String, u32, u32)>> {
    let Some(lang) = grammar(
        path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default(),
    ) else {
        return Ok(vec![]);
    };
    let mut parser = Parser::new();
    parser.set_language(&lang)?;
    let tree = parser.parse(source, None).context("parse interrupted")?;
    let mut result = vec![];
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if let Some(name) = n.child_by_field_name("name")
            && matches!(
                n.kind(),
                "class_definition"
                    | "function_definition"
                    | "function_item"
                    | "struct_item"
                    | "trait_item"
                    | "type_item"
                    | "function_declaration"
                    | "class_declaration"
                    | "enum_item"
                    | "method_declaration"
                    | "interface_declaration"
                    | "type_spec"
                    | "variable_declarator"
                    | "type_alias_declaration"
            )
        {
            let pos = name.start_position();
            let text = name.utf8_text(source.as_bytes())?;
            if text.len() <= 120 && !text.chars().any(char::is_whitespace) {
                let prefix = &source[name.start_byte() - pos.column..name.start_byte()];
                result.push((
                    text.to_owned(),
                    pos.row as u32,
                    prefix.encode_utf16().count() as u32,
                ));
                if result.len() == 4 {
                    break;
                }
            }
        }
        for idx in (0..n.named_child_count()).rev() {
            if let Some(c) = n.named_child(idx) {
                stack.push(c)
            }
        }
    }
    Ok(result)
}
#[test]
fn declaration_offsets_use_utf16() -> Result<()> {
    let items = declarations(Path::new("lib.rs"), "/*🙂*/ fn hello() {}\nfn next() {}")?;
    assert_eq!(items, [("hello".into(), 0, 10), ("next".into(), 1, 3)]);
    Ok(())
}
pub fn outline(path: &Path, source: &str, imports: bool) -> Result<Vec<String>> {
    let mut result = vec![];
    let Some(lang) = grammar(
        path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default(),
    ) else {
        let re = regex::Regex::new(if imports {
            r"^\s*(import|use|include|require|from)\b"
        } else {
            r"^\s*(pub |export )?(class|fn|function|def|struct|enum|interface|type|func)\b"
        })?;
        for (i, line) in source
            .lines()
            .enumerate()
            .filter(|(_, l)| re.is_match(l))
            .take(250)
        {
            result.push(format!(
                "{} {}",
                i + 1,
                line.chars().take(160).collect::<String>()
            ))
        }
        return Ok(result);
    };
    let mut parser = Parser::new();
    parser.set_language(&lang)?;
    let tree = parser.parse(source, None).context("parse interrupted")?;
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        let is_import = matches!(
            kind,
            "use_declaration"
                | "import_declaration"
                | "import_statement"
                | "import_from_statement"
                | "extern_crate_declaration"
        );
        let is_item = kind.ends_with("_definition")
            || kind.ends_with("_declaration")
            || kind.ends_with("_item")
            || kind == "variable_declarator";
        if imports && is_import
            || !imports && is_item && !is_import && n.child_by_field_name("name").is_some()
        {
            let selected = n.child_by_field_name("name").unwrap_or(n);
            let text = selected
                .utf8_text(source.as_bytes())?
                .chars()
                .take(200)
                .collect::<String>();
            result.push(format!("{} {kind} {text}", n.start_position().row + 1));
            if result.len() == 250 {
                break;
            }
        }
        for idx in (0..n.named_child_count()).rev() {
            if let Some(c) = n.named_child(idx) {
                stack.push(c)
            }
        }
    }
    Ok(result)
}
#[test]
fn native_grammars_load() -> Result<()> {
    for ext in ["ts", "tsx", "js", "go", "rs", "py", "sh"] {
        let mut p = Parser::new();
        p.set_language(&grammar(ext).context("missing grammar")?)?;
    }
    let source = "use std::io;\npub fn hello() {}";
    assert!(outline(Path::new("src.rs"), source, false)?[0].contains("hello"));
    assert!(outline(Path::new("src.rs"), source, true)?[0].contains("std::io"));
    Ok(())
}
pub fn check_syntax(path: &Path, source: &str) -> Result<Option<String>> {
    let Some(lang) = grammar(
        path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default(),
    ) else {
        return Ok(None);
    };
    let mut parser = Parser::new();
    parser.set_language(&lang)?;
    let tree = parser.parse(source, None).context("parse interrupted")?;
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.is_missing() || node.is_error() {
            let p = node.start_position();
            return Ok(Some(format!(
                "{}:{}:{}  unexpected or missing {}",
                path.display(),
                p.row + 1,
                p.column + 1,
                node.kind()
            )));
        }
        if node.has_error() {
            for n in (0..node.child_count()).rev() {
                if let Some(child) = node.child(n) {
                    stack.push(child)
                }
            }
        }
    }
    Ok(None)
}
#[cfg(test)]
#[test]
fn syntax_preflight_understands_strings_and_comments() -> Result<()> {
    let path = Path::new("file.ts");
    for source in [
        "const x = 4;",
        "function f(){return '{';}",
        "/* ( { */ const x = 1;",
    ] {
        assert!(check_syntax(path, source)?.is_none(), "{source}")
    }
    for source in ["function f(){", "f(", "const x = 'open", "/* unclosed"] {
        assert!(check_syntax(path, source)?.is_some(), "{source}")
    }
    Ok(())
}
