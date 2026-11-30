//! In-process brute-force protection for the password login.
//!
//! Two fixed windows are enforced: ten failures per normalised username and
//! thirty per client IP within five minutes. Successful authentication clears
//! both keys. The limiter is process-local; replicas do not share counters, but
//! every replica still rejects its own share of a password-spraying attempt.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(300);
const USER_LIMIT: u32 = 10;
const IP_LIMIT: u32 = 30;

#[derive(Debug, Clone, Copy)]
struct Window {
    failures: u32,
    reset_at: Instant,
}

#[derive(Debug)]
pub struct Limiter {
    window: Duration,
    user_limit: u32,
    ip_limit: u32,
    entries: Mutex<HashMap<String, Window>>,
}

impl Limiter {
    pub fn new(window: Duration, user_limit: u32, ip_limit: u32) -> Self {
        Self {
            window,
            user_limit,
            ip_limit,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn limit_for(&self, key: &str) -> u32 {
        if key.starts_with("ip:") {
            self.ip_limit
        } else {
            self.user_limit
        }
    }

    /// Seconds until the caller may retry, or `None` when still allowed.
    pub fn check(&self, keys: &[String]) -> Option<u64> {
        let now = Instant::now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if entries.len() > 10_000 {
            entries.retain(|_, window| window.reset_at > now);
        }
        keys.iter().find_map(|key| {
            entries.get(key).and_then(|window| {
                if window.reset_at <= now {
                    return None;
                }
                (window.failures >= self.limit_for(key)).then(|| {
                    window
                        .reset_at
                        .saturating_duration_since(now)
                        .as_secs()
                        .max(1)
                })
            })
        })
    }

    pub fn record_failure(&self, keys: &[String]) {
        let now = Instant::now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for key in keys {
            let window = entries.entry(key.clone()).or_insert(Window {
                failures: 0,
                reset_at: now + self.window,
            });
            if window.reset_at <= now {
                window.failures = 0;
                window.reset_at = now + self.window;
            }
            window.failures = window.failures.saturating_add(1);
        }
    }

    pub fn clear(&self, keys: &[String]) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for key in keys {
            entries.remove(key);
        }
    }
}

static LOGIN: LazyLock<Limiter> = LazyLock::new(|| Limiter::new(WINDOW, USER_LIMIT, IP_LIMIT));

pub fn keys(ip: &str, username: &str) -> Vec<String> {
    vec![
        format!("ip:{ip}"),
        format!("user:{}", username.trim().to_ascii_lowercase()),
    ]
}

pub fn check(keys: &[String]) -> Option<u64> {
    LOGIN.check(keys)
}

pub fn record_failure(keys: &[String]) {
    LOGIN.record_failure(keys);
}

pub fn clear(keys: &[String]) {
    LOGIN.clear(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_the_user_limit_and_clears_on_success() {
        let limiter = Limiter::new(Duration::from_secs(60), 3, 10);
        let keys = keys("127.0.0.1", "Alice@Example.com");
        assert_eq!(limiter.check(&keys), None);
        for _ in 0..3 {
            limiter.record_failure(&keys);
        }
        assert!(limiter.check(&keys).is_some());
        limiter.clear(&keys);
        assert_eq!(limiter.check(&keys), None);
    }

    #[test]
    fn the_window_expires() {
        let limiter = Limiter::new(Duration::from_millis(20), 1, 1);
        let keys = vec!["user:alice".to_string()];
        limiter.record_failure(&keys);
        assert!(limiter.check(&keys).is_some());
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(limiter.check(&keys), None);
    }
}
