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
fn dialog_area(area: ratatui::layout::Rect, rows: usize) -> ratatui::layout::Rect {
    let width = area.width.min(88);
    let height = area.height.min(
        u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_add(7)
            .max(9),
    );
    ratatui::layout::Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

impl Screen {
    /// A local field that never enters chat, prompt history or paste attachments.
    pub fn model_id(&mut self, provider: &str) -> Result<Option<String>> {
        let Some(t) = self.terminal.as_mut() else {
            return Ok(None);
        };
        let mut input = Editor::default();
        loop {
            t.draw(|f| {
                let [top,field,hint] = Layout::vertical([
                    Constraint::Length(2), Constraint::Min(1), Constraint::Length(2)
                ]).areas(dialog_area(f.area(),2));
                f.render_widget(
                    Paragraph::new(format!(" Setup   3/4   ·   {provider}"))
                        .style(Style::default().fg(Color::LightCyan)),top
                );
                let block=Block::bordered().border_type(ratatui::widgets::BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Cyan)).title(" Model ID ");
                let area=block.inner(field);
                f.render_widget(block,field);
                f.render_widget(Paragraph::new(composer_view(&input, area.width.into(),area.height.into())),area);
                f.render_widget(Paragraph::new(" Enter continue   Esc cancel\n Enter a model ID only. Keep API keys out of this field."),hint);
                super::contrast(f,self.inverted);
            })?;
            match event::read()? {
                event::Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Enter if !input.value.trim().is_empty() => {
                        return Ok(Some(input.value.trim().to_owned()));
                    }
                    KeyCode::Left => input.left(),
                    KeyCode::Right => input.right(),
                    KeyCode::Home => input.at = 0,
                    KeyCode::End => input.at = input.value.len(),
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Char(c) if k.modifiers == KeyModifiers::CONTROL => input.control(c),
                    KeyCode::Char(c)
                        if !c.is_control() && input.value.len() + c.len_utf8() <= 512 =>
                    {
                        input.insert(c.encode_utf8(&mut [0; 4]))
                    }
                    _ => {}
                },
                event::Event::Paste(s)
                    if !s.trim().chars().any(char::is_control)
                        && s.trim().len() + input.value.len() <= 512 =>
                {
                    input.insert(s.trim())
                }
                _ => {}
            }
        }
    }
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
                let area = dialog_area(f.area(), rows.len());
                let title = fixo_telemetry::display_text(title);
                let header = format!(" {title}\n Search   {}▏", picker.query);
                let lines = wrap(&header, usize::from(area.width.max(1)));
                let height = (lines.len() as u16).clamp(1, (area.height / 3).max(1));
                let [bar, body, help] = Layout::vertical([
                    Constraint::Length(height),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .areas(area);
                f.render_widget(
                    Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::LightCyan)),
                    bar,
                );
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(ratatui::widgets::BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Cyan))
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
                        .highlight_style(
                            Style::default()
                                .fg(Color::LightCyan)
                                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                        );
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
        // Path's Debug representation already escapes control characters and
        // preserves non-UTF8 bytes. Do not escape the surrounding quotes twice.
        let paths = request
            .paths
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join("  ");
        let heading = format!(
            "Review edit   {}   {paths}",
            request.operation.escape_default()
        );
        let mut scroll = 0usize;
        let mut at = 0usize;
        let actions = [
            "Deny",
            "Allow once",
            "Same operation on these paths this task",
        ];
        let mut cached = None;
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
            if cached.as_ref().is_none_or(|(w, _)| *w != width) {
                cached = Some((width, super::diff::Patch::new(&request.preview, width)));
            }
            let Some((_, patch)) = &cached else {
                return Ok(EditChoice::Deny);
            };
            let rows = &patch.rows;
            let visible = (size.height as usize).saturating_sub(header.len() + 5);
            // A hunk jump may deliberately place the final hunk at the top,
            // even if there are fewer than a page of lines left.
            scroll = scroll.min(rows.len().saturating_sub(1));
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
                            .cloned()
                            .collect::<Vec<_>>(),
                    ),
                    body,
                );
                let mut state = ListState::default().with_selected(Some(at));
                let list = List::new(actions)
                    .highlight_symbol("› ")
                    .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
                f.render_stateful_widget(list, buttons, &mut state);
                f.render_widget(
                    Paragraph::new(format!(
                        "↑ ↓ choose   Enter confirm   Esc deny\nPgUp/PgDn   [ ] hunks   {}   {}/{}",
                        patch.summary(),
                        (scroll + visible).min(rows.len()),
                        rows.len()
                    )),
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
                    KeyCode::Char(']') => {
                        if let Some(next) = patch.hunks.iter().find(|&&i| i > scroll) {
                            scroll = *next;
                        }
                    }
                    KeyCode::Char('[') => {
                        scroll = patch
                            .hunks
                            .iter()
                            .rev()
                            .find(|&&i| i < scroll)
                            .copied()
                            .unwrap_or(0);
                    }
                    KeyCode::PageUp => scroll = scroll.saturating_sub(visible),
                    KeyCode::PageDown => {
                        let last_page = rows.len().saturating_sub(visible);
                        if scroll < last_page {
                            scroll = scroll.saturating_add(visible).min(last_page);
                        }
                    }
                    KeyCode::Home => scroll = 0,
                    KeyCode::End => scroll = rows.len().saturating_sub(visible),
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
