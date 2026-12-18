//! In-memory draft editing. Credential fields use a separate editor.
use super::*;
use anyhow::{Context, ensure};
use std::{collections::VecDeque, process::Command};

#[derive(Default)]
pub(super) struct Drafts {
    saved: Vec<Editor>,
    undo: VecDeque<Editor>,
    redo: VecDeque<Editor>,
    typing: bool,
}

impl Drafts {
    pub fn reset(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.typing = false;
    }
    pub fn checkpoint(&mut self, editor: &Editor, typing: bool) {
        if !typing || !self.typing {
            if self.undo.len() >= 40 {
                self.undo.pop_front();
            }
            self.undo.push_back(editor.clone());
        }
        self.typing = typing;
        self.redo.clear();
    }
    pub fn boundary(&mut self) {
        self.typing = false;
    }
    pub fn undo(&mut self, editor: &mut Editor, redo: bool) {
        self.typing = false;
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(previous) = from.pop_back() {
            to.push_back(std::mem::replace(editor, previous))
        }
    }
}

impl Screen {
    pub fn stash(&mut self) {
        if self.input.value.trim().is_empty() {
            self.push("Type a draft, then press Ctrl+X S to save it.");
            return;
        }
        if self.drafts.saved.len() >= 10 {
            self.push("Ten drafts saved. Use /drafts to restore one first.");
            return;
        }
        self.drafts.saved.push(std::mem::take(&mut self.input));
        self.drafts.reset();
        self.draft = None;
        self.at = self.history.len();
        self.push("Draft saved in memory · Ctrl+X R or /drafts to restore");
    }
    pub fn pick_draft(&mut self) -> Result<()> {
        let choices = self
            .drafts
            .saved
            .iter()
            .rev()
            .map(|e| {
                let safe = fixo_telemetry::display_text(&e.value);
                header::clip(&safe.split_whitespace().collect::<Vec<_>>().join(" "), 100)
            })
            .collect::<Vec<_>>();
        if choices.is_empty() {
            self.push("No saved drafts · Ctrl+X S saves the current prompt");
            return Ok(());
        }
        if let Some(i) = self.choose("Drafts · restore to composer", &choices)? {
            let next = self.drafts.saved.remove(choices.len() - 1 - i);
            let previous = std::mem::replace(&mut self.input, next);
            if !previous.value.is_empty() {
                self.drafts.saved.push(previous);
            }
            self.draft = None;
            self.at = self.history.len();
            self.drafts.reset();
        }
        Ok(())
    }

    /// Run the user's explicit editor directly, with a private, disposable file.
    /// Never interpret the draft or editor string as a shell command.
    pub fn external_editor(&mut self) -> Result<()> {
        ensure!(
            self.terminal.is_some(),
            "Use full-screen mode to edit a draft."
        );
        let value = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("EDITOR").ok())
            .context("Set VISUAL or EDITOR to a terminal editor, then use /editor.")?;
        let words = if std::path::Path::new(&value).is_absolute()
            && std::path::Path::new(&value).is_file()
        {
            vec![value]
        } else {
            shlex::split(&value).context("Invalid editor configuration")?
        };
        let (exe, args) = words.split_first().context("No editor configured")?;
        ensure!(
            std::path::Path::new(exe).is_absolute() || !exe.contains(['/', '\\']),
            "Use an installed editor or an absolute path."
        );
        let dir = tempfile::Builder::new().prefix("fixo-draft-").tempdir()?;
        let path = dir.path().join("prompt.md");
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .create_new(true)
            .write(true)
            .open(&path)?
            .write_all(self.input.value.as_bytes())?;
        restore();
        let result = Command::new(exe)
            .args(args)
            .arg(&path)
            .current_dir(dir.path())
            .status();
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
        if !self.ui.mouse_off {
            execute!(io::stdout(), EnableMouseCapture)?;
        }
        if let Some(t) = &mut self.terminal {
            t.clear()?;
        }
        ensure!(
            result.context("Could not launch editor")?.success(),
            "Editor cancelled · original draft kept"
        );
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= 100_000,
            "Expected a plain text draft up to 100 KB"
        );
        let edited = std::fs::read_to_string(&path)?;
        let text = completion::paste_text(&edited);
        if text != self.input.value {
            self.drafts.checkpoint(&self.input, false);
            self.input.value = text;
            self.input.at = self.input.value.len();
            self.input.pasted = true;
        }
        Ok(())
    }
}

#[test]
fn undo_and_redo_preserve_cursor_attachments_and_privacy() {
    let mut editor = Editor::default();
    let mut edits = Drafts::default();
    editor.set("@lib.rs ".into());
    editor.files.push("lib.rs".into());
    for s in ["🦀", "中"] {
        edits.checkpoint(&editor, true);
        editor.insert(s);
    }
    editor.pasted = true;
    edits.undo(&mut editor, false);
    assert_eq!(editor.value, "@lib.rs ");
    assert_eq!(editor.at, editor.value.len());
    assert_eq!(editor.files, ["lib.rs"]);
    edits.undo(&mut editor, true);
    assert_eq!(editor.value, "@lib.rs 🦀中");
    assert!(editor.pasted);
    edits.undo(&mut editor, false);
    edits.checkpoint(&editor, true);
    editor.insert("new");
    edits.undo(&mut editor, true);
    assert_eq!(editor.value, "@lib.rs new");
}
