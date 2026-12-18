//! User-invoked conversation actions. No model tools or implicit disk exports.
use super::*;
use fixo_core::Message;
use fixo_tui::Screen;
use std::io::Write;

fn transcript(history: &[Message]) -> String {
    let mut out = String::from("# FIXO conversation\n");
    for message in history {
        let (who, text) = match message {
            Message::User { text } => ("You", text),
            Message::Assistant { reply } if reply.calls.is_empty() && !reply.text.is_empty() => {
                ("FIXO", &reply.text)
            }
            _ => continue,
        };
        // Quoted text cannot create images or raw HTML in a Markdown viewer.
        out.push_str(&format!("\n## {who}\n\n"));
        for line in display_text(text).lines() {
            out.push_str("    ");
            out.push_str(line);
            out.push('\n')
        }
    }
    out
}

impl Client<'_> {
    pub(super) fn export_session(&self, current: Option<&str>, file: &str) -> Result<String> {
        let id = current.context("Open a session before exporting.")?;
        let name = if file.is_empty() {
            format!("fixo-{}.md", fixo_storage::new_id())
        } else {
            file.to_owned()
        };
        ensure!(
            name.ends_with(".md")
                && name.len() <= 128
                && !name.contains(['/', '\\'])
                && !name.starts_with('.')
                && !name.trim().is_empty(),
            "Use /export notes.md with a new file name in this project."
        );
        let path = Path::new(&name);
        let rules = fixo_tools::Rules::load(self.home, self.root)?;
        rules.check("write_file", &name)?;
        let ws = fixo_workspace::Workspace::new(self.root)?;
        ws.ensure_editable(path)?;
        let target = ws.resolve(path)?;
        let (_, history) = self.store.session(self.root, id)?;
        let data = transcript(&history);
        let mut temp = tempfile::NamedTempFile::new_in(self.root)?;
        temp.write_all(data.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(target)
            .map_err(|e| e.error)
            .context("Cannot export. Choose a new writable Markdown filename.")?;
        Ok(format!(
            "Saved {name} · tool calls and results omitted · review before sharing"
        ))
    }

    pub(super) fn timeline(
        &self,
        screen: &mut Screen,
        current: &mut Option<String>,
        inline: bool,
    ) -> Result<()> {
        let id = current
            .as_deref()
            .context("Open a session with /sessions first.")?;
        let (_, history) = self.store.session(self.root, id)?;
        let turns = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                if let Message::User { text } = m {
                    Some((i, text))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        ensure!(!turns.is_empty(), "This session has no prompts.");
        let rows = turns
            .iter()
            .enumerate()
            .rev()
            .map(|(number, (_, prompt))| {
                let preview = display_text(prompt)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "Turn {}   {}",
                    number + 1,
                    preview.chars().take(140).collect::<String>()
                )
            })
            .collect::<Vec<_>>();
        let Some(i) = screen.choose("Timeline · newest first", &rows)? else {
            return Ok(());
        };
        let index = turns.len() - 1 - i;
        let (start, prompt) = turns[index];
        let end = turns.get(index + 1).map_or(history.len(), |t| t.0);
        let mut options = vec![
            "View prompt and answer".to_owned(),
            "Branch after this turn · keep files unchanged".to_owned(),
        ];
        if !inline {
            options.push("Edit prompt before resending".into())
        }
        match screen.choose(&format!("Turn {}", index + 1), &options)? {
            Some(0) => {
                screen.user(&display_text(prompt));
                for m in &history[start + 1..end] {
                    if let Message::Assistant { reply } = m
                        && reply.calls.is_empty()
                        && !reply.text.is_empty()
                    {
                        screen.assistant(&display_text(&reply.text))
                    }
                }
            }
            Some(1) => {
                let fork = self
                    .store
                    .fork(self.root, id, &history[..end], "Timeline branch")?;
                self.restore_screen(screen, &fork)?;
                *current = Some(fork);
                screen.push("Branched conversation · files unchanged");
            }
            Some(2) => {
                screen.restore_draft(&display_text(prompt));
                screen.push("Review the prompt and reattach any files before sending.");
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn aside(
        &self,
        question: &str,
        model: &str,
        token: &CancellationToken,
    ) -> Result<String> {
        ensure!(
            !question.trim().is_empty() && question.len() <= 8192,
            "Use /btw QUESTION for a short, independent question."
        );
        let provider = self.ready_provider(model, token).await?;
        let reply=provider.chat("Answer this standalone question briefly. No project files, tools or prior conversation are available.",
            &[Message::User{text:display_text(question)}],&[],token,&|_|{}).await?;
        ensure!(reply.calls.is_empty(), "Side questions cannot run tools.");
        let usage = reply.usage;
        let note = if usage.input_reports > 0 && usage.output_reports > 0 {
            format!(
                " · {} tokens",
                usage.input_tokens.saturating_add(usage.output_tokens)
            )
        } else {
            String::new()
        };
        Ok(format!(
            "Side answer · outside session{note}\n{}",
            display_text(&reply.text)
        ))
    }
}

#[test]
fn markdown_exports_only_redacted_conversation_text() {
    let content = transcript(&[
        Message::User {
            text: "SECRET=private-value".into(),
        },
        Message::Tool {
            id: "t".into(),
            text: "internal output".into(),
        },
        Message::Assistant {
            reply: fixo_core::Reply {
                text: "An answer\n![image](https://example.invalid)".into(),
                ..Default::default()
            },
        },
    ]);
    assert!(content.contains("    An answer\n    ![image]"));
    assert!(!content.contains("private-value") && !content.contains("internal output"));
}
