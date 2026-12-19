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
    fn read_first_requires_one_explicit_target() {
        let edits = [PathBuf::from("file.rs")];
        assert!(read_first("Edit file.rs. Read before editing.", &edits).is_some());
        assert!(read_first("Edit file.rs. Do not use read_file then write.", &edits).is_none());
        assert!(read_first("Read before editing other.rs", &edits).is_none());
        assert!(read_first("Read file.rs before editing", &[]).is_none());
    }
}
