use fixo_core::{Event, duration};
use fixo_telemetry::display_text;
use std::time::Duration;
/// Buffer partial lines until redaction sees the entire credential.
#[derive(Default)]
pub(super) struct Activity {
    phase: String,
    raw: String,
    pub preview: String,
    tools: usize,
    errors: usize,
    checks: usize,
    discard: bool,
}
impl Activity {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Started { mode } => self.phase = format!("{mode:?} · thinking"),
            Event::ToolStarted { name, .. } => {
                self.tools += 1;
                self.phase = format!("Running {}", display_text(&name));
                self.raw.clear();
                self.preview.clear();
                self.discard = false;
            }
            Event::ToolFinished { ok, .. } => {
                self.errors += usize::from(!ok);
                self.phase = "Thinking".into()
            }
            Event::Fallback { provider, model } => {
                self.phase = format!(
                    "Switching to {} / {}",
                    display_text(&provider),
                    display_text(&model)
                )
            }
            Event::Retry { attempt, delay_ms } => {
                self.phase = format!("Retry {attempt} in {}", duration(delay_ms))
            }
            Event::Checking { .. } => {
                self.checks += 1;
                self.phase = "Verifying".into()
            }
            Event::Text { delta } => {
                self.phase = "Receiving response".into();
                if self.discard {
                    return;
                }
                if self.raw.len() + delta.len() > 64_000 {
                    self.discard = true;
                    self.raw.clear();
                    return;
                }
                self.raw.push_str(&delta);
                if let Some(end) = self.raw.rfind('\n') {
                    let ready = self.raw.drain(..=end).collect::<String>();
                    self.preview.push_str(&display_text(&ready));
                    if self.preview.len() > 24_000 {
                        self.preview
                            .drain(..self.preview.ceil_char_boundary(self.preview.len() - 16_000));
                    }
                }
            }
            Event::Finished { .. } => self.phase = "Finished".into(),
        }
    }
    pub fn status(&self, elapsed: Duration, cancelled: bool) -> String {
        if cancelled {
            return "Cancelling…".into();
        }
        let phase = if self.phase.is_empty() {
            "Thinking"
        } else {
            &self.phase
        };
        let frame = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
            [(elapsed.as_millis() / 100 % 10) as usize];
        format!(
            "{frame} {phase}  {}  ·  {} tools  {} errors  {} checks  ·  Esc to cancel",
            duration(elapsed.as_millis() as u64),
            self.tools,
            self.errors,
            self.checks
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn animation_tracks_state_and_stops_on_cancel() {
        let mut a = Activity::default();
        let t = Duration::from_millis(200);
        assert_ne!(a.status(t, false), a.status(Duration::ZERO, false));
        a.apply(Event::ToolStarted {
            id: "1".into(),
            name: "read_file".into(),
        });
        assert!(a.status(t, false).contains("Running read_file"));
        a.apply(Event::ToolFinished {
            id: "1".into(),
            ok: false,
        });
        a.apply(Event::Checking {
            command: "test".into(),
        });
        assert!(a.status(t, false).contains("1 tools  1 errors  1 checks"));
        assert_eq!(a.status(t, true), "Cancelling…");
    }
    #[test]
    fn only_complete_redacted_lines_are_visible() {
        let mut a = Activity::default();
        for data in ["Hello\nsk-", "12345", "67890"] {
            a.apply(Event::Text { delta: data.into() });
            assert_eq!(a.preview, "Hello\n");
        }
        a.apply(Event::Text { delta: "\n".into() });
        assert_eq!(a.preview, "Hello\n[redacted]\n");
    }
}
