use fixo_core::{Event, duration};
use fixo_telemetry::display_text;
use std::time::Duration;
/// Reduce events in order before publishing a view. A slow subscriber may skip
/// intermediate frames, never a text fragment needed for redaction. No callback
/// or screen rendering runs under the watch lock.
pub fn activity_channel() -> (impl Fn(Event) + Send + Sync, Dashboard) {
    let (tx, rx) = tokio::sync::watch::channel(Activity::default());
    let emit = move |event: Event| tx.send_modify(|a| a.apply(event));
    (emit, Dashboard { rx })
}
#[derive(Clone)]
pub struct Dashboard {
    rx: tokio::sync::watch::Receiver<Activity>,
}
#[derive(Debug, Clone)]
pub struct DashboardSnapshot {
    operation: bool,
    pub run: u64,
    pub status: String,
    pub preview: String,
    pub recent: Vec<String>,
    pub usage: fixo_core::Usage,
    pub files: usize,
    pub jobs: usize,
}
impl Dashboard {
    /// A cancellable network operation without chat metrics or tool counts.
    pub fn operation(label: &str) -> Self {
        let (_, rx) = tokio::sync::watch::channel(Activity {
            phase: label.into(),
            operation: true,
            ..Default::default()
        });
        Self { rx }
    }
    pub fn snapshot(&self, elapsed: Duration, cancelled: bool, width: usize) -> DashboardSnapshot {
        let a = self.rx.borrow();
        DashboardSnapshot {
            run: a.run,
            operation: a.operation,
            status: a.status_for_width(elapsed, cancelled, width),
            preview: a.preview.clone(),
            recent: a.recent.iter().map(|(_, label)| label.clone()).collect(),
            usage: a.usage,
            files: a.files,
            jobs: a.jobs,
        }
    }
    // A screen reader needs distinct completions even when two identical
    // labels arrive between frames. Never announce an unfinished tool.
    pub(super) fn announcements(&self, cursor: &mut u64) -> Vec<String> {
        let state = self.rx.borrow();
        let count = state.announced.saturating_sub(*cursor);
        *cursor = state.announced;
        state
            .completed
            .iter()
            .skip(state.completed.len().saturating_sub(count as usize))
            .cloned()
            .collect()
    }
    pub async fn changed(&mut self) -> bool {
        self.rx.changed().await.is_ok()
    }
}
#[test]
fn connector_activity_tracks_network_work_without_hiding_agent_metrics() {
    let state = Dashboard::operation("Checking access");
    let frame = state.snapshot(Duration::ZERO, false, 80);
    assert!(frame.status.contains("Checking access") && !frame.status.contains("tools"));
    assert!(frame.details(80, 3).is_empty());
    assert!(
        state
            .snapshot(Duration::ZERO, true, 40)
            .status
            .contains("Cancelling")
    );
}
fn spinner(elapsed: Duration) -> &'static str {
    ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][(elapsed.as_millis() / 100 % 10) as usize]
}
impl DashboardSnapshot {
    pub fn details(&self, width: usize, height: usize) -> String {
        if self.operation {
            return String::new();
        }
        let u = self.usage;
        let count = |n: u64, reports: u64| {
            if reports == 0 {
                "—".to_string()
            } else if reports < u.requests {
                format!("{n}+")
            } else {
                n.to_string()
            }
        };
        let tokens = format!(
            "{} in · {} out",
            count(u.input_tokens, u.input_reports),
            count(u.output_tokens, u.output_reports)
        );
        let actions = format!(
            "{} requests · {} files · {} jobs",
            u.requests, self.files, self.jobs
        );
        let mut rows = Vec::new();
        if width >= actions.len() + tokens.len() + 6 {
            rows.push(format!(" {actions}  ·  {tokens}"));
        } else {
            rows.push(format!(" {actions}"));
            rows.push(format!(" {tokens}"));
        }
        if height > rows.len() {
            rows.push(" PgUp / PgDn  scroll   ·   Esc  cancel".to_owned())
        }
        rows.truncate(height);
        rows.join("\n")
    }
}

/// Buffer partial lines until redaction sees the entire credential.
#[derive(Default)]
pub(super) struct Activity {
    operation: bool,
    phase: String,
    retry_at: Option<std::time::Instant>,
    run: u64,
    usage: fixo_core::Usage,
    files: usize,
    jobs: usize,
    active: Option<String>,
    announced: u64,
    completed: std::collections::VecDeque<String>,
    recent: std::collections::VecDeque<(Option<String>, String)>,
    mode: Option<fixo_core::AgentMode>,
    raw: String,
    pub preview: String,
    tools: usize,
    errors: usize,
    checks: usize,
    discard: bool,
}
impl Activity {
    fn announce(&mut self, label: String) {
        if self.completed.len() >= 32 {
            self.completed.pop_front();
        }
        self.completed.push_back(label);
        self.announced = self.announced.saturating_add(1);
    }
    fn record(&mut self, id: Option<String>, label: String) {
        if id.is_none() {
            self.announce(label.clone());
        }
        if self.recent.len() >= 5 {
            self.recent.pop_front();
        }
        self.recent.push_back((
            id,
            label
                .chars()
                .filter(|c| !c.is_control())
                .take(100)
                .collect(),
        ));
    }
    pub fn apply(&mut self, event: Event) {
        self.retry_at = None;
        match event {
            Event::Started { mode } => {
                *self = Self {
                    run: self.run.saturating_add(1),
                    announced: self.announced,
                    completed: std::mem::take(&mut self.completed),
                    phase: "Thinking".into(),
                    mode: Some(mode),
                    ..Self::default()
                };
            }
            Event::Progress { usage, files, jobs } => {
                self.usage = usage;
                self.files = files;
                self.jobs = jobs;
            }
            Event::ToolStarted { id, name } => {
                let label = match name.as_str() {
                    "list_dir" => "Listing files",
                    "search_code" => "Searching code",
                    "glob_files" => "Finding files",
                    "read_file" => "Reading file",
                    "extract_symbols" => "Finding definitions",
                    "extract_imports" => "Checking imports",
                    _ => "",
                };
                let name = display_text(&name);
                self.record(
                    Some(id.clone()),
                    if label.is_empty() {
                        format!("… {name}")
                    } else {
                        format!("… {label} · {name}")
                    },
                );
                self.active = Some(id);
                self.tools += 1;
                self.phase = if label.is_empty() {
                    format!("Running {name}")
                } else {
                    label.into()
                };
                self.raw.clear();
                self.preview.clear();
                self.discard = false;
            }
            Event::ToolFinished { id, ok } => {
                if let Some((key, label)) = self
                    .recent
                    .iter_mut()
                    .rev()
                    .find(|(key, _)| key.as_ref() == Some(&id))
                {
                    *key = None;
                    *label = format!(
                        "{} {}",
                        if ok { "✓" } else { "✗" },
                        label.trim_start_matches("… ")
                    );
                    let done = label.clone();
                    self.announce(done);
                }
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
                self.retry_at =
                    std::time::Instant::now().checked_add(Duration::from_millis(delay_ms));
                self.phase = if delay_ms == 0 {
                    format!("Resuming answer · {attempt}")
                } else {
                    format!("Retry {attempt} in {}", duration(delay_ms))
                };
                self.record(None, self.phase.clone());
            }
            Event::Checking { .. } => {
                self.checks += 1;
                self.record(None, format!("• Verification check {}", self.checks));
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
        if !cancelled && self.run == 0 && self.phase.is_empty() && elapsed.as_secs() >= 2 {
            return format!("{} Preparing request · Esc to cancel", spinner(elapsed));
        }
        if !cancelled && let Some(retry) = self.retry_at {
            let wait = retry.saturating_duration_since(std::time::Instant::now());
            if !wait.is_zero() {
                return format!(
                    "{} Retrying in {}s · Esc to cancel",
                    spinner(elapsed),
                    wait.as_secs() + 1
                );
            }
            return format!("{} Waiting for provider · Esc to cancel", spinner(elapsed));
        }
        if self.operation && !cancelled {
            let elapsed_label = duration(elapsed.as_millis() as u64);
            let frame = spinner(elapsed);
            return if width >= 50 {
                format!(
                    "{frame} {}   {elapsed_label}   ·   Esc to cancel",
                    self.phase
                )
            } else {
                format!("{frame} {}   {elapsed_label}", self.phase)
            };
        }
        let status = self.status(elapsed, cancelled);
        if cancelled {
            return status;
        }
        if width < 64 {
            let time = duration(elapsed.as_millis() as u64);
            let frame = spinner(elapsed);
            let label = if self.phase.is_empty() {
                "Thinking"
            } else {
                &self.phase
            };
            return format!("{frame} {time} · {label}");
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
        let frame = spinner(elapsed);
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
    fn spoken_progress_keeps_repeated_completions_and_skips_pending_work() {
        let (emit, rx) = activity_channel();
        let mut cursor = 0;
        for id in ["a", "b"] {
            emit(Event::ToolStarted {
                id: id.into(),
                name: "read_file".into(),
            });
            emit(Event::ToolFinished {
                id: id.into(),
                ok: true,
            });
        }
        emit(Event::ToolStarted {
            id: "c".into(),
            name: "str_replace".into(),
        });
        assert_eq!(
            rx.announcements(&mut cursor),
            ["✓ Reading file · read_file", "✓ Reading file · read_file"]
        );
        assert!(rx.announcements(&mut cursor).is_empty());
        emit(Event::ToolFinished {
            id: "c".into(),
            ok: false,
        });
        assert_eq!(rx.announcements(&mut cursor), ["✗ str_replace"]);
    }
    #[test]
    fn recent_steps_are_bounded_match_ids_and_do_not_show_shell_arguments() {
        let (emit, rx) = activity_channel();
        for n in 0..7 {
            emit(Event::ToolStarted {
                id: n.to_string(),
                name: format!("read_{n}"),
            });
        }
        emit(Event::ToolFinished {
            id: "5".into(),
            ok: false,
        });
        emit(Event::ToolFinished {
            id: "6".into(),
            ok: true,
        });
        emit(Event::Checking {
            command: "private".into(),
        });
        let rows = rx.snapshot(Duration::ZERO, false, 80).recent;
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[2], "✗ read_5");
        assert_eq!(rows[3], "✓ read_6");
        assert!(!rows.join("").contains("private"));
    }
    #[test]
    fn animation_tracks_state_and_stops_on_cancel() {
        let mut a = Activity::default();
        let t = Duration::from_millis(200);
        assert_ne!(a.status(t, false), a.status(Duration::ZERO, false));
        a.apply(Event::ToolStarted {
            id: "1".into(),
            name: "read_file".into(),
        });
        assert!(a.status(t, false).contains("Reading file"));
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
        let (send, rx) = activity_channel();
        let view = || rx.snapshot(Duration::ZERO, false, 80);
        for _ in 0..256 {
            send(Event::Text {
                delta: "ok\n".into(),
            });
        }
        send(Event::Text {
            delta: "Bearer ".into(),
        });
        assert!(!view().preview.contains("Bearer"));
        send(Event::Text {
            delta: "must-stay-hidden\n".into(),
        });
        assert!(!view().preview.contains("must-stay-hidden"));
        send(Event::Text {
            delta: "x".repeat(65_000),
        });
        send(Event::Text {
            delta: "sensitive-overflow-tail\n".into(),
        });
        assert!(!view().preview.contains("sensitive-overflow-tail"));
        send(Event::ToolStarted {
            id: "1".into(),
            name: "read_file".into(),
        });
        send(Event::Text {
            delta: "next response\n".into(),
        });
        assert_eq!(view().preview, "next response\n");
    }
    #[tokio::test]
    async fn independent_dashboard_subscribers_see_consistent_snapshots_and_fresh_runs() {
        let (emit, mut first) = activity_channel();
        let mut second = first.clone();
        let start = || {
            emit(Event::Started {
                mode: fixo_core::AgentMode::Build,
            })
        };
        start();
        assert!(first.changed().await && second.changed().await);
        let before = first.snapshot(Duration::ZERO, false, 80);
        emit(Event::Progress {
            usage: fixo_core::Usage {
                requests: 3,
                input_tokens: 120,
                input_reports: 2,
                ..Default::default()
            },
            files: 2,
            jobs: 1,
        });
        assert!(second.changed().await);
        let mut frame = second.snapshot(Duration::ZERO, false, 80);
        assert_eq!(frame.usage.requests, 3);
        assert!(frame.details(100, 3).contains("120+ in · — out"));
        assert!(frame.details(44, 2).contains("2 files · 1 jobs"));
        assert_eq!(before.usage.requests, 0);
        frame.preview.push_str("outside");
        assert!(first.snapshot(Duration::ZERO, false, 80).preview.is_empty());
        drop(second);
        start();
        let next = first.snapshot(Duration::ZERO, false, 80);
        assert!(next.run > before.run);
        assert_eq!(next.usage.requests, 0);
        assert_eq!(next.jobs, 0);
        drop(emit);
        assert!(first.changed().await);
        assert!(!first.changed().await);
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
