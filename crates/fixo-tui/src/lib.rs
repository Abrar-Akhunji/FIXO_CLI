//! Terminal ownership lives here. The agent sends events and never writes stdout.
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
pub struct Screen {
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    _guard: Option<Guard>,
    log: String,
    input: String,
    scroll: usize,
    history: Vec<String>,
    at: usize,
}
impl Screen {
    pub fn open(inline: bool) -> Result<Self> {
        let mut s = Self {
            terminal: None,
            _guard: None,
            log: String::new(),
            input: String::new(),
            scroll: 0,
            history: vec![],
            at: 0,
        };
        if !inline {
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
            self.log.drain(..self.log.ceil_char_boundary(40_000));
        }
    }
    fn draw(&mut self, title: &str, status: &str) -> Result<()> {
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
            let accent = Style::default().fg(Color::Cyan);
            f.render_widget(
                Paragraph::new(format!(" FIXO   {title}")).style(accent),
                head,
            );
            let rows = wrap(&self.log, body.width as usize);
            let end = rows.len().saturating_sub(
                self.scroll
                    .min(rows.len().saturating_sub(body.height as usize)),
            );
            f.render_widget(
                Paragraph::new(rows[end.saturating_sub(body.height as usize)..end].join("\n")),
                body,
            );
            f.render_widget(Paragraph::new(format!(" {status}")).style(accent), footer);
            let line = format!("› {}▏", self.input);
            let input = wrap(&line, prompt.width as usize);
            f.render_widget(
                Paragraph::new(
                    input[input.len().saturating_sub(prompt.height as usize)..].join("\n"),
                ),
                prompt,
            );
        })?;
        Ok(())
    }
    pub fn read(&mut self, title: &str) -> Result<Option<String>> {
        if self.terminal.is_none() {
            print!("› ");
            io::stdout().flush()?;
            let mut s = String::new();
            return Ok(if io::stdin().read_line(&mut s)? == 0 {
                None
            } else {
                Some(s.trim().into())
            });
        }
        loop {
            self.draw(
                title,
                "/help    Alt+Enter newline    ↑ history    Ctrl+C quit",
            )?;
            match event::read()? {
                event::Event::Key(k)
                    if k.kind == KeyEventKind::Press || k.kind == KeyEventKind::Repeat =>
                {
                    match k.code {
                        KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(None);
                        }
                        KeyCode::Char(c) => self.input.push(c),
                        KeyCode::Backspace => {
                            self.input.pop();
                        }
                        KeyCode::Enter
                            if k.modifiers
                                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                        {
                            self.input.push('\n')
                        }
                        KeyCode::Enter => {
                            let s = std::mem::take(&mut self.input);
                            self.history.push(s.clone());
                            self.at = self.history.len();
                            self.push(&format!("› {s}"));
                            return Ok(Some(s));
                        }
                        KeyCode::Esc => self.input.clear(),
                        KeyCode::Up | KeyCode::Down => {
                            self.at = if k.code == KeyCode::Up {
                                self.at.saturating_sub(1)
                            } else {
                                (self.at + 1).min(self.history.len())
                            };
                            self.input = self.history.get(self.at).cloned().unwrap_or_default()
                        }
                        KeyCode::PageUp => self.scroll = self.scroll.saturating_add(10),
                        KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
                        _ => {}
                    }
                }
                event::Event::Paste(s) => self.input.extend(
                    s.chars()
                        .filter(|c| !c.is_control() || *c == '\n')
                        .take(100_000),
                ),
                event::Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_add(3),
                    MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_sub(3),
                    _ => {}
                },
                _ => {}
            }
        }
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
        let mut status = String::from("Thinking…");
        loop {
            tokio::select! {
            result=&mut future=>return Ok(result),
            _=interval.tick()=>{
            while let Ok(e)=events.try_recv(){
            match e{
            Event::ToolStarted{name,..}=>status=format!("Running {name}"),
            Event::Checking{..}=>status="Verifying…".into(),
            Event::Text{..}=>status="Receiving response…".into(),
            _=>{}
            }
            }
            if self.terminal.is_some(){
            if event::poll(Duration::ZERO)?&&let event::Event::Key(k)=event::read()?&&(k.code==KeyCode::Esc||(k.code==KeyCode::Char('c')&&k.modifiers.contains(KeyModifiers::CONTROL))){cancel.cancel();}
            self.draw(title,&format!("{status}    Esc to cancel"))?;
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
        for (i, c) in line.char_indices() {
            let size = UnicodeWidthStr::width(c.encode_utf8(&mut [0; 4]));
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
