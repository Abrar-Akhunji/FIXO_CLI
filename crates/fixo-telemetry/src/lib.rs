use regex::Regex;
use std::sync::LazyLock;

// Redact known credential formats before any text reaches the UI, logs or a provider.
pub fn redact(input: &str) -> String {
    static TOKENS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:\b(?:sk-|ghp_|github_pat_|xox[baprs]-)[a-z0-9._-]{6,}|(?:bearer|basic)\s+[^\s"]+|(?:\w*(?:token|api[_-]?key|secret|password))["']?\s*[:=]\s*["']?[^\s"']+)"#).ok()
    });
    match TOKENS.as_ref() {
        Some(re) => re.replace_all(input, "[redacted]").into_owned(),
        None => "[redacted]".into(),
    }
}
pub fn display_text(input: &str) -> String {
    redact(input)
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
#[test]
fn strips_sensitive_and_control_text() {
    let s = display_text("SECRET=secret-value\nAuthorization: Bearer abcdef\u{1b}[0m");
    assert!(!s.contains("secret-value") && !s.contains("abcdef") && !s.contains('\u{1b}'));
}
