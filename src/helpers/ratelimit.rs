// src/helpers/ratelimit.rs
// Client-side pacing for Catalyst Center APIs that allow a fixed number of calls per
// minute, so paging through a large result set slows down instead of failing with 429.

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct RateLimiter {
    capacity: f64,
    per_sec: f64,
    state: Mutex<Option<Bucket>>,
}

struct Bucket {
    tokens: f64,
    updated: Instant,
    /// Set after the controller answers 429; nobody calls before then.
    blocked_until: Option<Instant>,
}

impl RateLimiter {
    /// Allow bursts of `capacity` calls, then `per_minute` calls a minute.
    pub const fn new(capacity: f64, per_minute: f64) -> Self {
        Self {
            capacity,
            per_sec: per_minute / 60.0,
            state: Mutex::new(None),
        }
    }

    fn bucket<'a>(&self, state: &'a mut Option<Bucket>, now: Instant) -> &'a mut Bucket {
        let bucket = state.get_or_insert(Bucket {
            tokens: self.capacity,
            updated: now,
            blocked_until: None,
        });
        let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.per_sec).min(self.capacity);
        bucket.updated = bucket.updated.max(now);
        if bucket.blocked_until.is_some_and(|until| until <= now) {
            bucket.blocked_until = None;
        }
        bucket
    }

    /// Claim the next call slot and return how long to wait before using it.
    fn reserve(&self, now: Instant) -> Duration {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let per_sec = self.per_sec;
        let bucket = self.bucket(&mut state, now);
        bucket.tokens -= 1.0;
        let paced = if bucket.tokens < 0.0 {
            Duration::from_secs_f64(-bucket.tokens / per_sec)
        } else {
            Duration::ZERO
        };
        // Tokens are counted from `updated`, which is the end of any back-off.
        bucket.updated.saturating_duration_since(now) + paced
    }

    /// Wait for a call slot.
    pub async fn acquire(&self) {
        let wait = self.reserve(Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// The controller rejected a call: hold every caller back for `wait`, then resume at
    /// the steady rate rather than with a fresh burst.
    pub fn back_off(&self, wait: Duration) {
        self.back_off_at(Instant::now(), wait);
    }

    fn back_off_at(&self, now: Instant, wait: Duration) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let bucket = self.bucket(&mut state, now);
        let until = now + wait;
        if bucket.blocked_until.is_none_or(|b| b < until) {
            bucket.blocked_until = Some(until);
        }
        // One call as soon as the back-off ends, then the steady rate.
        bucket.tokens = bucket.tokens.min(1.0);
        bucket.updated = bucket.updated.max(until);
    }

    /// Time left on a 429 back-off, for showing why a list is still loading.
    pub fn blocked_for(&self) -> Option<Duration> {
        let now = Instant::now();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .as_ref()
            .and_then(|b| b.blocked_until)
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_a_burst_then_paces_and_honours_back_off() {
        let limiter = RateLimiter::new(2.0, 60.0);
        let now = Instant::now();
        assert_eq!(limiter.reserve(now), Duration::ZERO);
        assert_eq!(limiter.reserve(now), Duration::ZERO);
        // One call a second after the burst; queued callers get later slots.
        assert_eq!(limiter.reserve(now), Duration::from_secs(1));
        assert_eq!(limiter.reserve(now), Duration::from_secs(2));
        // Slots come back over time.
        let later = now + Duration::from_secs(10);
        assert_eq!(limiter.reserve(later), Duration::ZERO);

        limiter.back_off_at(later, Duration::from_secs(30));
        assert_eq!(limiter.reserve(later), Duration::from_secs(30));
        // After the back-off, calls resume one at a time, not as a new burst.
        assert_eq!(limiter.reserve(later), Duration::from_secs(31));
    }
}
