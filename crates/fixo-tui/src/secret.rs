//! Credential editing borrows the caller's zeroizing buffer. No raw text is
//! copied into the screen editor, paste list or transcript.
use super::*;
use anyhow::{bail, ensure};
struct Secret<'a> {
    text: &'a mut String,
    cursor: usize,
    phrase: bool,
}
impl Secret<'_> {
    fn mask(&self) -> String {
        let left = self.text[..self.cursor].chars().rev().take(24).count();
        let right = self.text[self.cursor..].chars().take(24).count();
        format!("{}▏{}", "•".repeat(left), "•".repeat(right))
    }
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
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
                    self.cursor = self.previous();
                    self.text.remove(self.cursor);
                }
                KeyCode::Delete if self.cursor < self.text.len() => {
                    self.text.remove(self.cursor);
                }
                KeyCode::Left => self.cursor = self.previous(),
                KeyCode::Right => {
                    self.cursor = self.cursor
                        + self.text[self.cursor..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                }
                KeyCode::Home => self.cursor = 0,
                KeyCode::End => self.cursor = self.text.len(),
                KeyCode::Char(c)
                    if (c.is_ascii_graphic() || (self.phrase && !c.is_control()))
                        && !k
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    ensure!(
                        self.text.len() + c.len_utf8() <= 8192,
                        "credential too long"
                    );
                    self.text.insert(self.cursor, c);
                    self.cursor += c.len_utf8();
                }
                _ => {}
            },
            event::Event::Paste(pasted) => {
                let pasted = zeroize::Zeroizing::new(pasted);
                let token = if self.phrase {
                    pasted.as_str()
                } else {
                    pasted.trim()
                };
                ensure!(
                    !token.is_empty()
                        && token
                            .chars()
                            .all(|c| c.is_ascii_graphic() || (self.phrase && !c.is_control())),
                    "Paste a single line of text"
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
        self.secret_field(&format!("API key for {provider}"), value, false)
    }
    pub fn passphrase(&mut self, label: &str, value: &mut String) -> Result<()> {
        self.secret_field(label, value, true)
    }
    fn secret_field(&mut self, label: &str, value: &mut String, phrase: bool) -> Result<()> {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal() && !self.reading,
            "secret input requires a terminal"
        );
        ensure!(
            value.is_empty(),
            "credential editor requires an empty buffer"
        );
        let mut editor = Secret {
            text: value,
            phrase,
            cursor: 0,
        };
        let Some(terminal) = self.terminal.as_mut() else {
            struct RestoreEcho;
            impl Drop for RestoreEcho {
                fn drop(&mut self) {
                    let _ = terminal::disable_raw_mode();
                    let _ = writeln!(io::stdout());
                }
            }
            terminal::enable_raw_mode()?;
            let _restore = RestoreEcho;
            print!("{label}. Input hidden. Enter continues. Esc cancels. ");
            io::stdout().flush()?;
            loop {
                if editor.handle(event::read()?)? {
                    return Ok(());
                }
            }
        };
        loop {
            terminal.draw(|f| {
                let [header, body, help] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .areas(f.area());
                f.render_widget(Paragraph::new(format!(" {label}")), header);
                f.render_widget(Paragraph::new(editor.mask()), body);
                f.render_widget(
                    Paragraph::new(" Input hidden    Enter continue    Esc cancel"),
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
#[test]
fn masked_paste_never_submits_and_cursor_edits_change_only_the_credential() -> Result<()> {
    let mut buffer = String::new();
    let mut editor = Secret {
        text: &mut buffer,
        phrase: false,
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
