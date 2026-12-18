use super::*;
use ratatui::{
    style::Modifier,
    widgets::{Block, Borders, List, ListItem, ListState},
};
#[derive(Default)]
struct Picker {
    query: String,
    at: usize,
}
impl Picker {
    fn matching(&self, rows: &[String]) -> Vec<usize> {
        let query = self.query.to_lowercase();
        rows.iter()
            .enumerate()
            .filter(|(_, r)| r.to_lowercase().contains(&query))
            .map(|(i, _)| i)
            .collect()
    }
    fn step(&mut self, n: isize, count: usize) {
        self.at = self
            .at
            .saturating_add_signed(n)
            .min(count.saturating_sub(1))
    }
    fn append(&mut self, s: &str) {
        self.query.extend(
            s.chars()
                .filter(|c| !c.is_control())
                .take(128usize.saturating_sub(self.query.len())),
        );
        self.at = 0;
    }
}
impl Screen {
    pub fn choose(&mut self, title: &str, rows: &[String]) -> Result<Option<usize>> {
        let Some(t) = self.terminal.as_mut() else {
            return Ok(None);
        };
        let mut picker = Picker::default();
        loop {
            let found = picker.matching(rows);
            let mut state =
                ListState::default().with_selected((!found.is_empty()).then_some(picker.at));
            t.draw(|f| {
                let area = f.area();
                let header = format!(" {title}   Search   {}▏", picker.query);
                let lines = wrap(&header, usize::from(area.width.max(1)));
                let height = (lines.len() as u16).clamp(1, (area.height / 3).max(1));
                let [bar, body, help] = Layout::vertical([
                    Constraint::Length(height),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .areas(f.area());
                f.render_widget(
                    Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::Cyan)),
                    bar,
                );
                let block = Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" {} matches ", found.len()));
                if found.is_empty() {
                    f.render_widget(Paragraph::new("No matches").block(block), body)
                } else {
                    let width = usize::from(body.width.saturating_sub(4).max(1));
                    let visible = found.iter().map(|&i| {
                        let text = fixo_telemetry::display_text(&rows[i]);
                        ListItem::new(wrap(&text, width).join("\n"))
                    });
                    let list = List::new(visible)
                        .block(block)
                        .highlight_symbol("› ")
                        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
                    f.render_stateful_widget(list, body, &mut state);
                }
                f.render_widget(Paragraph::new(" ↑ ↓ move   Enter select   Esc close"), help);
                super::contrast(f, self.inverted);
            })?;
            match event::read()? {
                event::Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Enter if !found.is_empty() => {
                        return Ok(found.get(picker.at).copied());
                    }
                    KeyCode::Char(c) => picker.append(&c.to_string()),
                    KeyCode::Backspace => {
                        picker.query.pop();
                        picker.at = 0;
                    }
                    KeyCode::Up => picker.step(-1, found.len()),
                    KeyCode::Down => picker.step(1, found.len()),
                    KeyCode::PageUp => picker.step(-8, found.len()),
                    KeyCode::PageDown => picker.step(8, found.len()),
                    _ => {}
                },
                event::Event::Paste(text) => picker.append(&text),
                event::Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollDown => picker.step(1, found.len()),
                    MouseEventKind::ScrollUp => picker.step(-1, found.len()),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}
impl Screen {
    /// Deny on close, escape, undersized display, or cancellation. Ignore paste
    /// and repeat events. Never truncate a path at the approval boundary.
    pub(super) fn review(
        &mut self,
        request: &fixo_core::EditPrompt,
        cancel: &CancellationToken,
    ) -> Result<fixo_core::EditChoice> {
        use fixo_core::EditChoice;
        let Some(t) = &mut self.terminal else {
            return Ok(EditChoice::Deny);
        };
        let heading = format!("Review edit   {}   {:?}", request.operation, request.paths)
            .chars()
            .flat_map(|c| c.escape_default())
            .collect::<String>();
        let mut scroll = 0usize;
        let mut at = 0usize;
        let actions = [
            "Deny",
            "Allow once",
            "Same operation on these paths this task",
        ];
        loop {
            let size = t.size()?;
            if size.width < 48 || size.height < 9 || cancel.is_cancelled() {
                return Ok(EditChoice::Deny);
            }
            let width = size.width as usize;
            let header = wrap(&heading, width);
            if header.len() + 7 > size.height as usize {
                return Ok(EditChoice::Deny);
            }
            let rows = wrap(&request.preview, width);
            let visible = (size.height as usize).saturating_sub(header.len() + 5);
            scroll = scroll.min(rows.len().saturating_sub(visible));
            t.draw(|f| {
                let [title, body, buttons, help] = Layout::vertical([
                    Constraint::Length(header.len() as u16),
                    Constraint::Min(1),
                    Constraint::Length(3),
                    Constraint::Length(2),
                ])
                .areas(f.area());
                f.render_widget(
                    Paragraph::new(header.join("\n")).style(Style::default().fg(Color::Yellow)),
                    title,
                );
                f.render_widget(
                    Paragraph::new(
                        rows.iter()
                            .skip(scroll)
                            .take(visible)
                            .copied()
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    body,
                );
                let mut state = ListState::default().with_selected(Some(at));
                let list = List::new(actions)
                    .highlight_symbol("› ")
                    .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
                f.render_stateful_widget(list, buttons, &mut state);
                f.render_widget(
                    Paragraph::new(
                        "↑ ↓ choose   Enter confirm   Esc deny\nPgUp/PgDn review changes",
                    ),
                    help,
                );
                super::contrast(f, self.inverted);
            })?;
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            if let event::Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                match key.code {
                    KeyCode::Esc => return Ok(EditChoice::Deny),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        cancel.cancel();
                        return Ok(EditChoice::Deny);
                    }
                    KeyCode::PageUp => scroll = scroll.saturating_sub(visible),
                    KeyCode::PageDown => scroll = scroll.saturating_add(visible),
                    KeyCode::Up => at = at.saturating_sub(1),
                    KeyCode::Down => at = (at + 1).min(2),
                    KeyCode::Enter => {
                        return Ok([EditChoice::Deny, EditChoice::Once, EditChoice::ThisTask][at]);
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_search_and_scroll_always_map_to_original_rows() {
        let rows = ["one", "selected two", "three", "selected four"].map(str::to_owned);
        let mut p = Picker::default();
        p.append("SELECTED\n");
        let matches = p.matching(&rows);
        assert_eq!(matches, [1, 3]);
        p.step(9, matches.len());
        assert_eq!(matches[p.at], 3);
        p.append("no match");
        assert!(p.matching(&rows).is_empty());
        assert_eq!(p.at, 0);
    }
}
