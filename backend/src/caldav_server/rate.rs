//! Requests per app password on the CalDAV server: a token bucket of
//! [`BURST`] requests refilled over [`WINDOW`] (a first DAVx⁵ sync of three
//! calendars is about ten requests), and at most [`MAX_IN_FLIGHT`] of them
//! in progress at once. Over either: 429 with Retry-After. Kept in memory;
//! failures are limited separately (per address, `app_tokens`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const BURST: f64 = 300.0;
pub const WINDOW: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Buckets {
    map: Mutex<HashMap<String, (f64, Instant)>>,
}

impl Buckets {
    /// Takes one request from the token's bucket; `false`: none left.
    pub fn take(&self, token_id: &str) -> bool {
        self.take_at(token_id, Instant::now())
    }

    fn take_at(&self, token_id: &str, now: Instant) -> bool {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 10_000 {
            map.retain(|_, (_, at)| now.duration_since(*at) < WINDOW);
        }
        let rate = BURST / WINDOW.as_secs_f64();
        let entry = map.entry(token_id.to_string()).or_insert((BURST, now));
        let refill = now.duration_since(entry.1).as_secs_f64() * rate;
        entry.0 = (entry.0 + refill).min(BURST);
        entry.1 = now;
        if entry.0 < 1.0 {
            return false;
        }
        entry.0 -= 1.0;
        true
    }
}

/// DAV requests of one app password in progress at once (a phone syncs a
/// few calendars side by side; each REPORT may render thousands of events).
pub const MAX_IN_FLIGHT: usize = 4;

/// Requests in progress per app password.
#[derive(Default)]
pub struct Slots {
    map: Mutex<HashMap<String, usize>>,
}

/// A request in progress (see [`Slots::enter`]); freed when dropped.
pub struct Slot<'a> {
    slots: &'a Slots,
    token: String,
}

impl Slots {
    /// Starts a request of the token: `None` when [`MAX_IN_FLIGHT`] of its
    /// requests are in progress already.
    pub fn enter(&self, token_id: &str) -> Option<Slot<'_>> {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.entry(token_id.to_string()).or_insert(0);
        if *n >= MAX_IN_FLIGHT {
            return None;
        }
        *n += 1;
        Some(Slot { slots: self, token: token_id.to_string() })
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut map = self.slots.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.token) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.token);
            }
        }
    }
}

/// The requests in progress in this process.
pub fn in_flight() -> &'static Slots {
    static S: std::sync::OnceLock<Slots> = std::sync::OnceLock::new();
    S.get_or_init(Slots::default)
}

/// The buckets of this process.
pub fn global() -> &'static Buckets {
    static B: std::sync::OnceLock<Buckets> = std::sync::OnceLock::new();
    B.get_or_init(Buckets::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_then_refills() {
        let b = Buckets::default();
        let t0 = Instant::now();
        for _ in 0..300 {
            assert!(b.take_at("a", t0));
        }
        assert!(!b.take_at("a", t0));
        assert!(b.take_at("b", t0), "per token");
        assert!(b.take_at("a", t0 + Duration::from_secs(2)), "one request back per second");
        assert!(b.take_at("a", t0 + Duration::from_secs(2)), "two seconds, two requests");
        assert!(!b.take_at("a", t0 + Duration::from_secs(2)));
    }

    #[test]
    fn requests_in_progress_are_capped_per_token() {
        let s = Slots::default();
        let held: Vec<Slot> = (0..MAX_IN_FLIGHT).map(|_| s.enter("t").expect("under the cap")).collect();
        assert!(s.enter("t").is_none(), "one more waits");
        assert!(s.enter("u").is_some(), "per token");
        drop(held);
        assert!(s.enter("t").is_some(), "freed when done");
        assert!(s.map.lock().unwrap().is_empty(), "nothing left behind");
    }
}
