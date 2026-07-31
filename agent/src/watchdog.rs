use std::time::{Duration, Instant};

/// Tracks how long it has been since anything was last read from the server
/// connection. The main loop uses this to detect a connection that a NAT,
/// firewall, or load balancer silently dropped without ever sending a FIN/RST —
/// a case where `client.read()` just returns `TimedOut` forever, with no error
/// the existing reconnect logic would ever see.
pub(crate) struct ConnectionWatchdog {
    last_seen: Instant,
}

impl ConnectionWatchdog {
    pub(crate) fn new(now: Instant) -> Self {
        Self { last_seen: now }
    }

    pub(crate) fn mark_alive(&mut self, now: Instant) {
        self.last_seen = now;
    }

    pub(crate) fn is_stale(&self, now: Instant, timeout: Duration) -> bool {
        now.saturating_duration_since(self.last_seen) > timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_not_be_stale_immediately_after_creation() {
        let now = Instant::now();
        let watchdog = ConnectionWatchdog::new(now);
        assert!(!watchdog.is_stale(now, Duration::from_secs(90)));
    }

    #[test]
    fn should_not_be_stale_before_timeout_elapses() {
        let now = Instant::now();
        let watchdog = ConnectionWatchdog::new(now);
        let timeout = Duration::from_secs(90);
        let almost_timeout = now + timeout - Duration::from_millis(1);
        assert!(!watchdog.is_stale(almost_timeout, timeout));
    }

    #[test]
    fn should_be_stale_after_timeout_elapses() {
        let now = Instant::now();
        let watchdog = ConnectionWatchdog::new(now);
        let timeout = Duration::from_secs(90);
        let past_timeout = now + timeout + Duration::from_millis(1);
        assert!(watchdog.is_stale(past_timeout, timeout));
    }

    #[test]
    fn should_reset_staleness_on_mark_alive() {
        let now = Instant::now();
        let mut watchdog = ConnectionWatchdog::new(now);
        let timeout = Duration::from_secs(90);
        let later = now + timeout;
        watchdog.mark_alive(later);
        assert!(!watchdog.is_stale(later, timeout));
    }
}
