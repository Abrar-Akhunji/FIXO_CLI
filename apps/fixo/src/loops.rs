use anyhow::{Context, Result, ensure};
use std::time::{Duration, Instant};
struct Scheduled {
    id: String,
    interval: Duration,
    prompt: String,
    next: Instant,
    runs: u64,
}
#[derive(Default)]
pub struct Loops {
    items: Vec<Scheduled>,
    next_id: u64,
}
fn parse_interval(input: &str) -> Option<Duration> {
    let s = input.trim().to_ascii_lowercase();
    let i = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (number, unit) = s.split_at(i);
    let scale = match unit.trim() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => 1.,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.,
        _ => return None,
    };
    let seconds = number.parse::<f64>().ok()? * scale;
    if !seconds.is_finite() || seconds <= 0. {
        return None;
    }
    Duration::try_from_secs_f64(seconds).ok()
}
impl Loops {
    pub fn deadline(&self) -> Option<Instant> {
        self.items.iter().map(|e| e.next).min()
    }
    pub fn due(&mut self, now: Instant) -> Option<String> {
        let e = self
            .items
            .iter_mut()
            .filter(|e| e.next <= now)
            .min_by_key(|e| e.next)?;
        e.runs += 1;
        e.next = now.checked_add(e.interval)?;
        Some(e.prompt.clone())
    }
    pub fn command(&mut self, arg: &str) -> Result<String> {
        let (op, value) = arg.split_once(' ').unwrap_or((arg, ""));
        if op.is_empty() || op == "list" {
            if self.items.is_empty() {
                return Ok("No active loops. Use /loop 30s PROMPT".into());
            }
            return Ok(self
                .items
                .iter()
                .map(|e| {
                    format!(
                        "{}   {:?}   {} runs   {}",
                        e.id, e.interval, e.runs, e.prompt
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        if op == "stop" {
            let before = self.items.len();
            self.items.retain(|e| value != "all" && e.id != value);
            ensure!(before != self.items.len(), "no matching loop");
            return Ok(format!("Stopped {} loops", before - self.items.len()));
        }
        let interval = parse_interval(op).context("use /loop 30s PROMPT")?;
        ensure!(
            interval >= Duration::from_secs(5),
            "minimum interval is 5 seconds"
        );
        ensure!(
            !value.trim().is_empty() && !value.trim().starts_with('/') && self.items.len() < 16,
            "expected a prompt, up to 16 loops"
        );
        self.next_id += 1;
        let id = format!("loop-{}", self.next_id);
        self.items.push(Scheduled {
            id: id.clone(),
            prompt: value.trim().into(),
            interval,
            next: Instant::now()
                .checked_add(interval)
                .context("interval too large")?,
            runs: 0,
        });
        Ok(format!(
            "Scheduled {id} every {interval:?} until stopped or the session exits"
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_units_and_stop_loops() -> Result<()> {
        for (s, n) in [
            ("10s", 10),
            ("45sec", 45),
            ("60seconds", 60),
            ("1m", 60),
            ("2.5min", 150),
            ("5minutes", 300),
            ("1h", 3600),
            ("2hours", 7200),
            ("1.5m", 90),
            ("30", 30),
            ("2 hours", 7200),
            ("5SEC", 5),
        ] {
            assert_eq!(parse_interval(s), Some(Duration::from_secs(n)));
        }
        let mut l = Loops::default();
        for s in ["-1", "0", "xx", "30ms", "4s test", "5s /exit"] {
            assert!(l.command(s).is_err());
        }
        l.command("1m check")?;
        let next = l.deadline().context("missing timer")?;
        assert!(l.due(Instant::now()).is_none());
        assert_eq!(l.due(next).as_deref(), Some("check"));
        assert!(l.due(next).is_none());
        l.command("stop loop-1")?;
        assert!(l.deadline().is_none());
        l.command("10s task 1")?;
        l.command("20s task 2")?;
        let both = l.command("list")?;
        assert!(both.contains("task 1") && both.contains("task 2"));
        l.command("stop all")?;
        assert!(l.deadline().is_none() && l.command("stop loop-2").is_err());
        Ok(())
    }
}
