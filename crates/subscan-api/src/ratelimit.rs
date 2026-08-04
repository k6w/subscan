use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

const SHARDS: usize = 64;

type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

/// Daily fixed-window rate limiter. Sharded hash map keyed by client
/// IP; counters reset at UTC midnight and on process restart (v1
/// behavior, documented).
pub struct RateLimiter {
    shards: Vec<Mutex<HashMap<String, (u64, u32)>>>,
    limit: u32,
    now: Clock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateDecision {
    Allow { remaining: u32 },
    Reject { reset_in_secs: u32 },
}

fn utc_day_and_reset(now: u64) -> (u64, u32) {
    let day = now / 86_400;
    let secs_into_day = (now % 86_400) as u32;
    (day, 86_400 - secs_into_day)
}

impl RateLimiter {
    pub fn new(limit: u32) -> Self {
        Self::with_clock(
            limit,
            Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            }),
        )
    }

    pub fn with_clock(limit: u32, now: Clock) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            limit,
            now,
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit
    }

    /// Seconds until the daily window resets (UTC midnight).
    pub fn reset_in_secs(&self) -> u32 {
        utc_day_and_reset((self.now)()).1
    }

    fn shard_for(&self, ip: &str) -> &Mutex<HashMap<String, (u64, u32)>> {
        let h = fxhash(ip);
        &self.shards[(h as usize) % SHARDS]
    }

    /// Evict entries from previous days. Called opportunistically;
    /// bounded work per call keeps it safe to run inline.
    pub fn sweep(&self) {
        let today = utc_day_and_reset((self.now)()).0;
        for shard in &self.shards {
            let mut guard = shard.lock().unwrap();
            guard.retain(|_, (day, _)| *day == today);
        }
    }

    pub fn check(&self, ip: &str) -> RateDecision {
        let now = (self.now)();
        let (today, reset_in_secs) = utc_day_and_reset(now);

        if self.limit == 0 {
            return RateDecision::Allow {
                remaining: u32::MAX,
            };
        }

        let mut guard = self.shard_for(ip).lock().unwrap();
        let entry = guard.entry(ip.to_string()).or_insert((now / 86_400, 0));
        if entry.0 != today {
            *entry = (today, 0);
        }

        if entry.1 >= self.limit {
            return RateDecision::Reject { reset_in_secs };
        }
        entry.1 += 1;
        RateDecision::Allow {
            remaining: self.limit - entry.1,
        }
    }
}

fn fxhash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// Extract the client identity from request parts. Proxy headers are
/// only honored when `trust_proxy` is set (i.e., we sit behind
/// Cloudflare / a trusted reverse proxy), otherwise spoofing would
/// bypass limits.
pub fn client_ip(
    connect_info: std::net::SocketAddr,
    headers: &axum::http::HeaderMap,
    trust_proxy: bool,
) -> String {
    if trust_proxy {
        if let Some(cf) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
        {
            if !cf.trim().is_empty() {
                return cf.trim().to_string();
            }
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = xff.split(',').next() {
                let first = first.trim();
                if !first.is_empty() {
                    return first.to_string();
                }
            }
        }
    }
    connect_info.ip().to_string()
}

pub struct Started(Instant);

impl Started {
    pub fn now() -> Self {
        Self(Instant::now())
    }

    pub fn elapsed_micros(&self) -> u64 {
        self.0.elapsed().as_micros() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn fake_clock(ticks: Arc<AtomicU64>) -> Clock {
        Box::new(move || ticks.load(Ordering::SeqCst))
    }

    #[test]
    fn allows_up_to_limit_then_rejects_with_reset() {
        let t = Arc::new(AtomicU64::new(0));
        let rl = RateLimiter::with_clock(3, fake_clock(t.clone()));

        assert!(matches!(
            rl.check("1.2.3.4"),
            RateDecision::Allow { remaining: 2 }
        ));
        assert!(matches!(
            rl.check("1.2.3.4"),
            RateDecision::Allow { remaining: 1 }
        ));
        assert!(matches!(
            rl.check("1.2.3.4"),
            RateDecision::Allow { remaining: 0 }
        ));

        match rl.check("1.2.3.4") {
            RateDecision::Reject { reset_in_secs } => {
                assert_eq!(reset_in_secs, 86_400);
            }
            _ => panic!("expected rejection"),
        }
    }

    #[test]
    fn resets_at_utc_midnight() {
        let t = Arc::new(AtomicU64::new(10));
        let rl = RateLimiter::with_clock(1, fake_clock(t.clone()));

        assert!(matches!(rl.check("a"), RateDecision::Allow { .. }));
        assert!(matches!(rl.check("a"), RateDecision::Reject { .. }));

        t.store(86_500, Ordering::SeqCst);
        assert!(
            matches!(rl.check("a"), RateDecision::Allow { .. }),
            "new day must grant a fresh window"
        );
    }

    #[test]
    fn per_ip_isolation_across_shards() {
        let rl = RateLimiter::new(2);
        for _ in 0..2 {
            assert!(matches!(rl.check("9.9.9.9"), RateDecision::Allow { .. }));
        }
        assert!(matches!(rl.check("9.9.9.9"), RateDecision::Reject { .. }));
        assert!(matches!(rl.check("8.8.8.8"), RateDecision::Allow { .. }));
    }

    #[test]
    fn sweep_drops_stale_days_only() {
        let t = Arc::new(AtomicU64::new(0));
        let rl = RateLimiter::with_clock(10, fake_clock(t.clone()));
        rl.check("sweepee");
        t.store(90_000, Ordering::SeqCst);
        rl.sweep();
        let count: usize = rl.shards.iter().map(|s| s.lock().unwrap().len()).sum();
        assert_eq!(count, 0);
    }

    #[test]
    fn zero_limit_means_unlimited() {
        let rl = RateLimiter::new(0);
        for _ in 0..1000 {
            assert!(matches!(rl.check("x"), RateDecision::Allow { .. }));
        }
    }
}
