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
/// Return a unique Rust constant's literal value and its 1-based source line.
/// Never evaluate expressions, expand macros, or resolve duplicate names by order.
pub fn rust_integer_constant(source: &str, name: &str) -> Option<(String, usize)> {
    let mut parser = Parser::new();
    parser.set_language(&grammar("rs")?).ok()?;
    let tree = parser.parse(source, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut stack = vec![tree.root_node()];
    let mut result = None;
    while let Some(node) = stack.pop() {
        if node.kind() == "const_item"
            && node
                .child_by_field_name("name")?
                .utf8_text(source.as_bytes())
                .ok()?
                == name
        {
            if result.is_some() {
                return None;
            }
            let value = node.child_by_field_name("value")?;
            let literal = value.utf8_text(source.as_bytes()).ok()?;
            let negative = literal.starts_with('-');
            if !(value.kind() == "integer_literal"
                || negative
                    && value.kind() == "unary_expression"
                    && value.named_child(0)?.kind() == "integer_literal")
            {
                return None;
            }
            let raw = literal.trim_start_matches('-').replace('_', "");
            let (base, digits) = if let Some(s) = raw.strip_prefix("0x") {
                (16, s)
            } else if let Some(s) = raw.strip_prefix("0o") {
                (8, s)
            } else if let Some(s) = raw.strip_prefix("0b") {
                (2, s)
            } else {
                (10, raw.as_str())
            };
            let n = u128::from_str_radix(digits, base).ok()?;
            let text = if negative && n != 0 {
                format!("-{n}")
            } else {
                n.to_string()
            };
            result = Some((text, value.start_position().row + 1));
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    result
}

#[test]
fn literal_constants_require_one_declaration_and_no_computation() {
    let source = "// const COST:u32=7;\nfn run(){ const COST:u32=0x1_ff; }";
    assert_eq!(
        rust_integer_constant(source, "COST"),
        Some(("511".into(), 2))
    );
    assert_eq!(
        rust_integer_constant("const N:i64=-1_024;", "N"),
        Some(("-1024".into(), 1))
    );
    for text in [
        "const N:u32=2+3;",
        "const N:u8=1; mod a{const N:u8=2;}",
        "// const N:u32=37;",
        "const N:u32=1; fn bad(",
        "const N:&str=\"8\";",
    ] {
        assert!(rust_integer_constant(text, "N").is_none(), "{text}");
    }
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
#[derive(Default)]
pub struct Outline {
    /// Static module references, kept separate from truncated display rows.
    pub modules: Vec<String>,
    pub imports: Vec<String>,
    pub definitions: Vec<String>,
    pub exports: Vec<String>,
}

fn exported(ext: &str, n: tree_sitter::Node<'_>, name: &str, source: &str) -> bool {
    let Some(parent) = n.parent() else {
        return false;
    };
    match ext {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
            let statement = if n.kind() == "variable_declarator" {
                parent.parent()
            } else {
                Some(parent)
            };
            statement.is_some_and(|p| {
                p.kind() == "export_statement" && p.parent().is_some_and(|r| r.kind() == "program")
            })
        }
        "go" => {
            let top = if n.kind() == "type_spec" {
                parent.parent()
            } else {
                Some(parent)
            };
            top.is_some_and(|p| p.kind() == "source_file") && name.starts_with(char::is_uppercase)
        }
        "py" => {
            !name.starts_with('_')
                && (parent.kind() == "module"
                    || parent.kind() == "decorated_definition"
                        && parent.parent().is_some_and(|r| r.kind() == "module"))
        }
        "rs" => {
            parent.kind() == "source_file"
                && n.named_child(0).is_some_and(|v| {
                    v.kind() == "visibility_modifier" && v.utf8_text(source.as_bytes()) == Ok("pub")
                })
        }
        _ => true,
    }
}

pub fn outline(path: &Path, source: &str, imports: bool) -> Result<Vec<String>> {
    let data = index_source(path, source)?;
    Ok(if imports {
        data.imports
    } else {
        data.definitions
    })
}

/// Produce the repository map and local lookup index in one parse.
pub fn index_source(path: &Path, source: &str) -> Result<Outline> {
    let mut result = Outline::default();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let Some(lang) = grammar(ext) else {
        static IMPORT: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
            std::sync::LazyLock::new(|| {
                regex::Regex::new(r"^\s*(import|use|include|require|from)\b")
            });
        static ITEM: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
            std::sync::LazyLock::new(|| {
                regex::Regex::new(
                    r"^\s*(pub |export )?(class|fn|function|def|struct|enum|interface|type|func)\b",
                )
            });
        for (re, target) in [
            (&IMPORT, &mut result.imports),
            (&ITEM, &mut result.definitions),
        ] {
            let re = re.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
            for (i, line) in source
                .lines()
                .enumerate()
                .filter(|(_, line)| re.is_match(line))
                .take(250)
            {
                target.push(format!(
                    "{} {}",
                    i + 1,
                    line.chars().take(160).collect::<String>()
                ));
            }
        }
        result.exports = result.definitions.clone();
        return Ok(result);
    };
    let mut parser = Parser::new();
    parser.set_language(&lang)?;
    let tree = parser.parse(source, None).context("parse interrupted")?;
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if result.modules.len() < 250 {
            // Keep only literal, bounded references the local index can resolve.
            let field = match kind {
                "import_statement" | "export_statement" => n.child_by_field_name("source"),
                "import_from_statement" => n.child_by_field_name("module_name"),
                "mod_item"
                    if n.child_by_field_name("body").is_none()
                        && n.parent().is_some_and(|p| p.kind() == "source_file") =>
                {
                    n.child_by_field_name("name")
                }
                _ => None,
            };
            if let Some(field) = field.filter(|n| !n.has_error() && n.byte_range().len() <= 512) {
                let value = field
                    .utf8_text(source.as_bytes())?
                    .trim_matches(['\'', '"']);
                if ext == "rs" || value.starts_with('.') {
                    result.modules.push(value.to_owned());
                }
            }
        }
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
            || matches!(kind, "variable_declarator" | "type_spec");
        if is_import && result.imports.len() < 250
            || !is_import
                && is_item
                && n.child_by_field_name("name").is_some()
                && (result.definitions.len() < 250 || result.exports.len() < 250)
        {
            let selected = n.child_by_field_name("name").unwrap_or(n);
            let text = selected
                .utf8_text(source.as_bytes())?
                .chars()
                .take(200)
                .collect::<String>();
            let row = format!("{} {kind} {text}", n.start_position().row + 1);
            if is_import {
                result.imports.push(row);
            } else {
                if result.exports.len() < 250 && exported(ext, n, &text, source) {
                    result.exports.push(row.clone());
                }
                if result.definitions.len() < 250 {
                    result.definitions.push(row);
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
/// Extra candidate spellings for command denials. These never produce a grant.
/// Walk syntax instead of splitting quoted text on pipes, spaces or semicolons.
pub fn shell_commands(source: &str) -> Result<Vec<Vec<String>>> {
    anyhow::ensure!(source.len() <= 128 * 1024, "command is too large");
    let mut parser = Parser::new();
    parser.set_language(&grammar("sh").context("missing shell grammar")?)?;
    let tree = parser
        .parse(source, None)
        .context("shell parse interrupted")?;
    let mut commands = Vec::new();
    let mut nodes = vec![tree.root_node()];
    let mut total = 0usize;
    while let Some(node) = nodes.pop() {
        if node.kind() == "command"
            && let Some(name) = node.child_by_field_name("name")
        {
            let mut cursor = node.walk();
            let mut words = Vec::new();
            for part in
                std::iter::once(name).chain(node.children_by_field_name("argument", &mut cursor))
            {
                let raw = part.utf8_text(source.as_bytes())?;
                total += raw.len();
                anyhow::ensure!(
                    total <= 256 * 1024 && commands.len() < 1024,
                    "too many command terms"
                );
                let word = raw
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(raw);
                words.push(word.to_owned());
            }
            commands.push(words);
        }
        for i in (0..node.named_child_count()).rev() {
            if let Some(n) = node.named_child(i) {
                nodes.push(n);
            }
        }
    }
    Ok(commands)
}
#[test]
fn native_shell_grammar_distinguishes_commands_and_quoted_arguments() -> Result<()> {
    let commands = shell_commands("echo 'hello && world' && /usr/bin/git status --short | cat")?;
    assert_eq!(commands.len(), 3);
    assert_eq!(commands[0], ["echo", "hello && world"]);
    assert_eq!(commands[1], ["/usr/bin/git", "status", "--short"]);
    assert_eq!(commands[2], ["cat"]);
    assert_eq!(
        shell_commands("MODE=test npm test\nnpm run build")?[1],
        ["npm", "run", "build"]
    );
    assert!(shell_commands(&"x".repeat(128 * 1024 + 1)).is_err());
    Ok(())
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
