//! Retry transient failures before consuming any response body. Cooldowns
//! are shared only within this process, keyed by endpoint. Never replay a
//! partially received model response here.
use anyhow::{Result, bail};
use std::{
    collections::BTreeMap,
    hash::{BuildHasher, RandomState},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime},
};

const DAY: Duration = Duration::from_secs(86400);
const MAX_WAIT: Duration = Duration::from_secs(30);

fn parse_after(raw: &str, now: SystemTime) -> Option<Duration> {
    let value = raw.trim();
    if value.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let seconds = value.parse::<f64>().ok()?;
        return Duration::try_from_secs_f64(seconds.min(DAY.as_secs_f64())).ok();
    }
    let time = httpdate::parse_http_date(value).ok()?;
    Some(time.duration_since(now).unwrap_or_default().min(DAY))
}

pub(super) fn after(response: &reqwest::Response) -> Option<Duration> {
    parse_after(
        response
            .headers()
            .get(reqwest::header::RETRY_AFTER)?
            .to_str()
            .ok()?,
        SystemTime::now(),
    )
}

pub(super) fn transient(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

pub(super) fn wait(retries: u8, hint: Option<Duration>) -> Option<Duration> {
    if let Some(duration) = hint {
        return (duration <= MAX_WAIT).then_some(duration);
    }
    // Equal jitter avoids synchronizing concurrent jobs after a failure.
    let half = 125u64 << retries.min(6);
    let jitter = RandomState::new().hash_one(retries) % (half + 1);
    Some(Duration::from_millis(half + jitter))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Rate,
    Server,
    Connection,
}

impl Family {
    fn delay(self, attempt: u8) -> Duration {
        let seconds = match self {
            Self::Rate => [30, 60, 120, 240, 300],
            Self::Server => [10, 20, 40, 80, 120],
            Self::Connection => [15, 30, 60, 120, 180],
        };
        Duration::from_secs(seconds[usize::from(attempt).min(4)])
    }
}

const WINDOW: usize = 100;
#[derive(Default)]
struct Requests {
    total: u64,
    rate_limited: u64,
    recent: std::collections::VecDeque<bool>,
}
impl Requests {
    fn record(&mut self, status: u16) {
        self.total += 1;
        self.rate_limited += u64::from(status == 429);
        if self.recent.len() == WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back((200..300).contains(&status));
    }
    fn percent(&self) -> usize {
        self.recent.iter().filter(|&&ok| ok).count() * 100 / self.recent.len().max(1)
    }
}
type Statistics = BTreeMap<(String, String), Requests>;
static STATS: LazyLock<Mutex<Statistics>> = LazyLock::new(Default::default);

pub(super) fn record(url: &str, profile: &str, status: u16) {
    STATS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry((profile.into(), url.into()))
        .or_default()
        .record(status)
}

/// Return process-local HTTP statistics. Never display endpoint URLs or credentials.
#[derive(Debug)]
pub struct ProviderHealth {
    pub profile: String,
    pub attempts: u64,
    pub rate_limited: u64,
    pub recent_success_percent: usize,
    pub cooldown: Duration,
}
pub fn health() -> Vec<ProviderHealth> {
    let stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let mut reports = stats
        .iter()
        .map(|((profile, url), s)| ProviderHealth {
            profile: profile.clone(),
            attempts: s.total,
            rate_limited: s.rate_limited,
            recent_success_percent: s.percent(),
            cooldown: map
                .get(url)
                .map_or(Duration::ZERO, |e| e.until.saturating_duration_since(now)),
        })
        .collect::<Vec<_>>();
    reports.sort_by_key(|item| std::cmp::Reverse(item.attempts));
    reports
}

struct Entry {
    family: Family,
    attempt: u8,
    failure: Instant,
    until: Instant,
}

type Cooldowns = BTreeMap<String, Entry>;
static COOLDOWNS: LazyLock<Mutex<Cooldowns>> = LazyLock::new(Default::default);

pub(super) fn check_cooldown(url: &str) -> Result<()> {
    let now = Instant::now();
    let mut map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, e| now.saturating_duration_since(e.failure) < DAY);
    if let Some(entry) = map.get(url)
        && entry.until > now
    {
        bail!(
            "Provider in cooldown for {}",
            fixo_core::duration(entry.until.duration_since(now).as_millis() as u64)
        );
    }
    Ok(())
}

pub(super) fn failed(url: &str, status: u16, hint: Option<Duration>) {
    let family = match status {
        429 => Family::Rate,
        0 | 408 => Family::Connection,
        n if transient(n) => Family::Server,
        _ => return,
    };
    let now = Instant::now();
    let mut map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    let attempt = map
        .get(url)
        .filter(|e| e.family == family)
        .map_or(0, |e| e.attempt.saturating_add(1));
    let until = now + family.delay(attempt).max(hint.unwrap_or_default().min(DAY));
    let until = map.get(url).map_or(until, |entry| entry.until.max(until));
    map.insert(
        url.to_owned(),
        Entry {
            family,
            attempt,
            failure: now,
            until,
        },
    );
}

pub(super) fn succeeded(url: &str, started: Instant) {
    let mut map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    if map.get(url).is_some_and(|e| e.failure <= started) {
        map.remove(url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_health_counts_actual_attempts_including_non_retryable_errors() {
        let key = "https://local.invalid/private-path";
        for _ in 0..100 {
            record(key, "fixture-health", 401)
        }
        record(key, "fixture-health", 429);
        failed(key, 429, None);
        for _ in 0..75 {
            record(key, "fixture-health", 200)
        }
        let reports = health();
        assert!(reports.windows(2).all(|p| p[0].attempts >= p[1].attempts));
        let Some(h) = reports.iter().find(|r| r.profile == "fixture-health") else {
            panic!("health record missing")
        };
        assert_eq!(h.attempts, 176);
        assert_eq!(h.rate_limited, 1);
        assert_eq!(h.recent_success_percent, 75);
        assert!(h.cooldown > Duration::ZERO);
        assert!(!format!("{h:?}").contains("private-path"));
        succeeded(key, Instant::now());
        assert!(
            health().iter().any(|h| h.profile == "fixture-health"
                && h.cooldown.is_zero()
                && h.attempts == 176)
        );
    }

    #[test]
    fn bounded_delays_support_seconds_dates_and_partial_seconds() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (s, ms) in [("0", 0), ("1", 1000), (" 0.5 ", 500), ("604800", 86400000)] {
            assert_eq!(parse_after(s, now), Some(Duration::from_millis(ms)));
        }
        for bad in ["", "garbage", "-1", "NaN", "1..1"] {
            assert!(parse_after(bad, now).is_none());
        }
        let delta = Duration::from_secs(28);
        assert_eq!(
            parse_after(&httpdate::fmt_http_date(now + delta), now),
            Some(delta)
        );
        assert_eq!(
            parse_after(&httpdate::fmt_http_date(now - delta), now),
            Some(Duration::ZERO)
        );
        assert_eq!(wait(0, Some(delta)), Some(delta));
        assert_eq!(wait(1, Some(DAY)), None);
        for retry in 0..=2 {
            let ms = wait(retry, None).unwrap_or_default().as_millis();
            assert!(((125u128 << retry)..=(250u128 << retry)).contains(&ms));
        }
    }
    #[test]
    fn cooldown_grows_by_family_and_resets_only_after_a_later_success() {
        let key = "https://test.invalid/grace";
        let before = Instant::now();
        failed(key, 401, None);
        assert!(check_cooldown(key).is_ok());
        for (status, seconds) in [
            (429, 30),
            (429, 60),
            (429, 120),
            (429, 240),
            (429, 300),
            (429, 300),
            (503, 10),
            (500, 20),
            (502, 40),
            (503, 80),
            (504, 120),
            (504, 120),
            (0, 15),
        ] {
            // Expire the previous deadline without sleeping.
            if let Some(entry) = COOLDOWNS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(key)
            {
                entry.until = Instant::now();
            }
            failed(key, status, None);
            let map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
            let e = &map[key];
            assert_eq!(
                e.until.duration_since(e.failure),
                Duration::from_secs(seconds)
            );
        }
        succeeded(key, before);
        assert!(check_cooldown(key).is_err());
        succeeded(key, Instant::now());
        assert!(check_cooldown(key).is_ok());
    }
}
