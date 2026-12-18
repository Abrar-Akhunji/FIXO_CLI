use regex::Regex;
use std::sync::LazyLock;

// Strip terminal escapes first so a style change in the middle of a credential
// cannot split the token seen by the redactor. Preserve newlines and tabs.
fn clean(input: &str) -> std::borrow::Cow<'_, str> {
    static TERMINAL: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
        r"(?:\x1b\[|\x{9b})[0-?]*[ -/]*[@-~]|(?:\x1b\]|\x{9d})[^\x07\x1b\x{9c}]*?(?:\x07|\x1b\\|\x{9c}|\z)|[\x00-\x08\x0b-\x1f\x7f-\x{9f}]"
    ).ok()
    });
    if !input.chars().any(char::is_control) {
        return input.into();
    }
    match TERMINAL.as_ref() {
        Some(re) => re.replace_all(input, ""),
        None => "[redacted]".into(),
    }
}

fn private_key_regex() -> Option<&'static Regex> {
    static PRIVATE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
        r"(?s)-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----.*?(?:-----END (?:[A-Z0-9]+ )*PRIVATE KEY-----|\z)"
    ).ok()
    });
    PRIVATE.as_ref()
}
/// Inspect before selecting lines. An excerpt inside a PEM block may have no recognizable prefix.
pub fn contains_private_key(input: &str) -> bool {
    if !input.contains("PRIVATE KEY") && !input.contains(['\x1b', '\u{9b}', '\u{9d}']) {
        return false;
    }
    private_key_regex().is_none_or(|re| re.is_match(&clean(input)))
}
pub fn redact(input: &str) -> String {
    static TOKENS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?x)",
            r"(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[A-Za-z0-9_-]{35,}|",
            r"eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}|",
            r"(?i)\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|[sr]k_live_|freellmapi-)[a-z0-9._-]{6,}|",
            r#"(?:\bbearer|\bbasic)[\x20\t]+[^\s"']+|\btoken[\x20\t]+[a-z0-9._~+/=-]{20,}|"#,
            r#"(?P<json>"[\w-]*(?:token|api[_-]?key|secret|secret_access_key|password|passwd|pwd)"\s*:\s*)"(?:\\.|[^"\\])*"|"#,
            r#"[\w-]*(?:token|api[_-]?key|secret|secret_access_key|password|passwd|pwd)["']?\s*[:=]\s*(?:"(?:\\.|[^"\\])*"|'[^']*'|[^\s"']+)"#
        )).ok()
    });
    let clean = clean(input);
    let (Some(private), Some(tokens)) = (private_key_regex(), TOKENS.as_ref()) else {
        return "[redacted]".into();
    };
    let text = private.replace_all(&clean, "[redacted]");
    tokens
        .replace_all(&text, |m: &regex::Captures<'_>| match m.name("json") {
            Some(prefix) => format!("{}\"[redacted]\"", prefix.as_str()),
            None => "[redacted]".into(),
        })
        .into_owned()
}
pub fn display_text(input: &str) -> String {
    redact(input)
}
#[test]
fn strips_sensitive_and_control_text() {
    let s = display_text("SECRET=secret-value\nAuthorization: Bearer abcdef\u{1b}[0m");
    assert!(!s.contains("secret-value") && !s.contains("abcdef") && !s.contains('\u{1b}'));
}

#[test]
fn scrub_provider_keys_ansi_jwt_and_multiline_credentials() -> serde_json::Result<()> {
    for prefix in [
        "sk-ant-api03-",
        "sk-or-v1-",
        "sk-proj-",
        "sk-svcacct-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "sk_live_",
        "rk_live_",
        "freellmapi-",
        "AIza",
    ] {
        let input = format!("{prefix}{}", "fixture".repeat(6));
        assert_eq!(redact(&input), "[redacted]", "{prefix}");
    }
    for text in [
        "AKIAIOSFODNN7EXAMPLE",
        "ASIAIOSFODNN7EXAMPLE",
        "aws_secret_access_key=fixtureOnlyExampleValue",
        "pwd='fixture with a space'",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcdefgh",
        "sk-\x1b[31mproj-fix\x1b[0mturedata",
        "Bearer\x1b[1m fixture\x1b[0m",
        "-----BEGIN RSA PRIVATE KEY-----\nfixture\n-----END RSA PRIVATE KEY-----",
        "-----BEGIN PRIVATE KEY-----\nunfinished fixture",
    ] {
        assert_eq!(redact(text), "[redacted]");
    }
    let payload = r#"{"api_key": "a \"quoted\" value","ok":true}"#;
    let safe: serde_json::Value = serde_json::from_str(&redact(payload))?;
    assert_eq!(safe, serde_json::json!({"api_key":"[redacted]","ok":true}));
    assert_eq!(
        display_text("\x1b]8;;https://example.org/\x1b\\link\x1b]8;;\x1b\\\t\x1b[31mred\x1b[0m\n"),
        "link\tred\n"
    );
    let ordinary = "The quick brown fox jumps over the lazy dog. 1234567890 is just a number.";
    assert_eq!(display_text(ordinary), ordinary);
    Ok(())
}
