//! Local project conventions for added Git lines. Never include source snippets in findings.
pub(super) fn findings(diff: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut path = None;
    let mut number = None;
    let mut confirm = None;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            path = None;
            number = None;
            confirm = None;
            continue;
        }
        if line.starts_with("@@ ") {
            number = line
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.strip_prefix('+'))
                .and_then(|s| s.split(',').next())
                .and_then(|s| s.parse::<usize>().ok());
            confirm = None;
            continue;
        }
        let Some(n) = number else {
            if let Some(file) = line.strip_prefix("+++ b/") {
                path = Some(file.trim_end_matches('\t'));
            }
            continue;
        };
        if !line.starts_with([' ', '+']) {
            continue;
        }
        number = n.checked_add(1);
        if line.contains("confirm") {
            confirm = Some(n);
        }
        let (Some(name), Some(added)) = (path, line.strip_prefix('+')) else {
            continue;
        };
        let mut report =
            |level: &str, label: &str| out.push(format!("{level} {name}:{n}  {label}"));
        let lower = added.to_ascii_lowercase();
        if added
            .split("execSync(")
            .skip(1)
            .any(|args| !args.trim_start().starts_with(['\'', '"']))
        {
            report(
                "P1",
                "Use an executable and an argument array for dynamic commands",
            );
        }
        if added.split("startsWith(").skip(1).any(|args| {
            let arg = args.split(')').next().unwrap_or_default();
            arg.contains("cwd") || arg.contains("root")
        }) {
            report("P1", "Check workspace containment with path components");
        }
        if added.contains("reset --hard") {
            report("P1", "Use scoped undo to preserve other workspace changes");
        }
        if ["writeFileSync", "renameSync", "unlinkSync"]
            .iter()
            .any(|v| added.contains(v))
            && !added.contains("TaskSession")
            && !added.contains("WorkspaceGuard")
        {
            report("P2", "Route file changes through the workspace ledger");
        }
        if [
            "api_key", "api-key", "apikey", "token", "secret", "password",
        ]
        .iter()
        .any(|k| lower.contains(k))
            || fixo_telemetry::redact(added) != added
        {
            report("P1", "Check for a credential in added text");
        }
        if confirm.is_some_and(|prev| n.saturating_sub(prev) <= 2)
            && added
                .split("initialValue:")
                .skip(1)
                .any(|v| v.trim_start().starts_with("true"))
        {
            report("P2", "Default confirmation prompts to No");
        }
        if ["todo", "fixme", "placeholder", "not available yet"]
            .iter()
            .any(|k| lower.contains(k))
        {
            report("P3", "Unfinished work");
        }
        if out.len() >= 100 {
            out.truncate(100);
            out.push("Stopped at 100 findings".into());
            break;
        }
    }
    if out.is_empty() {
        out.push("No local review warnings on added lines. Check behavior with tests.".into());
    }
    out
}

#[test]
fn review_uses_new_line_numbers_across_hunks_and_omits_source() {
    let diff = "diff --git a/x.ts b/x.ts\n--- a/x.ts\n+++ b/x.ts\n@@ -10,3 +10,8 @@\n-TODO deleted\n confirm({\n+    initialValue: true,\n+    execSync(command)\n+    target.startsWith(root)\n+    git reset --hard\n+    writeFileSync(file)\n+    const password='private data'\n context\n@@ -99 +104 @@\n-line\n+// todo later\n";
    let notes = findings(diff);
    assert_eq!(notes.len(), 7);
    let summary = notes.join("\n");
    for expected in [
        "x.ts:11", "x.ts:12", "x.ts:13", "x.ts:14", "x.ts:15", "x.ts:16", "x.ts:104",
    ] {
        assert!(summary.contains(expected), "{summary}");
    }
    assert!(!summary.contains("private data"));
    let clean = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-// TODO\n+execSync('fixed')\n+WorkspaceGuard.writeFileSync(file)";
    assert!(findings(clean)[0].starts_with("No local review warnings"));
}
