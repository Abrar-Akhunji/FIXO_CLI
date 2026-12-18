use fixo_core::{Event, duration};
use fixo_telemetry::display_text;
use std::time::Duration;
/// Keep rendering nonblocking. If the bounded UI queue drops a fragment,
/// suppress text until the consumer has received a new stream boundary.
/// Otherwise a credential prefix could disappear before line redaction.
pub fn activity_channel() -> (
    impl Fn(Event) + Send + Sync,
    tokio::sync::mpsc::Receiver<Event>,
) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let missing = std::sync::Mutex::new(false);
    let send = move |event: Event| {
        let mut missing = missing.lock().unwrap_or_else(|e| e.into_inner());
        let fragment = matches!(event, Event::Text { .. });
        if fragment && *missing {
            return;
        }
        let reset = matches!(event, Event::ToolStarted { .. });
        if tx.try_send(event).is_ok() {
            if reset {
                *missing = false;
            }
        } else if fragment || reset {
            *missing = true;
        }
    };
    (send, rx)
}

/// Buffer partial lines until redaction sees the entire credential.
#[derive(Default)]
pub(super) struct Activity {
    phase: String,
    active: Option<String>,
    mode: Option<fixo_core::AgentMode>,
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
            Event::Started { mode } => {
                *self = Self {
                    phase: "Thinking".into(),
                    mode: Some(mode),
                    ..Self::default()
                };
            }
            Event::ToolStarted { id, name } => {
                self.active = Some(id);
                self.tools += 1;
                self.phase = format!("Running {}", display_text(&name));
                self.raw.clear();
                self.preview.clear();
                self.discard = false;
            }
            Event::ToolFinished { id, ok } => {
                self.errors += usize::from(!ok);
                if self.active.as_ref() == Some(&id) {
                    self.active = None;
                    self.phase = "Thinking".into();
                }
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
                    if fixo_telemetry::contains_private_key(&ready) {
                        self.preview.push_str("[redacted]\n");
                        self.raw.clear();
                        self.discard = true;
                        return;
                    }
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
    pub fn status_for_width(&self, elapsed: Duration, cancelled: bool, width: usize) -> String {
        let status = self.status(elapsed, cancelled);
        if cancelled {
            return status;
        }
        if width < 64 {
            let time = duration(elapsed.as_millis() as u64);
            let label = if self.phase.is_empty() {
                "Thinking"
            } else {
                &self.phase
            };
            return format!("{time} · {label}");
        }
        if let Some(mode) = self.mode
            && width > 88
        {
            format!("{mode:?} · {status}")
        } else {
            status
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
    fn queue_overflow_never_exposes_a_credential_suffix() {
        let (send, mut rx) = activity_channel();
        let mut activity = Activity::default();
        for _ in 0..64 {
            send(Event::Text {
                delta: "ok\n".into(),
            });
        }
        send(Event::Text {
            delta: "Bearer ".into(),
        });
        while let Ok(event) = rx.try_recv() {
            activity.apply(event);
        }
        send(Event::Text {
            delta: "must-stay-hidden\n".into(),
        });
        assert!(rx.try_recv().is_err());
        send(Event::ToolStarted {
            id: "1".into(),
            name: "read_file".into(),
        });
        send(Event::Text {
            delta: "next response\n".into(),
        });
        while let Ok(event) = rx.try_recv() {
            activity.apply(event);
        }
        assert_eq!(activity.preview, "next response\n");
    }

    #[test]
    fn stale_completions_cannot_replace_the_active_tool_and_new_runs_reset_counts() {
        let mut activity = Activity::default();
        for name in ["old", "current"] {
            activity.apply(Event::ToolStarted {
                id: name.into(),
                name: name.into(),
            });
        }
        activity.apply(Event::ToolFinished {
            id: "old".into(),
            ok: false,
        });
        assert!(
            activity
                .status_for_width(Duration::ZERO, false, 40)
                .contains("Running current")
        );
        assert!(
            activity
                .status_for_width(Duration::ZERO, false, 100)
                .contains("1 errors")
        );
        activity.apply(Event::Started {
            mode: fixo_core::AgentMode::Scout,
        });
        let line = activity.status_for_width(Duration::ZERO, false, 100);
        assert!(line.contains("Scout") && line.contains("0 tools") && line.contains("0 errors"));
    }
    #[test]
    fn private_key_lines_remain_hidden_across_stream_events() {
        let mut activity = Activity::default();
        for text in [
            "-----BEGIN RSA PRI",
            "VATE KEY-----\n",
            "private-value\n",
            "-----END RSA PRIVATE KEY-----\n",
        ] {
            activity.apply(Event::Text { delta: text.into() });
        }
        assert_eq!(activity.preview, "[redacted]\n");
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
