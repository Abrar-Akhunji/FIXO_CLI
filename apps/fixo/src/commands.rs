//! Local commands never send their arguments or session data to a provider.
use super::*;
use fixo_core::Message;
pub const HELP: &str = "Sessions   /new  /session [list|load ID|new|rename ID NAME|delete ID confirm]  /sessions  /resume [ID or label]  /continue  /rename NAME  /snapshot [NAME]  /rewind TURN  /log  /stats  /runs  /jobs [ID]  /show-run [ID]  /usage  /compact  /context  /context-window\nWorkspace  /diff [ID]  /undo [ID]  /view PATH  /index  /map [QUERY]  /find QUERY  /explain QUERY  /select PATH  /unselect  /memory  /remember NOTE  /forget confirm  /todo help  /skills [use ID|show ID|clear]  /mcp list  /trust  /test  /review  /fix-tests  /fix-ci\nAgent      /model NAME  /model-routing [TIER MODEL]  /providers [use ID MODEL]  /image PATH  /loop 30s PROMPT  /mode PLAN|BUILD|EXPLORE|SCOUT  /plan TASK  /view-plan  /run-plan REVISION\nTerminal   /history clear  /theme  /variant  /pastes  /edit ID  /telemetry [on|off]  /clear  /doctor  /help  /exit";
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
            "" => {}
            _ => bail!("use /telemetry on|off"),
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
    pub(super) fn skill(&mut self, arg: &str) -> Result<String> {
        let skills = fixo_integrations::skills(self.home, self.root, self.args.trust_project)?;
        if arg == "clear" {
            self.active_skills.clear();
            return Ok("Cleared active skills".into());
        }
        if matches!(arg, "" | "list") {
            return Ok(skills
                .keys()
                .map(|id| {
                    if self.active_skills.contains(id) {
                        format!("{id}  (active)")
                    } else {
                        id.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let (op, id) = arg
            .split_once(' ')
            .context("use /skills list | use ID | show ID | clear")?;
        let text = skills.get(id).context("skill unavailable")?;
        if op == "show" {
            return Ok(text.clone());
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
    pub(super) async fn review(&self, cmd: &str) -> Result<String> {
        let token = CancellationToken::new();
        let diff = self
            .policy
            .program(
                self.root,
                "git",
                &["diff", "--no-ext-diff", "--no-textconv", "HEAD", "--"],
                &token,
            )
            .await?;
        if diff.is_empty() {
            return Ok("No diff to review".into());
        }
        if cmd == "/diff" {
            return Ok(diff);
        }
        let summary = self
            .policy
            .program(
                self.root,
                "git",
                &["diff", "--no-ext-diff", "--stat", "HEAD", "--"],
                &token,
            )
            .await?;
        let checks = self
            .policy
            .program(
                self.root,
                "git",
                &["diff", "--no-ext-diff", "--check", "HEAD", "--"],
                &token,
            )
            .await;
        let mut notes = vec![
            summary,
            match checks {
                Ok(_) => "Whitespace check passed".into(),
                Err(e) => e.to_string(),
            },
        ];
        for (n, line) in diff
            .lines()
            .enumerate()
            .filter(|(_, line)| line.starts_with('+'))
        {
            if ["TODO", "FIXME", "placeholder", "not available yet"]
                .iter()
                .any(|k| line.contains(k))
            {
                notes.push(format!("Unfinished work at diff line {}", n + 1));
            }
        }
        Ok(notes.join("\n"))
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
                Message::User { text } => screen.push(&display_text(&format!("› {text}"))),
                Message::Assistant { reply } if !reply.text.is_empty() => {
                    screen.push(&display_text(&reply.text))
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub(super) fn session_command(
        &self,
        cmd: &str,
        arg: &str,
        resume: &mut Option<String>,
    ) -> Result<String> {
        let db = &self.store;
        let root = self.root;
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
        if matches!(cmd, "/sessions" | "/session" | "/runs") {
            let mut lines = vec![];
            for row in db.sessions(root)? {
                if cmd == "/runs" && row["outcome"].is_null() {
                    continue;
                }
                lines.push(Self::display_session(&row));
            }
            return Ok(if lines.is_empty() {
                "No sessions".into()
            } else {
                lines.join("\n")
            });
        }
        let target = if matches!(
            cmd,
            "/log" | "/diff" | "/show-run" | "/jobs" | "/undo" | "/resume" | "/continue"
        ) {
            arg
        } else {
            ""
        };
        let id = if matches!(cmd, "/resume" | "/continue") && target.is_empty() {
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
            "/usage" => {
                let mut usage = fixo_core::Usage::default();
                for m in &history {
                    if let Message::Assistant { reply } = m {
                        usage.add(reply.usage);
                    }
                }
                format!(
                    "Input {} · output {} tokens · usage reported for {} of {} replies · {} retries",
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.reported_requests,
                    usage.requests,
                    usage.retries
                )
            }
            "/stats" | "/context" | "/context-window" => {
                let turns = history
                    .iter()
                    .filter(|m| matches!(m, Message::User { .. }))
                    .count();
                let calls = history
                    .iter()
                    .filter(|m| matches!(m, Message::Tool { .. }))
                    .count();
                let bytes = serde_json::to_vec(&history)?.len();
                let token_info = if cmd == "/stats" {
                    String::new()
                } else {
                    let model = self.settings.model.as_deref().unwrap_or_default();
                    let n = fixo_context::tokens::estimate(model, &history, self.images.len());
                    format!(
                        " · {n} estimated tokens / {} history budget",
                        self.args.context_tokens
                    )
                };
                format!(
                    "{turns} turns · {calls} tool results · {bytes} bytes of history{token_info}"
                )
            }
            "/diff" => {
                let mut ws = fixo_workspace::Workspace::new(root)?;
                ws.load_changes(db.changes(root, &id)?)?;
                ws.diff()?
            }
            "/undo" => {
                self.undo(&id)?;
                "Restored tracked edits".into()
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
