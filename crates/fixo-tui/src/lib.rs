//! Terminal ownership lives here. The agent sends events and never writes stdout.
mod activity;
pub use activity::activity_channel;
mod completion;
mod dialog;
mod markdown;
use anyhow::Result;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyCode, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use fixo_core::Event;
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Style},
    widgets::Paragraph,
};
use std::{
    io::{self, Stdout, Write},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        restore()
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Line(String),
    Timeout,
    Closed,
}
#[derive(Default)]
struct Editor {
    pasted: bool,
    value: String,
    at: usize,
}
impl Editor {
    fn insert(&mut self, text: &str) {
        self.value.insert_str(self.at, text);
        self.at += text.len();
    }
    fn left(&mut self) {
        self.at = self.value[..self.at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |p| p.0);
    }
    fn right(&mut self) {
        self.at += self.value[self.at..]
            .graphemes(true)
            .next()
            .map_or(0, str::len);
    }
    fn backspace(&mut self) {
        let end = self.at;
        self.left();
        self.value.drain(self.at..end);
    }
    fn delete(&mut self) {
        let at = self.at;
        self.right();
        self.value.drain(at..self.at);
        self.at = at;
    }
    fn set(&mut self, text: String) {
        self.pasted = false;
        self.at = text.len();
        self.value = text;
    }
    fn display(&self) -> String {
        let (left, right) = self.value.split_at(self.at);
        format!("› {left}▏{right}")
    }
}
// Recolor the complete frame after rendering, including dialogs and
// markdown spans that override widget styles.
fn contrast(frame: &mut ratatui::Frame<'_>, inverted: bool) {
    if !inverted {
        return;
    }
    for cell in &mut frame.buffer_mut().content {
        cell.bg = Color::White;
        cell.fg = match cell.fg {
            Color::LightRed | Color::Red => Color::Rgb(125, 15, 34),
            Color::LightGreen | Color::Green => Color::Rgb(0, 78, 35),
            Color::LightMagenta | Color::Magenta => Color::Rgb(88, 35, 114),
            Color::LightBlue | Color::Cyan | Color::LightCyan => Color::Rgb(0, 50, 100),
            _ => Color::Black,
        };
        cell.modifier.remove(ratatui::style::Modifier::DIM);
    }
}
pub struct Screen {
    prompts: Option<tokio::sync::mpsc::Receiver<fixo_core::LocalPrompt>>,
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    _guard: Option<Guard>,
    log: String,
    input: Editor,
    inverted: bool,
    pastes: Vec<String>,
    lines: Option<std::sync::mpsc::Receiver<io::Result<String>>>,
    scroll: usize,
    history: Vec<String>,
    at: usize,
}
impl Screen {
    pub fn open(inline: bool) -> Result<Self> {
        let mut s = Self {
            prompts: None,
            terminal: None,
            _guard: None,
            log: String::new(),
            input: Editor::default(),
            inverted: false,
            pastes: vec![],
            lines: None,
            scroll: 0,
            history: vec![],
            at: 0,
        };
        if inline {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            std::thread::spawn(move || {
                for line in io::stdin().lines() {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            s.lines = Some(rx);
        } else {
            terminal::enable_raw_mode()?;
            s._guard = Some(Guard);
            execute!(
                io::stdout(),
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste
            )?;
            s.terminal = Some(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        }
        Ok(s)
    }
    pub fn toggle_theme(&mut self) -> &'static str {
        self.inverted = !self.inverted;
        if self.inverted {
            "High contrast"
        } else {
            "Dark"
        }
    }
    pub fn pastes(&self) -> String {
        if self.pastes.is_empty() {
            return "No paste attachments".into();
        }
        self.pastes
            .iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "#{}   {} lines   {} bytes   /view {}   /edit {}",
                    i + 1,
                    s.lines().count(),
                    s.len(),
                    i + 1,
                    i + 1
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn paste(&mut self, text: &str) {
        let clean = completion::paste_text(text);
        if clean.is_empty() {
            return;
        }
        self.input.pasted = true;
        if self.pastes.len() < 32 {
            self.pastes.push(clean.clone());
        }
        self.input.insert(&clean);
    }
    fn paste_at(&self, id: usize) -> Result<&str> {
        self.pastes
            .get(
                id.checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("invalid paste id"))?,
            )
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("paste not found"))
    }
    pub fn view_paste(&self, id: usize) -> Result<String> {
        let text = self.paste_at(id)?;
        Ok(format!(
            "Paste #{id} · {} lines\n{text}",
            text.lines().count()
        ))
    }
    pub fn clear_pastes(&mut self) {
        self.pastes.clear();
    }
    pub fn edit_paste(&mut self, id: usize) -> Result<()> {
        self.input.set(self.paste_at(id)?.to_owned());
        self.input.pasted = true;
        Ok(())
    }
    pub fn prefill(&mut self, input: String) {
        self.input.set(input);
    }
    pub fn clear(&mut self) {
        self.clear_pastes();
        self.log.clear();
        self.scroll = 0;
    }
    pub fn push(&mut self, text: &str) {
        let safe: String = text
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n')
            .collect();
        if self.terminal.is_none() {
            println!("{safe}");
            return;
        }
        self.log.push_str(&safe);
        self.log.push('\n');
        self.scroll = 0;
        if self.log.len() > 160_000 {
            self.log
                .drain(..self.log.ceil_char_boundary(self.log.len() - 120_000));
        }
    }
    fn draw(&mut self, title: &str, status: &str, preview: &str) -> Result<()> {
        let Some(t) = self.terminal.as_mut() else {
            return Ok(());
        };
        t.draw(|f| {
            let [head, body, footer, prompt] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(3),
            ])
            .areas(f.area());
            let accent = if self.inverted {
                Style::default().bg(Color::White).fg(Color::Black)
            } else {
                Style::default().fg(Color::Cyan)
            };
            f.render_widget(
                Paragraph::new(format!(" FIXO   {title}")).style(accent),
                head,
            );
            let mut rows = wrap(&self.log, body.width.saturating_sub(2) as usize);
            rows.extend(wrap(preview, body.width.saturating_sub(2) as usize));
            self.scroll = self
                .scroll
                .min(rows.len().saturating_sub(body.height as usize));
            let end = rows.len().saturating_sub(
                self.scroll
                    .min(rows.len().saturating_sub(body.height as usize)),
            );
            let start = end.saturating_sub(body.height as usize);
            let code = rows[..start]
                .iter()
                .filter(|r| r.trim_start().starts_with("```"))
                .count()
                % 2
                == 1;
            f.render_widget(
                Paragraph::new(markdown::render(
                    &rows[start..end],
                    code,
                    body.width as usize,
                )),
                body,
            );
            if rows.len() > body.height as usize && body.width > 1 {
                use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
                let mut rail = ScrollbarState::new(rows.len())
                    .position(start)
                    .viewport_content_length(body.height as usize);
                f.render_stateful_widget(
                    Scrollbar::new(ScrollbarOrientation::VerticalRight),
                    body,
                    &mut rail,
                )
            }
            f.render_widget(Paragraph::new(format!(" {status}")).style(accent), footer);
            let line = self.input.display();
            let input = wrap(&line, prompt.width as usize);
            let cursor = input
                .iter()
                .position(|row| row.contains('▏'))
                .unwrap_or_default();
            let start = (cursor + 1).saturating_sub(prompt.height as usize);
            f.render_widget(Paragraph::new(input[start..].join("\n")), prompt);
            contrast(f, self.inverted);
        })?;
        Ok(())
    }
    /// Read a credential without ever putting it in the editor, the log, or
    /// command history. Bracketed paste cannot inject an Enter key.
    pub fn secret(&mut self, provider: &str, value: &mut String) -> Result<()> {
        anyhow::ensure!(self.terminal.is_some(), "secret input requires a terminal");
        self.draw(
            &format!("Save a key for {provider}"),
            "Input hidden    Enter save    Esc cancel",
            "",
        )?;
        loop {
            match event::read()? {
                event::Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Esc => anyhow::bail!("login cancelled"),
                    KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        anyhow::bail!("login cancelled")
                    }
                    KeyCode::Enter => return Ok(()),
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Char(c) if !c.is_control() => value.push(c),
                    _ => {}
                },
                event::Event::Paste(paste) => value.push_str(paste.trim_end_matches(['\n', '\r'])),
                _ => {}
            }
            anyhow::ensure!(value.len() <= 8192, "credential too long");
        }
    }
    pub fn read(
        &mut self,
        title: &str,
        deadline: Option<std::time::Instant>,
        help: &str,
        paths: impl Fn(&str) -> Vec<String>,
    ) -> Result<Input> {
        if let Some(lines) = &self.lines {
            print!("› ");
            io::stdout().flush()?;
            let line = if let Some(end) = deadline {
                match lines.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
                    Ok(line) => line?,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Ok(Input::Timeout),
                    Err(_) => return Ok(Input::Closed),
                }
            } else {
                match lines.recv() {
                    Ok(line) => line?,
                    Err(_) => return Ok(Input::Closed),
                }
            };
            return Ok(Input::Line(line));
        }
        loop {
            self.draw(title, &self.suggest(help), "")?;
            if let Some(end) = deadline
                && !event::poll(end.saturating_duration_since(std::time::Instant::now()))?
            {
                return Ok(Input::Timeout);
            }
            match event::read()? {
                event::Event::Key(k)
                    if k.kind == KeyEventKind::Press || k.kind == KeyEventKind::Repeat =>
                {
                    match k.code {
                        KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(Input::Closed);
                        }
                        KeyCode::Char('r') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.recall()?
                        }
                        KeyCode::Tab => self.complete(help, &paths)?,
                        KeyCode::Left => self.input.left(),
                        KeyCode::Right => self.input.right(),
                        KeyCode::Home => self.input.at = 0,
                        KeyCode::End => self.input.at = self.input.value.len(),
                        KeyCode::Delete => self.input.delete(),
                        KeyCode::Char(c) => self.input.insert(c.encode_utf8(&mut [0; 4])),
                        KeyCode::Backspace => self.input.backspace(),
                        KeyCode::Enter
                            if k.modifiers
                                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                        {
                            self.input.insert("\n")
                        }
                        KeyCode::Enter => {
                            let submitted = std::mem::take(&mut self.input);
                            let s = submitted.value;
                            if !submitted.pasted {
                                self.remember(&s);
                            } else {
                                self.at = self.history.len();
                            }
                            self.push(&fixo_telemetry::display_text(&format!("› {s}")));
                            return Ok(Input::Line(s));
                        }
                        KeyCode::Esc => self.input = Editor::default(),
                        KeyCode::Up | KeyCode::Down => {
                            self.at = if k.code == KeyCode::Up {
                                self.at.saturating_sub(1)
                            } else {
                                (self.at + 1).min(self.history.len())
                            };
                            self.input
                                .set(self.history.get(self.at).cloned().unwrap_or_default())
                        }
                        KeyCode::PageUp => self.scroll = self.scroll.saturating_add(10),
                        KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
                        _ => {}
                    }
                }
                event::Event::Paste(s) => self.paste(&s),
                event::Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_add(3),
                    MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_sub(3),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    pub fn approvals(&mut self) -> Option<tokio::sync::mpsc::Sender<fixo_core::LocalPrompt>> {
        self.terminal.as_ref()?;
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.prompts = Some(rx);
        Some(tx)
    }
    pub async fn wait<T>(
        &mut self,
        title: &str,
        future: impl std::future::Future<Output = T>,
        cancel: &CancellationToken,
        mut events: tokio::sync::mpsc::Receiver<Event>,
    ) -> Result<T> {
        tokio::pin!(future);
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut activity = activity::Activity::default();
        let started = std::time::Instant::now();
        loop {
            tokio::select! {
            result=&mut future=>return Ok(result),
            _=tokio::signal::ctrl_c(),if self.terminal.is_none()&&!cancel.is_cancelled()=>cancel.cancel(),
            _=interval.tick()=>{
            while let Ok(e)=events.try_recv(){activity.apply(e);}
            if let Some(prompt)=self.prompts.as_mut().and_then(|rx|rx.try_recv().ok()){
            match prompt {
                fixo_core::LocalPrompt::Edit(edit)=>{
                    let choice=self.review(&edit,cancel)?;
                    (edit.decide)(choice);
                }
                fixo_core::LocalPrompt::Question{question,options,decide}=>{
                    let title=format!("Question • {question}");
                    let choice=self.choose(&title,&options)?;
                    decide(choice);
                }
            }
            }
            if self.terminal.is_some(){
            if event::poll(Duration::ZERO)?&&let event::Event::Key(k)=event::read()?&&(k.code==KeyCode::Esc||(k.code==KeyCode::Char('c')&&k.modifiers.contains(KeyModifiers::CONTROL))){cancel.cancel();}
            self.draw(title,&activity.status(started.elapsed(),cancel.is_cancelled()),&activity.preview)?;
            }
            }
            }
        }
    }
}
fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut lines = vec![];
    for line in text.lines() {
        let mut start = 0;
        let mut cols = 0;
        for (i, c) in line.grapheme_indices(true) {
            let size = UnicodeWidthStr::width(c);
            if i > start && cols + size > width {
                lines.push(&line[start..i]);
                start = i;
                cols = 0
            }
            cols += size;
        }
        lines.push(&line[start..]);
    }
    lines
}
#[test]
fn wraps_wide_input() {
    assert_eq!(wrap("ab中cd", 4), vec!["ab中", "cd"]);
}

#[cfg(test)]
#[test]
fn editing_preserves_unicode_boundaries() {
    let mut editor = Editor::default();
    editor.insert("ab中");
    editor.left();
    editor.insert("🙂");
    assert_eq!(editor.display(), "› ab🙂▏中");
    editor.backspace();
    editor.delete();
    editor.right();
    assert_eq!(editor.value, "ab");
    editor.left();
    editor.left();
    editor.backspace();
    assert_eq!(editor.at, 0);
    editor.insert("👩🏽‍💻");
    editor.backspace();
    assert_eq!(editor.value, "ab");
}

#[cfg(test)]
#[test]
fn high_contrast_applies_to_every_cell_and_preserves_diff_semantics() -> Result<()> {
    use ratatui::backend::TestBackend;
    let mut terminal = Terminal::new(TestBackend::new(14, 5))?;
    terminal.draw(|frame| {
        frame.render_widget(
            Paragraph::new("+diff").style(Style::default().fg(Color::LightGreen)),
            ratatui::layout::Rect::new(0, 0, 5, 1),
        );
        contrast(frame, true);
    })?;
    let buf = terminal.backend().buffer();
    assert!(
        buf.content
            .iter()
            .all(|cell| cell.bg == Color::White && cell.fg != Color::White)
    );
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0, 78, 35));
    assert_eq!(buf[(10, 4)].fg, Color::Black);
    Ok(())
}
