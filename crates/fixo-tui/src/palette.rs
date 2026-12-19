//! Command preview, completion and keyboard selection. No command execution
//! on a partial match or pasted text.
use super::*;

#[derive(Default)]
pub(super) struct Menu {
    pub items: Vec<(String, String)>,
    pub at: usize,
    pub moved: bool,
    pub hidden: bool,
    query: String,
    pub hits: Vec<(ratatui::layout::Rect, usize)>,
}
impl Menu {
    pub fn sync(&mut self, editor: &Editor, help: &str, paths: &impl Fn(&str) -> Vec<String>) {
        let (_, token) = editor.token();
        let value = if editor.pasted || editor.selection().is_some() || help.is_empty() {
            ""
        } else if token.starts_with('@') {
            token
        } else if editor.at == editor.value.len()
            && editor.value.starts_with('/')
            && !editor.value.contains(char::is_whitespace)
        {
            editor.value.as_str()
        } else {
            ""
        };
        if value == self.query {
            return;
        }
        *self = Self {
            query: value.into(),
            ..Default::default()
        };
        if let Some(prefix) = value.strip_prefix('@') {
            self.items = paths(prefix)
                .into_iter()
                .take(150)
                .map(|path| {
                    (
                        format!("@{path}"),
                        if path.ends_with('/') {
                            "Folder".into()
                        } else {
                            "Attach for this message".into()
                        },
                    )
                })
                .collect();
        } else if value.starts_with('/') {
            let mut matches = completion::ranked(value, help);
            if value == "/" {
                matches.sort_unstable();
            }
            self.items = matches
                .into_iter()
                .map(|cmd| (cmd.to_owned(), description(cmd).to_owned()))
                .collect();
        }
    }
    pub fn open(&self) -> bool {
        !self.hidden && !self.items.is_empty()
    }
    pub fn step(&mut self, up: bool) {
        if self.open() {
            let len = self.items.len();
            self.at = if up {
                (self.at + len - 1) % len
            } else {
                (self.at + 1) % len
            };
            self.moved = true;
        }
    }
    pub fn accept(&mut self, editor: &mut Editor) {
        if self.open() {
            let start = editor.token().0;
            editor.replace_token(start, &self.items[self.at].0);
            *self = Self::default();
        }
    }
}
fn description(cmd: &str) -> &'static str {
    match cmd {
        "/unlock" => "Authorize the saved OS key or unlock an encrypted key",
        "/lock" => "Clear the session key from memory",
        "/setup" | "/connector" | "/connectors" | "/connect" | "/auth" | "/login" => {
            "Connect a provider and choose a model"
        }
        "/models" | "/m" | "/model" => "Switch model",
        "/mode" | "/agents" => "Switch agent mode",
        "/providers" => "List providers or check health",
        "/sessions" | "/resume" => "Resume a conversation",
        "/session" => "Manage saved conversations",
        "/continue" => "Resume the latest conversation",
        "/new" => "Start a new conversation",
        "/home" | "/clear" => "Clear display and paste attachments",
        "/rename" | "/title" => "Rename this conversation",
        "/snapshot" | "/fork" => "Save a copy of this conversation",
        "/rewind" => "Return to a previous turn",
        "/log" => "Show session messages",
        "/evidence" => "Check cited files and lines against the current source",
        "/stats" | "/usage" => "Show statistics and token usage",
        "/context" | "/context-window" => "Inspect context usage",
        "/compact" => "Summarize conversation context",
        "/runs" => "List recent runs",
        "/jobs" | "/tasks" => "Inspect background jobs",
        "/show-run" => "Inspect a saved run",
        "/diff" => "Review tracked changes",
        "/undo" => "Restore tracked edits",
        "/redo" => "Reapply the last undo in this session",
        "/view" => "Open a file or paste",
        "/index" => "Build a local symbol index",
        "/map" => "Show the repository map",
        "/find" => "Find a workspace symbol",
        "/explain" => "Explain a file or symbol",
        "/select" => "Pin a file",
        "/unselect" => "Remove pinned files",
        "/memory" | "/mem" => "Browse workspace memory",
        "/remember" => "Save a workspace note",
        "/forget" => "Forget workspace notes with confirmation",
        "/todo" => "Manage project tasks",
        "/skills" => "Browse available skills",
        "/mcp" | "/mcps" => "Manage MCP servers",
        "/trust" => "Review workspace trust",
        "/test" => "Run approved checks",
        "/review" => "Review the working tree",
        "/fix-tests" => "Repair failing checks",
        "/fix-ci" => "Investigate a failing build",
        "/model-routing" => "Configure routing tiers",
        "/image" => "Attach a local image",
        "/loop" => "Schedule a repeating read-only prompt",
        "/plan" => "Plan a change before editing",
        "/view-plan" => "Read the current plan",
        "/run-plan" => "Run a reviewed plan revision",
        "/history" => "Clear prompt history",
        "/theme" | "/variant" | "/t" => "Toggle high contrast",
        "/pastes" => "List paste attachments",
        "/edit" => "Edit a paste",
        "/telemetry" => "Inspect or configure telemetry",
        "/doctor" | "/status" => "Check your environment",
        "/editor" => "Edit the prompt in VISUAL or EDITOR",
        "/drafts" => "Restore a saved prompt",
        "/btw" => "Ask a separate question without tools",
        "/copy" => "Copy the last answer",
        "/export" => "Save the conversation as Markdown",
        "/timeline" => "Inspect a turn or branch the conversation",
        "/terminal-setup" => "Check screen, color, keyboard and clipboard",
        "/start" => "Choose a task or set up FIXO",
        "/stream" => "Change response delivery or work around stream errors",
        "/style" => "Choose how detailed answers should be",
        "/effort" => "Adjust Groq GPT-OSS reasoning, speed and token use",
        "/overview" => "See project files and README locally",
        "/retry" => "Review the last failed prompt before resending",
        "/help" | "/commands" => "Browse commands",
        "/shortcuts" | "/keybinds" => "Show keyboard shortcuts",
        "/settings" | "/config" => "Customize appearance and accessibility",
        "/search" => "Search the conversation",
        "/sidebar" | "/dashboard" => "Toggle the session panel",
        "/exit" | "/quit" => "Quit FIXO",
        _ => "Command",
    }
}

impl Screen {
    pub fn line_command(&mut self, help: &'static str) -> Result<Option<&'static str>> {
        let names = help
            .split_whitespace()
            .filter(|s| s.starts_with('/'))
            .collect::<Vec<_>>();
        let rows = names
            .iter()
            .map(|c| format!("{c}   {}", description(c)))
            .collect::<Vec<_>>();
        Ok(self
            .choose("Commands · choose by name or description", &rows)?
            .map(|i| names[i]))
    }
    pub(super) fn palette(&mut self, help: &str) -> Result<Option<Input>> {
        let mut cmds = help
            .split_whitespace()
            .filter(|s| s.starts_with('/'))
            .collect::<Vec<_>>();
        let priority = [
            "/models",
            "/setup",
            "/start",
            "/overview",
            "/style",
            "/sessions",
            "/mode",
            "/settings",
            "/shortcuts",
            "/new",
            "/diff",
            "/search",
            "/sidebar",
        ];
        cmds.sort_by_key(|s| {
            priority
                .iter()
                .position(|x| x == s)
                .unwrap_or(priority.len())
        });
        let rows = cmds
            .iter()
            .map(|cmd| format!("{cmd:<18} {}", description(cmd)))
            .collect::<Vec<_>>();
        if let Some(i) = self.choose("Commands", &rows)? {
            let cmd = cmds[i];
            if matches!(
                cmd,
                "/models"
                    | "/terminal-setup"
                    | "/timeline"
                    | "/stream"
                    | "/effort"
                    | "/unlock"
                    | "/btw"
                    | "/drafts"
                    | "/editor"
                    | "/copy"
                    | "/start"
                    | "/overview"
                    | "/style"
                    | "/setup"
                    | "/sessions"
                    | "/mode"
                    | "/settings"
                    | "/shortcuts"
                    | "/search"
                    | "/sidebar"
                    | "/diff"
                    | "/usage"
                    | "/evidence"
                    | "/providers"
                    | "/theme"
            ) {
                if self.input.value == "/" {
                    self.input = Editor::default();
                }
                return Ok(Some(Input::Line(cmd.into())));
            }
            if !self.input.value.is_empty() && self.input.value != "/" && self.draft.is_none() {
                self.draft = Some(std::mem::take(&mut self.input));
            }
            self.prefill(format!("{cmd} "));
        }
        Ok(None)
    }
}
#[test]
fn suggestions_navigate_without_submitting_and_ignore_pastes() {
    let mut menu = Menu::default();
    let mut edit = Editor::default();
    edit.set("/mo".into());
    menu.sync(&edit, "/mode /models /model", &|_| vec![]);
    menu.step(false);
    menu.accept(&mut edit);
    assert_eq!(edit.value, "/model ");
    edit.set("inspect @sr".into());
    menu.sync(&edit, "/mode", &|_| vec!["src/".into()]);
    menu.accept(&mut edit);
    assert_eq!(edit.value, "inspect @src/");
    edit.pasted = true;
    menu.sync(&edit, "/mode", &|_| panic!("paste must not browse paths"));
    assert!(!menu.open());
}
