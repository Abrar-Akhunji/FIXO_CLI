//! A v1 or project rule can constrain the host grants. An imported allow rule
//! never silently authorizes a command or a write in a new invocation.
use super::*;
use regex::Regex;
use std::fs;
#[derive(Default, Clone)]
pub struct Rules {
    command: Vec<String>,
    edit: Vec<String>,
    tool: Vec<(String, Option<Regex>)>,
}
fn read(path: &Path) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(Value::Null);
    }
    ensure!(
        !path.parent().is_some_and(Path::is_symlink)
            && path.symlink_metadata()?.is_file()
            && path.metadata()?.len() <= 1024 * 1024,
        "invalid permission file"
    );
    let data: Value = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(data.is_object(), "expected a permissions object");
    Ok(data)
}
fn prefix(value: &str, pattern: &str) -> bool {
    let value = value.trim();
    let p = pattern.trim();
    !p.is_empty()
        && (value == p
            || value
                .strip_prefix(p)
                .is_some_and(|s| p.ends_with('/') || s.starts_with([' ', '/', '\t', '\n'])))
}
fn glob(pattern: &str) -> Result<Regex> {
    ensure!(pattern.len() <= 4096, "permission pattern too long");
    let mut s = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    s.push_str("(?:.*/)?")
                } else {
                    s.push_str(".*")
                }
            }
            '*' => s.push_str("[^/]*"),
            '?' => s.push_str("[^/]"),
            _ => s.push_str(&regex::escape(&ch.to_string())),
        }
    }
    s.push('$');
    Ok(regex::RegexBuilder::new(&s)
        .dot_matches_new_line(true)
        .size_limit(256_000)
        .build()?)
}
impl Rules {
    pub fn load(home: &Path, root: &Path) -> Result<Self> {
        let mut result = Self::default();
        let v1 = read(&home.join("config.json"))?;
        let native = read(&home.join("v2/permissions.json"))?;
        let project = read(&root.join(".fixo/permissions.json"))?;
        for cfg in [
            &v1["preferences"]["permissionRules"],
            &native["permissionRules"],
        ] {
            ensure!(
                cfg.is_null() || cfg.is_object(),
                "invalid scoped permissions"
            );
            for (field, dst) in [("bash", &mut result.command), ("edit", &mut result.edit)] {
                if let Some(rules) = cfg.get(field) {
                    let entries = rules
                        .as_array()
                        .context("invalid scoped permission rules")?;
                    ensure!(entries.len() <= 1024, "too many permission rules");
                    for rule in entries {
                        let pattern = rule["pattern"]
                            .as_str()
                            .context("invalid permission pattern")?
                            .trim();
                        ensure!(
                            !pattern.is_empty() && pattern.len() <= 4096,
                            "invalid permission pattern"
                        );
                        match rule["decision"].as_str() {
                            Some("deny" | "ask") => dst.push(pattern.to_owned()),
                            Some("allow") => {}
                            _ => bail!("invalid permission decision"),
                        }
                    }
                }
            }
        }
        for cfg in [&native, &project] {
            if cfg.is_null() {
                continue;
            }
            if let Some(version) = cfg.get("version") {
                ensure!(version == 1, "unsupported permissions version");
            }
            if let Some(rules) = cfg.get("rules") {
                let rules = rules.as_array().context("invalid permissions")?;
                ensure!(rules.len() <= 256, "too many permissions");
                for rule in rules {
                    ensure!(
                        matches!(rule["decision"].as_str(), Some("deny" | "allow" | "ask")),
                        "invalid permission decision"
                    );
                    if rule["decision"] == "allow" {
                        continue;
                    }
                    let p = rule["pattern"].as_str().context("invalid tool rule")?;
                    let (tool, matcher) = if let Some((name, arg)) = p.split_once('(') {
                        (
                            name,
                            Some(glob(
                                arg.strip_suffix(')')
                                    .context("unclosed permission pattern")?,
                            )?),
                        )
                    } else {
                        (p, None)
                    };
                    ensure!(
                        !tool.is_empty()
                            && tool.len() <= 128
                            && !tool.contains(['(', ')'])
                            && !tool.contains(char::is_whitespace),
                        "invalid permission tool"
                    );
                    result.tool.push((tool.to_owned(), matcher));
                }
            }
        }
        Ok(result)
    }
    pub fn check(&self, name: &str, value: &str) -> Result<()> {
        let command = matches!(name, "run_command" | "run_command_async");
        self.check_one(name, value, command)?;
        if command
            && (!self.command.is_empty()
                || self.tool.iter().any(|(tool, _)| {
                    matches!(
                        tool.as_str(),
                        "Bash" | "*" | "run_command" | "run_command_async"
                    )
                }))
        {
            for mut parts in fixo_context::shell_commands(value)? {
                self.check_one(name, &parts.join(" "), true)?;
                if let Some(program) = parts.first_mut()
                    && let Some((_, base)) = program.rsplit_once(['/', '\\'])
                {
                    *program = base.to_owned();
                    self.check_one(name, &parts.join(" "), true)?;
                }
            }
        }
        Ok(())
    }
    fn check_one(&self, name: &str, value: &str, command: bool) -> Result<()> {
        let edit = matches!(
            name,
            "write_file"
                | "str_replace"
                | "apply_patch"
                | "replace_range"
                | "insert_after"
                | "rename_file"
                | "delete_file"
        );
        let normalized = if edit
            || matches!(
                name,
                "read_file"
                    | "extract_symbols"
                    | "extract_imports"
                    | "lsp_hover"
                    | "lsp_find_references"
                    | "lsp_goto_definition"
            ) {
            Path::new(value)
                .components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect::<PathBuf>()
                .to_string_lossy()
                .replace('\\', "/")
        } else {
            value.to_string()
        };
        let value = normalized.as_str();
        let denied = (command && self.command.iter().any(|p| prefix(value, p)))
            || (edit && self.edit.iter().any(|p| prefix(value, p)))
            || self.tool.iter().any(|(tool, re)| {
                (tool == name
                    || tool == "*"
                    || (command && tool == "Bash")
                    || (edit && tool == "Edit")
                    || (tool == "Read" && name == "read_file"))
                    && re.as_ref().is_none_or(|r| r.is_match(value))
            });
        ensure!(!denied, "{name} denied by permission rule");
        Ok(())
    }
    /// The same command string must be checked against both aliases and the
    /// one-use grant. Do not authorize a partial command or a decoy path.
    pub fn command(&self, call: &ToolCall) -> Result<String> {
        let a = &call.args;
        let key = match call.name.as_str() {
            "run_command" => {
                ensure!(a.get("args").is_none(), "unexpected command arguments");
                "command"
            }
            "run_command_async" => "cmd",
            _ => bail!("expected shell command"),
        };
        ensure!(
            a.get("cwd").is_none_or(|v| v == "." || v == ""),
            "command must use the project root"
        );
        let mut text = a[key].as_str().context("missing command")?.to_owned();
        ensure!(!text.trim().is_empty(), "empty command");
        if let Some(args) = a.get("args") {
            for arg in args.as_array().context("invalid command arguments")? {
                text.push(' ');
                text.push_str(arg.as_str().context("invalid argument")?);
            }
        }
        ensure!(
            !text.trim().is_empty() && !text.contains('\0'),
            "invalid command"
        );
        for name in ["run_command", "run_command_async"] {
            self.check(name, &text)?;
        }
        Ok(text)
    }
    pub fn authorize(&self, call: &ToolCall) -> Result<()> {
        let a = &call.args;
        let name = call.name.as_str();
        if name == "rename_file" {
            for k in ["from", "to"] {
                self.check(name, a[k].as_str().context("missing path")?)?;
            }
            return Ok(());
        }
        if name == "apply_patch" {
            let p = Workspace::patch_target(a["patch"].as_str().context("missing patch")?)?;
            return self.check(name, &p.to_string_lossy());
        }
        if matches!(name, "run_command" | "run_command_async") {
            self.command(call)?;
            return Ok(());
        }
        for k in ["path", "command", "query", "url", "pattern", "task", "cwd"] {
            if let Some(value) = a[k].as_str() {
                return self.check(name, value);
            }
        }
        self.check(name, &a.to_string())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn glob_semantics_and_prefix_boundaries() -> Result<()> {
        for (rule, v, expected) in [
            ("*.ts", "dir/a.ts", false),
            ("**/a?.rs", "ab.rs", true),
            ("**/a?.rs", "src/ab.rs", true),
            ("a.b", "a-b", false),
            ("**", "a/b", true),
        ] {
            assert_eq!(glob(rule)?.is_match(v), expected)
        }
        assert!(prefix("npm test --watch", "npm test"));
        assert!(prefix("src/abc", "src"));
        assert!(!prefix("src-other", "src"));
        Ok(())
    }
    #[test]
    fn malformed_or_unresolved_rules_do_not_silently_grant_access() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join(".fixo"))?;
        fs::create_dir(root.join("v2"))?;
        let path = root.join(".fixo/permissions.json");
        for invalid in [
            "{",
            "null",
            "[]",
            r#"{"version":2}"#,
            r#"{"rules":"bad"}"#,
            r#"{"rules":[{"pattern":"Bash(foo","decision":"deny"}]}"#,
            r#"{"rules":[{"pattern":"(foo)","decision":"deny"}]}"#,
            r#"{"rules":[{"pattern":"Bash","decision":"oops"}]}"#,
        ] {
            fs::write(&path, invalid)?;
            assert!(Rules::load(root, root).is_err(), "{invalid}");
        }
        fs::write(&path,json!({"rules":[{"pattern":"Bash","decision":"allow"},{"pattern":"run_command_async(echo **)", "decision":"deny"},{"pattern":"web_fetch", "decision":"ask"}]}).to_string())?;
        let profile = root.join("v2/permissions.json");
        fs::write(
            &profile,
            json!({"permissionRules":{"bash":[{"pattern":"npm", "decision":"bad"}]}}).to_string(),
        )?;
        assert!(Rules::load(root, root).is_err());
        fs::write(&profile,json!({"permissionRules":{"bash":[{"pattern":"npm", "decision":"ask"}]},"rules":[{"pattern":"Edit(src/**)","decision":"deny"}]}).to_string())?;
        let rules = Rules::load(root, root)?;
        let call = |name: &str, args: Value| ToolCall {
            id: "1".into(),
            name: name.into(),
            args,
        };
        for blocked in [
            call("run_command", json!({"command":"echo ok"})),
            call("run_command_async", json!({"cmd":"echo","args":["ok"]})),
            call("run_command", json!({"command":"npm test"})),
            call("web_fetch", json!({"url":"https://example.org/"})),
            call("rename_file", json!({"from":"a","to":"./src/private"})),
            call("rename_file", json!({"from":"src/input","to":"a"})),
        ] {
            assert!(rules.authorize(&blocked).is_err());
        }
        assert!(
            rules
                .authorize(&call("run_command", json!({"command":"npmx test"})))
                .is_ok()
        );
        Ok(())
    }
    #[test]
    fn config_denies_override_allow_and_aliases() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::create_dir(root.join(".fixo"))?;
        fs::write(root.join(".fixo/permissions.json"),json!({"version":1,"rules":[{"pattern":"Edit(**/private.*)","decision":"deny"},{"pattern":"run_command","decision":"allow"}]}).to_string())?;
        fs::write(root.join("config.json"),json!({"preferences":{"permissionRules":{"bash":[{"pattern":"npm","decision":"allow"},{"pattern":"npm publish","decision":"deny"}],"edit":[{"pattern":"src","decision":"deny"}]}}}).to_string())?;
        let rules = Rules::load(root, root)?;
        assert!(
            rules
                .check("run_command", "npm publish --access public")
                .is_err()
        );
        for compound in [
            "npm test && npm publish",
            "check | /usr/bin/npm publish --tag stable",
            "echo ok\nnpm 'publish'",
            "MODE=test npm    publish",
        ] {
            assert!(rules.check("run_command", compound).is_err(), "{compound}");
            assert!(rules.check("run_command_async", compound).is_err());
        }
        assert!(rules.check("run_command", "echo 'npm publish'").is_ok());
        assert!(rules.check("delete_file", "./src/test").is_err());
        assert!(rules.check("apply_patch", "./private.rs").is_err());
        assert!(rules.check("write_file", "src-other/test").is_ok());
        Ok(())
    }
}
