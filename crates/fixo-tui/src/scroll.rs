//! Scroll offsets count from the most recent message. Rail positions count from the top.
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Scroll {
    body: Rect,
    max: usize,
    offset: usize,
    last: Option<(Instant, bool, usize)>,
}
impl Scroll {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn viewport(&mut self, body: Rect, rows: usize) -> std::ops::Range<usize> {
        self.body = body;
        self.max = rows.saturating_sub(body.height as usize);
        self.offset = self.offset.min(self.max);
        let end = rows - self.offset;
        end.saturating_sub(body.height as usize)..end
    }
    pub fn jump(&mut self, index: usize) {
        self.offset = self.max.saturating_sub(index);
        self.last = None;
    }
    pub fn page(&mut self, up: bool) {
        self.move_by(up, usize::from(self.body.height.saturating_sub(1).max(1)));
    }
    fn move_by(&mut self, up: bool, amount: usize) {
        self.offset = if up {
            self.offset.saturating_add(amount).min(self.max)
        } else {
            self.offset.saturating_sub(amount)
        };
    }
    pub fn mouse(&mut self, event: MouseEvent, now: Instant) {
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = event.kind == MouseEventKind::ScrollUp;
                let amount = self
                    .last
                    .filter(|(when, dir, _)| {
                        *dir == up
                            && now.saturating_duration_since(*when) < Duration::from_millis(90)
                    })
                    .map_or(3, |(_, _, last)| (last + 2).min(12));
                self.last = Some((now, up, amount));
                self.move_by(up, amount);
            }
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left)
                if self.body.width > 1
                    && self.body.height > 1
                    && event.column == self.body.right() - 1
                    && (self.body.y..self.body.bottom()).contains(&event.row) =>
            {
                let height = usize::from(self.body.height - 1);
                let y = usize::from(event.row - self.body.y);
                self.offset = self.max - (self.max * y + height / 2) / height;
                self.last = None;
            }
            _ => {}
        }
    }
}
#[test]
fn wheel_accelerates_and_drag_maps_to_both_ends_of_the_transcript() {
    let mut scroll = Scroll::default();
    let body = Rect::new(0, 1, 40, 11);
    let now = Instant::now();
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    assert_eq!(scroll.viewport(body, 111), 100..111);
    for offset in [3, 8, 15] {
        scroll.mouse(mouse(MouseEventKind::ScrollUp, 10, 4), now);
        assert_eq!(scroll.offset, offset);
    }
    scroll.mouse(mouse(MouseEventKind::ScrollDown, 10, 4), now);
    assert_eq!(scroll.offset, 12);
    for (row, expected) in [(1, 0), (6, 50), (11, 100)] {
        scroll.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 39, row), now);
        assert_eq!(scroll.viewport(body, 111).start, expected);
    }
    scroll.page(true);
    assert_eq!(scroll.viewport(body, 111), 90..101);
    assert_eq!(scroll.viewport(body, 2), 0..2);
    scroll.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 39, 0), now);
    assert_eq!(scroll.viewport(Rect::default(), 0), 0..0);
}
