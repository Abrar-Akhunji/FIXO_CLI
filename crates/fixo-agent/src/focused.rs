//! Narrow transformations for explicit instructions. Leave ambiguous prose alone.
use std::path::PathBuf;

pub(super) fn read_first(task: &str, edits: &[PathBuf]) -> Option<fixo_core::ToolCall> {
    let [path] = edits else { return None };
    let path = path.to_str()?;
    let lower = task.to_ascii_lowercase();
    if !task
        .split_whitespace()
        .any(|s| s.trim_matches(['`', '"', ',', '.', ';', ':']) == path)
        || ![
            "use read_file then ",
            "read_file first",
            "read_file before ",
            "read before editing",
            "read it first",
        ]
        .iter()
        .any(|s| lower.contains(s))
        || [
            "never read",
            "never use",
            "avoid using",
            "skip read",
            "do not open",
            "don't open",
            "do not send",
            "don't send",
            "don't read",
            "do not read",
            "do not use",
            "don't use",
            "without reading",
            "avoid read",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    Some(fixo_core::ToolCall {
        id: format!("call_{}", fixo_storage::new_id()),
        name: "read_file".into(),
        args: serde_json::json!({"path":path}),
    })
}

/// Read only the assertion a user explicitly cited in a test failure.
/// The caller still routes the read through the ordinary authorization path.
pub(super) fn cited_test(task: &str) -> Option<(&str, usize)> {
    let lower = task.to_ascii_lowercase();
    if !lower.contains("test")
        || !lower.contains("fail")
        || [
            "only read",
            "read only",
            "except ",
            "without ",
            "skip ",
            "ignore ",
            "avoid ",
            "never ",
            "don't ",
            "do not ",
            "must not ",
            "no other files",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let mut refs = task.split_whitespace().filter_map(|word| {
        let (path, n) = word
            .trim_matches(['`', '"', ',', '.', ';', '(', ')'])
            .rsplit_once(':')?;
        let line = n.parse::<usize>().ok()?;
        let file = std::path::Path::new(path);
        let name = file.file_name()?.to_str()?;
        let test = path
            .split('/')
            .any(|dir| matches!(dir, "test" | "tests" | "__tests__"))
            || name.contains(".test.")
            || name.contains(".spec.")
            || name.starts_with("test_")
            || name.ends_with("_test.go");
        (test
            && (1..=500_000).contains(&line)
            && fixo_workspace::allowed(file)
            && matches!(
                file.extension()?.to_str()?,
                "rs" | "py"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "go"
                    | "java"
                    | "rb"
                    | "cpp"
                    | "cs"
                    | "php"
            ))
        .then_some((path, line))
    });
    let first = refs.next()?;
    refs.next().is_none().then_some(first)
}

/// Locate a possible case mismatch without adding any source text to the
/// system prompt. This is a hint, never a proposed or automatic edit.
pub(super) fn literal_hint(messages: &[fixo_core::Message]) -> Option<usize> {
    use fixo_core::Message;
    let [
        ..,
        Message::Tool { text: target, .. },
        Message::Tool { text: test, .. },
    ] = messages
    else {
        return None;
    };
    if !test.contains("assert") || test.lines().count() != 1 {
        return None;
    }
    let mut tokens = test.split('"');
    let _ = tokens.next()?;
    let expected = tokens.next()?;
    let _ = tokens.next()?;
    if tokens.next().is_some()
        || !(2..=64).contains(&expected.len())
        || !expected
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let mut candidates = target.lines().enumerate().filter(|(_, line)| {
        let line = line.trim_start();
        !line.starts_with("//")
            && !line.starts_with('#')
            && line
                .split('"')
                .skip(1)
                .step_by(2)
                .any(|s| s.eq_ignore_ascii_case(expected) && s != expected)
    });
    let (index, _) = candidates.next()?;
    candidates.next().is_none().then_some(index + 1)
}

#[test]
fn assertion_hint_requires_an_unambiguous_case_difference() {
    let hint = |s: &str| {
        literal_hint(&[
            fixo_core::Message::Tool {
                id: "1".into(),
                text: s.into(),
            },
            fixo_core::Message::Tool {
                id: "2".into(),
                text: "assert_eq!(status(), \"Ready\");".into(),
            },
        ])
    };
    assert_eq!(hint("// \"ready\"\nlet status = \"READY\";"), Some(2));
    assert_eq!(hint("let status = \"Ready\";"), None);
    assert_eq!(hint("foo(\"ready\")\nbar(\"READY\")"), None);
}
/// Limit deterministic answers to one explicitly named source and constant.
pub(super) fn constant_request(task: &str) -> Option<(&str, &str)> {
    let task = task.trim().trim_end_matches(['.', '?']);
    let task = task.strip_suffix(". Do not edit anything").unwrap_or(task);
    let mut parts = task.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("read") {
        return None;
    }
    let path = parts.next()?.trim_matches('`');
    if !path.ends_with(".rs")
        || !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"./_-".contains(&c))
    {
        return None;
    }
    let name = parts.next_back()?.trim_matches('`');
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return None;
    }
    let ask = parts.collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    let ask = ask.strip_prefix("and ")?;
    let ask = [
        "answer with ",
        "give ",
        "give me ",
        "return ",
        "output ",
        "reply with ",
    ]
    .iter()
    .find_map(|p| ask.strip_prefix(p))?;
    let ask = ask
        .strip_prefix("just ")
        .or_else(|| ask.strip_prefix("only "))?;
    let ask = ask.strip_prefix("the ").unwrap_or(ask);
    matches!(
        ask,
        "decimal integer assigned to"
            | "integer assigned to"
            | "number assigned to"
            | "integer value of"
            | "decimal value of"
    )
    .then_some((path, name))
}

pub(super) fn local_integer(
    tools: &mut fixo_tools::Tools,
    path: &str,
    name: &str,
) -> anyhow::Result<Option<(String, fixo_core::SourceReference)>> {
    use anyhow::ensure;
    tools.rules.check("read_file", path)?;
    tools.rules.check("extract_symbols", path)?;
    let file = std::path::Path::new(path);
    let source = tools.ws.inspect(file)?;
    ensure!(
        !fixo_telemetry::contains_private_key(&source),
        "file contains private key material"
    );
    let Some((answer, line)) = fixo_context::rust_integer_constant(&source, name) else {
        return Ok(None);
    };
    let visible = tools.execute(&fixo_core::ToolCall {
        id: "literal".into(),
        name: "read_file".into(),
        args: serde_json::json!({"path":path,"startLine":line,"endLine":line}),
    })?;
    ensure!(
        tools.inspected.contains(file) && tools.ws.current(file)? == source,
        "Could not verify the current source. Read the file again."
    );
    ensure!(
        fixo_telemetry::display_text(&visible) == visible
            && ![
                "TOKEN", "SECRET", "PASSWORD", "API_KEY", "PASSWD", "PIN_CODE"
            ]
            .iter()
            .any(|k| name.contains(k)),
        "Cannot display a protected value."
    );
    Ok(Some((
        answer,
        reference(path, line, visible.trim_end_matches(['\n', '\r'])),
    )))
}

pub(super) fn reference(path: &str, line: usize, text: &str) -> fixo_core::SourceReference {
    fixo_core::SourceReference {
        path: path.into(),
        line,
        line_digest: fixo_workspace::digest(text.as_bytes()),
    }
}

/// Refuse invented filenames in a summary made without browsing tools.
pub(super) fn summary(text: &str, sample: &str, path: &str) -> String {
    let formatted = three_lines(text);
    let sources = sample
        .split(|c: char| !c.is_alphanumeric() && !"/._-".contains(c))
        .map(|word| word.trim_matches('.'))
        .collect::<std::collections::HashSet<_>>();
    let mut lines = Vec::new();
    for line in formatted.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let ungrounded = line
            .split(|c: char| !c.is_alphanumeric() && !"/._-".contains(c))
            .any(|token| {
                let file = token.trim_matches('.').trim_start_matches('/');
                let Some((_, ext)) = file.rsplit_once('.') else {
                    return false;
                };
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "rs" | "md"
                        | "tsx"
                        | "ts"
                        | "js"
                        | "jsx"
                        | "py"
                        | "go"
                        | "json"
                        | "toml"
                        | "yaml"
                        | "yml"
                        | "sh"
                        | "java"
                        | "rb"
                        | "cpp"
                        | "c"
                        | "cs"
                        | "html"
                        | "css"
                        | "vue"
                        | "php"
                        | "sql"
                        | "lock"
                ) && !sources.contains(file)
            });
        if !ungrounded {
            lines.push(line.to_owned());
        }
        if lines.len() == 3 {
            break;
        }
    }
    if lines.len() < 3 && !lines.iter().any(|s| s.contains(path)) {
        lines.push(format!(
            "Start with `{path}` to inspect the implementation."
        ));
    }
    lines.join("\n")
}

#[test]
fn scoped_questions_and_summaries_reject_unseen_sources() {
    let q = "Read src/lib.rs and answer with just the decimal integer assigned to EXP. Do not edit anything.";
    assert_eq!(constant_request(q), Some(("src/lib.rs", "EXP")));
    assert!(
        constant_request("Read src/lib.rs and return just the integer assigned to EXP plus 1")
            .is_none()
    );
    let answer = summary(
        "It prints numbers. See `itoa.rs`. Run server.py.",
        "From src/lib.rs",
        "src/lib.rs",
    );
    assert_eq!(
        answer,
        "It prints numbers.\nStart with `src/lib.rs` to inspect the implementation."
    );
}
pub(super) fn wants_integer(task: &str) -> bool {
    let task = task.to_ascii_lowercase();
    let words: Vec<_> = task.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        if !matches!(*word, "only" | "just") {
            continue;
        }
        let mut before = &words[..i];
        if let [rest @ .., "with" | "me"] = before {
            before = rest;
        }
        if !matches!(
            before.last(),
            Some(
                &("give" | "return" | "answer" | "reply" | "respond" | "print" | "output" | "show")
            )
        ) {
            continue;
        }
        if before
            .iter()
            .rev()
            .take(4)
            .any(|w| matches!(*w, "not" | "never" | "don't" | "cannot"))
        {
            continue;
        }
        let mut after = &words[i + 1..];
        if let ["a" | "an" | "the", rest @ ..] = after {
            after = rest;
        }
        let Some(noun) = after.strip_prefix(&["decimal"]).unwrap_or(after).first() else {
            continue;
        };
        if matches!(
            noun.trim_end_matches(['.', ',', '?', '!']),
            "number" | "integer"
        ) {
            return true;
        }
    }
    false
}

// Only strip a single affirmative wrapper. Never extract a guess from a
// range, expression, negation, list, error or a multi-sentence explanation.
pub(super) fn integer(text: &str) -> Option<&str> {
    let value = text
        .trim()
        .trim_end_matches('.')
        .trim_matches(['`', '*'])
        .trim();
    let (prefix, value) = value.rsplit_once(' ').unwrap_or(("", value));
    let value = value.trim_matches(['`', '*']);
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if !prefix.is_empty() {
        let prefix = prefix.to_ascii_lowercase();
        if !prefix.ends_with(" is") && !prefix.ends_with(':') && !prefix.ends_with(" =") {
            return None;
        }
        if prefix
            .trim_end_matches(':')
            .contains(['\n', '.', '?', '!', ',', ';'])
            || prefix.trim_end_matches(':').split_whitespace().any(|s| {
                matches!(
                    s,
                    "not"
                        | "maybe"
                        | "probably"
                        | "guess"
                        | "if"
                        | "or"
                        | "unknown"
                        | "error"
                        | "incorrect"
                        | "wrong"
                ) || s.bytes().all(|c| c.is_ascii_digit())
            })
        {
            return None;
        }
    }
    Some(value)
}

pub(super) fn three_lines(text: &str) -> String {
    let text = text.trim();
    if text.contains('\n') || text.len() > 1800 {
        return text.to_owned();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices(' ') {
        let sentence = text[start..i].trim();
        if sentence.ends_with(['.', '!', '?'])
            && !sentence.ends_with("e.g.")
            && !sentence.ends_with("i.e.")
        {
            lines.push(sentence);
            start = i + 1;
        }
    }
    lines.push(text[start..].trim());
    if lines.len() == 3 && lines.iter().all(|s| !s.is_empty()) {
        lines.join("\n")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_explicit_format_and_preserves_ambiguous_answers() {
        assert!(wants_integer("Give just the decimal integer."));
        assert!(wants_integer("Answer with only an integer"));
        assert!(!wants_integer("List only the numbers."));
        assert!(!wants_integer("Explain why this is just a number."));
        assert!(!wants_integer("Don't answer with just the integer."));
        assert_eq!(integer("The value is **-25**."), Some("-25"));
        for s in [
            "maybe 12",
            "It is not 3.",
            "10 or 12",
            "12.5",
            "2 + 4 = 6",
            "Error: 500",
            "The wrong value is 1.",
        ] {
            assert_eq!(integer(s), None, "{s}");
        }
        assert_eq!(
            three_lines("See README.md. Look at src/main.rs. Run it."),
            "See README.md.\nLook at src/main.rs.\nRun it."
        );
        assert_eq!(three_lines("See v1.2.3 here."), "See v1.2.3 here.");
    }
    #[test]
    fn test_reference_requires_one_scoped_failure() {
        assert_eq!(
            cited_test("Test fails at tests/d2s_test.rs:85."),
            Some(("tests/d2s_test.rs", 85))
        );
        for text in [
            "Failing test ../tests/main.rs:1",
            "Test failure tests/a.rs:0",
            "Test failure tests/a.rs:5 tests/b.rs:2",
            "Test failure tests/a.rs:4. Read only app.rs",
            "Test fails at tests/.private/a.rs:4",
            "Test failure tests/key.pem:1",
        ] {
            assert_eq!(cited_test(text), None, "{text}");
        }
    }
    #[test]
    fn read_first_requires_one_explicit_target() {
        let edits = [PathBuf::from("file.rs")];
        assert!(read_first("Edit file.rs. Read before editing.", &edits).is_some());
        assert!(read_first("Edit file.rs. Do not use read_file then write.", &edits).is_none());
        assert!(read_first("Read before editing other.rs", &edits).is_none());
        assert!(read_first("Read file.rs before editing", &[]).is_none());
    }
}
