//! Credential editing borrows the caller's zeroizing buffer. No raw text is
//! copied into the screen editor, paste list or transcript.
use super::*;
use anyhow::{bail, ensure};
struct Secret<'a> {
    text: &'a mut String,
    cursor: usize,
}
impl Secret<'_> {
    fn mask(&self) -> String {
        let start = self.cursor.saturating_sub(24);
        let end = (self.cursor + 24).min(self.text.len());
        format!(
            "{}▏{}",
            "•".repeat(self.cursor - start),
            "•".repeat(end - self.cursor)
        )
    }
    fn handle(&mut self, event: event::Event) -> Result<bool> {
        match event {
            event::Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Esc => bail!("login cancelled"),
                KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    bail!("login cancelled")
                }
                KeyCode::Enter => {
                    ensure!(!self.text.is_empty(), "empty credential");
                    return Ok(true);
                }
                KeyCode::Backspace if self.cursor > 0 => {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
                KeyCode::Delete if self.cursor < self.text.len() => {
                    self.text.remove(self.cursor);
                }
                KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
                KeyCode::Home => self.cursor = 0,
                KeyCode::End => self.cursor = self.text.len(),
                KeyCode::Char(c)
                    if c.is_ascii_graphic()
                        && !k
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    ensure!(self.text.len() < 8192, "credential too long");
                    self.text.insert(self.cursor, c);
                    self.cursor += 1;
                }
                _ => {}
            },
            event::Event::Paste(pasted) => {
                let token = pasted.trim();
                ensure!(
                    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
                    "expected a single-line API key"
                );
                ensure!(self.text.len() + token.len() <= 8192, "credential too long");
                self.text.insert_str(self.cursor, token);
                self.cursor += token.len();
            }
            _ => {}
        }
        Ok(false)
    }
}
impl Screen {
    pub fn secret(&mut self, provider: &str, value: &mut String) -> Result<()> {
        ensure!(self.terminal.is_some(), "secret input requires a terminal");
        ensure!(
            value.is_empty(),
            "credential editor requires an empty buffer"
        );
        let mut editor = Secret {
            text: value,
            cursor: 0,
        };
        let terminal = self.terminal.as_mut().context("terminal unavailable")?;
        loop {
            terminal.draw(|f| {
                let [header, body, help] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .areas(f.area());
                f.render_widget(
                    Paragraph::new(format!(" Save a key for {provider}")),
                    header,
                );
                f.render_widget(Paragraph::new(editor.mask()), body);
                f.render_widget(
                    Paragraph::new(" Input hidden    Enter save    Esc cancel"),
                    help,
                );
                super::finish(f, self.inverted, self.ui.mono);
            })?;
            if editor.handle(event::read()?)? {
                return Ok(());
            }
        }
    }
}
use anyhow::Context;
#[test]
fn masked_paste_never_submits_and_cursor_edits_change_only_the_credential() -> Result<()> {
    let mut buffer = String::new();
    let mut editor = Secret {
        text: &mut buffer,
        cursor: 0,
    };
    let key = |code| event::Event::Key(event::KeyEvent::new(code, KeyModifiers::NONE));
    assert!(!editor.handle(event::Event::Paste("example\r\n".into()))?);
    assert!(!editor.handle(event::Event::Paste("-abc".into()))?);
    assert!(!editor.mask().contains("example"));
    for code in [
        KeyCode::Left,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Char('!'),
        KeyCode::Home,
        KeyCode::Right,
        KeyCode::Char('x'),
        KeyCode::End,
    ] {
        assert!(!editor.handle(key(code))?);
    }
    assert!(
        editor
            .handle(event::Event::Paste("invalid\nmultiline".into()))
            .is_err()
    );
    assert!(
        editor
            .handle(event::Event::Paste("x".repeat(8192)))
            .is_err()
    );
    assert_eq!(editor.text, "exxample-a!");
    assert!(editor.handle(key(KeyCode::Enter))?);
    assert!(editor.handle(key(KeyCode::Esc)).is_err());
    Ok(())
}
