//! Local commands never send their arguments or session data to a provider.
use super::*;
use fixo_core::Message;
pub const HELP: &str = "Sessions   /timeline  /export [FILE.md]  /new  /session [list|load ID|new|rename ID NAME|delete ID confirm]  /sessions  /resume [ID or label]  /continue  /rename NAME  /snapshot [NAME]  /rewind TURN  /log  /evidence [ID]  /stats  /runs [LIMIT]  /jobs [ID]  /show-run [ID [output N]]  /usage  /compact  /context  /context-window\nWorkspace  /overview  /diff [ID]  /undo [ID] [last]  /redo  /view PATH|PASTE_ID  /index  /map [QUERY]  /find QUERY  /explain QUERY  /select PATH  /unselect  /memory [QUERY|history]  /remember NOTE  /forget confirm  /todo help  /skills [use ID|show ID|clear]  /mcp [list|add NAME COMMAND|remove NAME|test NAME]  /trust [yes|revoke]  /test  /review  /fix-tests  /fix-ci\nAgent      /btw QUESTION  /setup  /connect [ID|add|status|test]  /lock  /unlock  /stream [auto|on|off]  /effort [auto|low|medium|high]  /model [list|ID|save]  /model-routing [TIER MODEL]  /providers [health|use ID MODEL]  /image PATH  /loop 30s PROMPT  /mode PLAN|BUILD|EXPLORE|SCOUT  /plan TASK  /view-plan  /run-plan REVISION\nTerminal   /history clear  /theme  /variant  /pastes  /edit ID  /telemetry [on|off|report|recent|clear confirm]  /clear  /doctor  /help  /exit\nInterface  /terminal-setup  /editor  /drafts  /copy  /start  /style [brief|balanced|detailed]  /retry  /commands  /shortcuts  /settings  /sidebar  /search  /models  /agents  /connector  /connectors\nAliases    /auth  /login  /m  /home  /title  /fork  /tasks  /dashboard  /config  /t  /keybinds  /status  /mcps  /mem  /quit";

/// Exact social phrases only. An attached file or substantive follow-up must
/// never be mistaken for a local greeting.
pub(super) fn greeting(input: &str) -> bool {
    let lower = input
        .trim()
        .trim_end_matches(['!', '.', '?'])
        .to_ascii_lowercase();
    let mut words = lower.split_whitespace().collect::<Vec<_>>();
    if words.len() > 1
        && matches!(
            words.last(),
            Some(&("bro" | "there" | "friend" | "fixo" | "everyone" | "team" | "folks"))
        )
    {
        words.pop();
    }
    matches!(
        words.as_slice(),
        ["hi" | "hey" | "hello" | "sup" | "hiya" | "howdy"]
            | ["what's" | "whats" | "hwts" | "whts", "up"]
            | ["good", "morning" | "evening" | "afternoon"]
    )
}

pub(super) fn canonical(cmd: &str) -> &str {
    match cmd {
        "/models" | "/m" => "/model",
        "/agents" => "/mode",
        "/connect" | "/connector" | "/connectors" | "/auth" | "/login" => "/setup",
        "/home" => "/clear",
        "/title" => "/rename",
        "/fork" => "/snapshot",
        "/tasks" => "/jobs",
        "/dashboard" => "/sidebar",
        "/config" => "/settings",
        "/t" => "/theme",
        "/keybinds" => "/shortcuts",
        "/status" => "/doctor",
        "/mcps" => "/mcp",
        "/mem" => "/memory",
        "/quit" => "/exit",
        _ => cmd,
    }
}
impl Client<'_> {
    pub(super) fn complete_paths(&self, prefix: &str) -> Vec<String> {
        let directory = prefix.rsplit_once('/').map_or(".", |(folder, _)| folder);
        let Ok(ws) = fixo_workspace::Workspace::new(self.root) else {
            return vec![];
        };
        let Ok(rules) = fixo_tools::Rules::load(self.home, self.root) else {
            return vec![];
        };
        if rules.check("list_dir", directory).is_err() {
            return vec![];
        }
        let Ok(files) = ws.list(Path::new(directory)) else {
            return vec![];
        };
        files
            .into_iter()
            .filter_map(|p| {
                let name = p.to_str()?.replace('\\', "/");
                if !name.starts_with(prefix)
                    || name.contains(char::is_whitespace)
                    || rules.check("read_file", &name).is_err()
                {
                    return None;
                }
                Some(if ws.resolve(&p).ok()?.is_dir() {
                    format!("{name}/")
                } else {
                    name
                })
            })
            .take(150)
            .collect()
    }
    pub(super) fn routes(&self) -> Result<Value> {
        let v = self.store.preference("routing")?;
        Ok(if v.is_null() {
            json!(self.settings.model_routing)
        } else {
            v
        })
    }
    pub(super) fn routing(&self, arg: &str) -> Result<String> {
        let mut map = self.routes()?;
        let tiers = ["fast", "default", "heavy"];
        if !arg.is_empty() {
            let (op, value) = arg.split_once(' ').unwrap_or((arg, ""));
            let obj = map.as_object_mut().context("invalid routing table")?;
            match op {
                "clear" if value.is_empty() => obj.clear(),
                "clear" if tiers.contains(&value) => {
                    obj.remove(value);
                }
                tier if tiers.contains(&tier) && !value.trim().is_empty() => {
                    obj.insert(tier.into(), json!(value.trim()));
                }
                _ => bail!("use /model-routing fast|default|heavy MODEL or clear [TIER]"),
            }
            self.store.set_preference("routing", &map)?;
        }
        Ok(format!("Model routing  {map}"))
    }
    pub(super) fn telemetry(&self, arg: &str) -> Result<String> {
        match arg {
            "on" | "enable" => self.store.set_preference("telemetry", &json!(true))?,
            "off" | "disable" => self.store.set_preference("telemetry", &json!(false))?,
            "clear confirm" => {
                return Ok(format!(
                    "Cleared {} local samples",
                    self.store.clear_metrics()?
                ));
            }
            "recent" => {
                return Ok(serde_json::to_string_pretty(
                    &self.store.recent_metrics(20)?,
                )?);
            }
            "report" => {
                let mut lines = self.store.diagnostics()?;
                if lines.is_empty() {
                    lines.push("No recorded issues.".into());
                }
                return Ok(format!(
                    "Local profile diagnostics · last 24 hours\n{}",
                    lines.join("\n")
                ));
            }
            "" | "status" => {}
            _ => bail!("use /telemetry on|off|report|recent|clear confirm"),
        }
        let state = if self.store.preference("telemetry")? == true {
            "ON"
        } else {
            "OFF"
        };
        Ok(format!(
            "Local telemetry {state} · {} samples · no remote reporting",
            self.store.metric_count()?
        ))
    }
    pub(super) fn rule_key(&self) -> Result<String> {
        Ok(format!(
            "rule-trust-{}",
            fixo_workspace::digest(self.root.canonicalize()?.as_os_str().as_encoded_bytes())
        ))
    }
    fn rule_trust(&self, arg: &str) -> Result<String> {
        let key = self.rule_key()?;
        match arg {
            "yes" | "add" | "allow" => self.store.set_preference(&key, &json!(true))?,
            "no" | "remove" | "revoke" => self.store.set_preference(&key, &json!(false))?,
            "" | "status" => {}
            _ => bail!("use /trust yes|revoke"),
        }
        let saved = self.store.preference(&key)? == true;
        let flag = if self.args.trust_project {
            " · --trust-project remains in effect for this invocation"
        } else {
            ""
        };
        Ok(format!(
            "Project configuration {} · approved files {:?} · command grants {} · OS isolation {}\nSaved instruction trust {saved} for {}{flag}\n/trust yes permits project instruction files only. Checks and integrations require separate grants.",
            self.args.trust_project,
            self.args.allow_edit,
            self.args.allow_command.len(),
            self.policy.isolate,
            self.root.display()
        ))
    }
    pub(super) fn skill(&mut self, arg: &str) -> Result<String> {
        if arg == "clear" {
            self.active_skills.clear();
            return Ok("Cleared active skills".into());
        }
        let rules = fixo_tools::Rules::load(self.home, self.root)?;
        let skills =
            fixo_integrations::skills(self.home, self.root, self.args.trust_project, |p| {
                rules.check("read_file", &p.to_string_lossy()).is_ok()
            })?;
        if matches!(arg, "" | "list") {
            if skills.is_empty() {
                return Ok(
                    "No skills registered. Add skills/NAME/SKILL.md under the state root.".into(),
                );
            }
            return Ok(skills
                .iter()
                .map(|(id, skill)| {
                    let active = if self.active_skills.contains(id) {
                        "  (active)"
                    } else {
                        ""
                    };
                    let scope = if skill.project { "project" } else { "profile" };
                    format!(
                        "{id}{active}  {}  · {scope}  {}",
                        skill.description,
                        skill.path.display()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let (op, id) = arg
            .split_once(' ')
            .context("use /skills list | use ID | show ID | clear")?;
        let skill = skills.get(id).context("skill unavailable")?;
        if op == "show" {
            return Ok(skill.body.clone());
        }
        ensure!(op == "use", "use /skills list | use ID | show ID | clear");
        if !self.active_skills.iter().any(|v| v == id) {
            ensure!(self.active_skills.len() < 8, "select at most eight skills");
            self.active_skills.push(id.into());
        }
        Ok(format!("Active skill   {id}"))
    }
    pub(super) fn queue_image(&mut self, arg: &str) -> Result<String> {
        match arg {
            "clear" => self.images.clear(),
            "list" => {}
            "" => bail!("use /image PATH | list | clear"),
            path => {
                ensure!(self.images.len() < 4, "maximum four images per task");
                let ws = fixo_workspace::Workspace::new(self.root)?;
                fixo_tools::Rules::load(self.home, self.root)?
                    .check("read_file", path.trim_matches('"'))?;
                self.images.push(fixo_providers::Attachment::load(
                    &ws.resolve(Path::new(path.trim_matches('"')))?,
                )?);
            }
        }
        if self.images.is_empty() {
            return Ok("No pending images".into());
        }
        Ok(format!(
            "Images queued for next task  {}",
            self.images
                .iter()
                .map(|i| i.label())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
    fn tracked_diff(&self, id: &str) -> Result<String> {
        let _lock = WorkspaceLock::acquire(self.home, self.root, Access::Shared)?;
        let mut ws = fixo_workspace::Workspace::new(self.root)?;
        ws.load_changes(self.store.changes(self.root, id)?)?;
        let rules = fixo_tools::Rules::load(self.home, self.root)?;
        for path in ws.changes.keys() {
            rules.check("read_file", path.to_str().context("invalid diff path")?)?;
        }
        if ws.changes.is_empty() {
            Ok("No tracked changes in this run.".into())
        } else {
            ws.diff()
        }
    }
    pub(super) async fn review(&self, cmd: &str, resume: &Option<String>) -> Result<String> {
        if !self.root.ancestors().any(|p| p.join(".git").exists()) {
            let Some(id) = resume
                .clone()
                .or(self.store.list(self.root)?.into_iter().next())
            else {
                return Ok("No Git checkout or tracked FIXO edits here.".into());
            };
            // Delegate to the same locked journal and current read rules as
            // /diff ID. Never scan arbitrary files or show Git usage output.
            let patch = self.tracked_diff(&id)?;
            if cmd == "/diff" || patch == "No tracked changes in this run." {
                return Ok(format!("FIXO edits for this run · outside Git\n{patch}"));
            }
            let mut notes =
                vec!["Reviewing tracked FIXO edits only. Git checks unavailable.".to_owned()];
            let findings = review::findings(&patch);
            if findings.is_empty() {
                notes.push("No local findings. Inspect the changes with /diff.".into());
            }
            notes.extend(findings);
            return Ok(notes.join("\n"));
        }
        let _lock = WorkspaceLock::acquire(self.home, self.root, Access::Shared)?;
        let token = CancellationToken::new();
        let rules = fixo_tools::Rules::load(self.home, self.root)?;
        // Disable rename detection so both paths are checked independently.
        // Name-status prefixes avoid losing leading spaces in the first path.
        let flags = [
            "-c",
            "core.quotePath=false",
            "diff",
            "--relative",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
        ];
        let mut list = flags.to_vec();
        list.extend(["--name-status", "HEAD", "--"]);
        let changed = self.policy.program(self.root, "git", &list, &token).await?;
        if changed.is_empty() {
            return Ok("No diff to review".into());
        }
        let mut paths = vec![];
        let mut hidden = 0;
        for line in changed.lines() {
            let (_, path) = line.split_once('\t').context("invalid Git path list")?;
            if path.starts_with('"')
                || path.contains('\u{fffd}')
                || !fixo_workspace::allowed(Path::new(path))
                || rules.check("read_file", path).is_err()
                || self.root.join(path).is_dir()
            {
                hidden += 1;
            } else {
                paths.push(path);
            }
        }
        let notice = if hidden > 0 {
            format!("\n{hidden} protected or unsupported paths omitted")
        } else {
            String::new()
        };
        if paths.is_empty() {
            return Ok(format!("No visible diff{notice}"));
        }
        let args = |extra: &'static str| {
            let mut args = flags.to_vec();
            if extra == "--patch" {
                args.extend(["--src-prefix=a/", "--dst-prefix=b/", "--unified=3"]);
            }
            args.extend([extra, "HEAD", "--"]);
            args.extend_from_slice(&paths);
            args
        };
        let diff = self
            .policy
            .program(self.root, "git", &args("--patch"), &token)
            .await?;
        if cmd == "/diff" {
            return Ok(format!("{diff}{notice}"));
        }
        let summary = self
            .policy
            .program(self.root, "git", &args("--stat"), &token)
            .await?;
        let summary = format!("{summary}{notice}");
        let checks = self
            .policy
            .program(self.root, "git", &args("--check"), &token)
            .await;
        let mut notes = vec![
            summary,
            match checks {
                Ok(_) => "Whitespace check passed".into(),
                Err(_) => {
                    "Git whitespace check failed. Inspect the visible changes with /diff.".into()
                }
            },
        ];
        notes.extend(review::findings(&diff));
        Ok(notes.join("\n"))
    }
    pub(super) fn plan_evidence(&self, revision: i64) -> Result<Vec<String>> {
        let rules = fixo_tools::Rules::load(self.home, self.root)?;
        let paths = self.store.plan_inputs(self.root, revision)?;
        Ok(paths
            .into_keys()
            .filter(|p| {
                fixo_workspace::allowed(p) && rules.check("read_file", &p.to_string_lossy()).is_ok()
            })
            .map(|p| display_text(&p.to_string_lossy()))
            .collect())
    }
    pub(super) fn chosen(&self, arg: &str, resume: &Option<String>) -> Result<String> {
        if arg.is_empty() {
            if let Some(id) = resume {
                return Ok(id.clone());
            }
            return self
                .store
                .list(self.root)?
                .into_iter()
                .next()
                .context("no session in this workspace");
        }
        Ok(self.store.session(self.root, arg)?.0)
    }
    pub(super) fn display_session(row: &Value) -> String {
        let title = row["label"]
            .as_str()
            .or_else(|| row["title"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("Untitled");
        let kind = row["outcome"]
            .as_str()
            .unwrap_or(if row["imported"] == true {
                "imported"
            } else {
                "snapshot"
            });
        display_text(&format!(
            "{title}   {}   {} messages   {kind}   {}",
            row["model"].as_str().unwrap_or_default(),
            row["messages"],
            row["id"].as_str().unwrap_or_default()
        ))
    }
    pub(super) fn restore_screen(&self, screen: &mut fixo_tui::Screen, id: &str) -> Result<()> {
        let (id, history) = self.store.session(self.root, id)?;
        screen.clear();
        screen.push(&display_text(&format!(
            "Resumed {id} · {} messages",
            history.len()
        )));
        for m in history.iter().rev().take(40).rev() {
            match m {
                Message::User { text } => screen.user(&display_text(text)),
                Message::Assistant { reply } if !reply.text.is_empty() => {
                    screen.assistant(&display_text(&reply.text))
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn evidence(&self, arg: &str, resume: &Option<String>) -> Result<String> {
        let Some(id) = self.chosen(arg, resume).map(Some).or_else(|e| {
            if arg.is_empty() && resume.is_none() && self.store.list(self.root)?.is_empty() {
                Ok(None)
            } else {
                Err(e)
            }
        })?
        else {
            return Ok("No conversation yet. Ask a question or open /sessions.".into());
        };
        let refs = self
            .store
            .report(self.root, &id)?
            .stats
            .map(|s| s.evidence)
            .unwrap_or_default();
        if refs.is_empty() {
            return Ok(
                "No source citations recorded for this turn. Use /log to inspect tool results."
                    .into(),
            );
        }
        let _lock = WorkspaceLock::acquire(self.home, self.root, Access::Shared)?;
        let mut tools = fixo_tools::Tools::new(self.root, AgentMode::Explore, vec![])?;
        tools.rules = fixo_tools::Rules::load(self.home, self.root)?;
        tools.limits = self.settings.read_limits;
        let mut rows = vec![
            "Source evidence · matching lines do not prove the model’s interpretation".to_string(),
        ];
        for (i, reference) in refs.into_iter().take(3).enumerate() {
            let path = reference.path;
            let line = reference.line;
            let source = tools.execute(&fixo_core::ToolCall {
                id: format!("evidence-{i}"),
                name: "read_file".into(),
                args: json!({"path":path,"startLine":line,"endLine":line}),
            });
            let Ok(source) = source else {
                rows.push(format!("{}. Source unavailable or access denied.", i + 1));
                continue;
            };
            let visible = display_text(source.trim_end_matches(['\r', '\n']));
            let content = if fixo_workspace::digest(visible.as_bytes()) == reference.line_digest {
                visible.chars().take(250).collect::<String>()
            } else {
                "Line changed or unavailable. Review again for current evidence.".into()
            };
            rows.push(format!(
                "{}. {}:{line}   {content}",
                i + 1,
                display_text(&path)
            ));
        }
        Ok(rows.join("\n"))
    }
    pub(super) fn session_command(
        &mut self,
        cmd: &str,
        arg: &str,
        resume: &mut Option<String>,
    ) -> Result<String> {
        let db = &self.store;
        let root = self.root;
        if cmd == "/evidence" {
            return self.evidence(arg, resume);
        }
        if matches!(cmd, "/stats" | "/usage" | "/context" | "/context-window") {
            let session = match resume.as_deref() {
                Some(id) => Some(id.to_owned()),
                None => db.list(root)?.into_iter().next(),
            };
            return match session {
                Some(id) => {
                    let (actual, history) = db.session(root, &id)?;
                    self.analytics(cmd, Some(&actual), &history)
                }
                None => self.analytics(cmd, None, &[]),
            };
        }
        if cmd == "/session" {
            let (action, value) = arg.split_once(' ').unwrap_or((arg, ""));
            let value = value.trim();
            match action {
                "" | "list" if value.is_empty() => {}
                "new" if value.is_empty() => {
                    *resume = None;
                    return Ok("New conversation".into());
                }
                "load" if !value.is_empty() => {
                    return self.session_command("/resume", value, resume);
                }
                "rename" => {
                    let (target, label) = value
                        .split_once(' ')
                        .context("use /session rename ID NAME")?;
                    db.label(root, target, label)?;
                    return Ok(format!("Renamed {target}"));
                }
                "delete" => {
                    let id = value
                        .strip_suffix(" confirm")
                        .context("use /session delete FULL_ID confirm")?;
                    db.delete_session(root, id)?;
                    if resume.as_deref() == Some(id) {
                        *resume = None;
                    }
                    return Ok(format!("Deleted session {id}"));
                }
                _ => bail!(
                    "use /session list, load ID, new, rename ID NAME or delete FULL_ID confirm"
                ),
            }
        }
        if cmd == "/runs" {
            let limit = if arg.is_empty() {
                10
            } else {
                arg.parse::<usize>().context("use /runs LIMIT")?
            };
            let rows = db.runs(root, limit)?;
            if rows.is_empty() {
                return Ok("No runs".into());
            }
            let lines = rows
                .iter()
                .map(|row| {
                    let status = if row["unfinished"] == true {
                        "unfinished"
                    } else {
                        row["outcome"].as_str().unwrap_or_default()
                    };
                    format!(
                        "{}   {}   {}   {}   {}   {}",
                        row["id"].as_str().unwrap_or_default(),
                        row["model"].as_str().unwrap_or_default(),
                        status,
                        row["verification"].as_str().unwrap_or_default(),
                        row["started_ms"]
                            .as_i64()
                            .map_or_else(|| "legacy".into(), |v| v.to_string()),
                        row["title"].as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>();
            return Ok(display_text(&lines.join("\n")));
        }
        if matches!(cmd, "/sessions" | "/session") {
            let mut lines = vec![];
            for row in db.sessions(root)? {
                lines.push(Self::display_session(&row));
            }
            return Ok(if lines.is_empty() {
                "No sessions".into()
            } else {
                lines.join("\n")
            });
        }
        if cmd == "/show-run"
            && let [run, "output", n] = arg.split_whitespace().collect::<Vec<_>>().as_slice()
        {
            return db.tool_output(root, run, n.parse().context("use /show-run ID output N")?);
        }
        let (arg, last) = if cmd == "/undo" && arg == "last" {
            ("", true)
        } else if cmd == "/undo"
            && let Some(id) = arg.strip_suffix(" last")
        {
            (id, true)
        } else {
            (arg, false)
        };
        let target = if matches!(
            cmd,
            "/log" | "/diff" | "/show-run" | "/jobs" | "/undo" | "/resume" | "/continue"
        ) {
            arg
        } else {
            ""
        };
        let id = if matches!(cmd, "/show-run" | "/jobs") && target.is_empty() && resume.is_none() {
            db.runs(root, 1)?
                .first()
                .and_then(|row| row["id"].as_str())
                .context("no recorded runs")?
                .to_owned()
        } else if matches!(cmd, "/resume" | "/continue") && target.is_empty() {
            self.chosen("", &None)?
        } else {
            self.chosen(target, resume)?
        };
        let (_, history) = db.session(root, &id)?;
        Ok(match cmd {
            "/resume" | "/continue" => {
                *resume = Some(id.clone());
                format!("Resumed {id}")
            }
            "/snapshot" | "/rewind" => {
                let turns = if cmd == "/rewind" {
                    Some(arg.parse().context("use /rewind TURN")?)
                } else {
                    None
                };
                let name = if turns.is_none() { arg } else { "rewound" };
                let fork = db.snapshot(root, &id, turns, name)?;
                if turns.is_some() {
                    *resume = Some(fork.clone());
                }
                format!("Saved {fork} from {id}")
            }
            "/rename" => {
                db.label(root, &id, arg)?;
                format!("Renamed {id}")
            }
            "/jobs" => serde_json::to_string_pretty(&db.report(root, &id)?.jobs)?,
            "/show-run" => serde_json::to_string_pretty(&db.report(root, &id)?)?,
            "/log" => history
                .iter()
                .map(|m| match m {
                    Message::User { text } => format!("You   {text}"),
                    Message::Assistant { reply } => format!("FIXO   {}", reply.text),
                    Message::Tool { id, text } => format!("Tool {id}   {text}"),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            "/diff" => self.tracked_diff(&id)?,
            "/undo" => {
                let paths = self.undo(&id, last)?;
                if last {
                    format!(
                        "Undid last edit · {}",
                        paths
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                } else {
                    "Restored tracked edits".into()
                }
            }
            _ => bail!("unknown session command"),
        })
    }
    pub(super) fn todo(&self, arg: &str, mode: AgentMode) -> Result<String> {
        let (op, value) = arg.split_once(' ').unwrap_or((arg, ""));
        let args =
            match op {
                "" | "list" | "ls" => None,
                "add" => Some(json!({"op":"add","content":value})),
                "done" | "complete" | "cancel" | "start" | "progress" => {
                    let s = match op {
                        "cancel" => "cancelled",
                        "start" | "progress" => "in_progress",
                        _ => "done",
                    };
                    Some(json!({"op":"set_status","id":value,"status":s}))
                }
                "remove" | "rm" | "delete" => Some(json!({"op":"remove","id":value})),
                "clear" => Some(json!({"op":"clear_done"})),
                "help" | "--help" | "-h" => return Ok(
                    "/todo list | add TEXT | start ID | done ID | cancel ID | remove ID | clear"
                        .into(),
                ),
                _ => bail!("use /todo help"),
            };
        let list = if let Some(args) = args {
            ensure!(mode == AgentMode::Build, "use BUILD to change todos");
            self.store.update_todos(self.root, &args)?
        } else {
            self.store.todos(self.root)?
        };
        let items = list["items"].as_array().context("invalid todo list")?;
        if items.is_empty() {
            return Ok("No todos".into());
        }
        Ok(items
            .iter()
            .map(|t| {
                format!(
                    "{}   {}   {}",
                    t["id"].as_str().unwrap_or("?"),
                    t["status"].as_str().unwrap_or("pending"),
                    t["content"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

impl Client<'_> {
    /// Local commands shared by the terminal and one-shot CLI. None means
    /// that the caller must handle interactive state or a model task.
    pub(super) fn local_command(
        &mut self,
        cmd: &str,
        arg: &str,
        mode: AgentMode,
        resume: &mut Option<String>,
        index: &mut fixo_tools::index::Index,
    ) -> Result<Option<String>> {
        Ok(Some(match cmd {
            "/help" => HELP.into(),
            "/style" => {
                if !arg.is_empty() {
                    ensure!(
                        matches!(arg, "brief" | "balanced" | "detailed"),
                        "Use /style brief, /style balanced or /style detailed."
                    );
                    self.store.set_preference("reply_style", &json!(arg))?;
                }
                let value = self.store.preference("reply_style")?;
                format!("Answer style · {}", value.as_str().unwrap_or("brief"))
            }
            "/overview" => {
                ensure!(
                    mode != AgentMode::Scout,
                    "Switch to Explore to inspect local project files."
                );
                let rules = fixo_tools::Rules::load(self.home, self.root)?;
                let text = fixo_tools::overview(self.root, &rules, self.settings.read_limits)?;
                if text.is_empty() {
                    "No visible README or common project files. Open the project folder or try /index.".into()
                } else {
                    format!("Local overview · no model request\n{text}")
                }
            }
            "/providers" if arg == "health" => {
                let reports = fixo_providers::health();
                if reports.is_empty() {
                    "No chat requests in this process".into()
                } else {
                    reports
                        .iter()
                        .map(|r| {
                            let status = if r.cooldown.is_zero() {
                                "ready".to_owned()
                            } else {
                                format!(
                                    "cooldown {}",
                                    fixo_core::duration(r.cooldown.as_millis() as u64)
                                )
                            };
                            format!(
                                "{} · {} attempts · {}% HTTP success · {} rate limited · {}",
                                r.profile,
                                r.attempts,
                                r.recent_success_percent,
                                r.rate_limited,
                                status
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "/providers" if matches!(arg, "" | "list") => providers::names(self.home)?.join(" · "),
            "/skills" => self.skill(arg)?,
            "/todo" => self.todo(arg, mode)?,
            "/mcp" => self.mcp(arg)?,
            "/trust" => self.rule_trust(arg)?,
            "/compact" => {
                let id = self.chosen("", resume)?;
                let fork = fixo_agent::budget::compact(&self.store, self.root, &id)?;
                *resume = Some(fork.clone());
                format!("Compacted into {fork}. Original session {id}")
            }
            "/index" => {
                let (n, parsed) = index
                    .refresh_allowed(self.root, &fixo_tools::Rules::load(self.home, self.root)?)?;
                format!("Indexed {n} files · {parsed} reparsed")
            }
            "/find" | "/explain" => {
                index
                    .refresh_allowed(self.root, &fixo_tools::Rules::load(self.home, self.root)?)?;
                index.lookup(arg, cmd == "/explain")?
            }
            "/map" => {
                index
                    .refresh_allowed(self.root, &fixo_tools::Rules::load(self.home, self.root)?)?;
                index.ranked(
                    arg,
                    self.args.map_depth.into(),
                    self.args.map_files.into(),
                    8192,
                )
            }
            "/forget" => {
                ensure!(
                    arg == "confirm",
                    "use /forget confirm to clear native memory and hide imported facts"
                );
                self.store.forget(self.root)?;
                "Memory cleared".into()
            }
            "/view" => {
                fixo_tools::Rules::load(self.home, self.root)?.check("read_file", arg)?;
                fixo_workspace::Workspace::new(self.root)?.read(Path::new(arg))?
            }
            "/doctor" => {
                let mut report = doctor();
                report["workspace"] = json!({"trust_project":self.args.trust_project,"check_count":self.settings.checks.len(),"edit_grants":self.args.allow_edit.len(),"os_isolation_requested":self.policy.isolate,"model_selected":self.selected_model(&self.routes()?).is_some()});
                report["telemetry_enabled"] = json!(self.store.preference("telemetry")? == true);
                report["diagnostics_last_24h"] = json!(self.store.diagnostics()?);
                serde_json::to_string_pretty(&report)?
            }
            "/memory" => match arg.trim() {
                "" => self.store.memory(self.root)?.join("\n"),
                "history" => self.store.memory_history(self.root)?.join("\n"),
                query => self.store.relevant_facts(self.root, query, 10)?.join("\n"),
            },
            "/remember" => {
                self.store.remember(self.root, &display_text(arg))?;
                "Note saved locally".into()
            }
            "/fix-ci" => "Paste CI output into a task or pin a saved log with /select PATH.".into(),
            "/model-routing" => self.routing(arg)?,
            "/telemetry" => self.telemetry(arg)?,

            _ => return Ok(None),
        }))
    }
}
