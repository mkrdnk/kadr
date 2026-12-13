use std::{collections::HashMap, net::IpAddr, sync::Mutex, time::Duration};

use tokio::time::Instant;

const MAX_PEERS: usize = 128;

pub(crate) struct RateLimit {
    budgets: Mutex<Budgets>,
    per_peer: u16,
    global: u16,
    period: Duration,
}

struct Budgets {
    global: Budget,
    peers: HashMap<IpAddr, Budget>,
}

pub(crate) struct Budget {
    resets: Instant,
    remaining: u16,
}

impl RateLimit {
    pub(crate) fn new(global: u16, per_peer: u16, period: Duration) -> Self {
        Self {
            budgets: Mutex::new(Budgets {
                global: Budget::new(),
                peers: HashMap::new(),
            }),
            period,
            per_peer,
            global,
        }
    }

    pub(crate) fn allow(&self, address: IpAddr) -> bool {
        let now = Instant::now();
        let mut budgets = self.budgets.lock().expect("remote rate-limit lock");
        if budgets.peers.len() == MAX_PEERS && !budgets.peers.contains_key(&address) {
            budgets.peers.retain(|_, budget| budget.resets > now);
            if budgets.peers.len() == MAX_PEERS {
                return false;
            }
        }
        budgets
            .peers
            .entry(address)
            .or_insert(Budget {
                resets: now,
                remaining: 0,
            })
            .take(self.per_peer, self.period, now)
            && budgets.global.take(self.global, self.period, now)
    }
}

impl Budget {
    pub(crate) fn new() -> Self {
        Self {
            resets: Instant::now(),
            remaining: 0,
        }
    }

    pub(crate) fn take(&mut self, limit: u16, period: Duration, now: Instant) -> bool {
        if self.resets <= now {
            self.resets = now + period;
            self.remaining = limit;
        }
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_throttle_preserves_the_global_budget_for_other_peers() {
        let limits = RateLimit::new(3, 1, Duration::from_secs(60));
        let peer = IpAddr::from([192, 168, 0, 10]);
        assert!(limits.allow(peer));
        for _ in 0..5 {
            assert!(!limits.allow(peer));
        }
        assert!(limits.allow(IpAddr::from([192, 168, 0, 11])));
        assert!(limits.allow(IpAddr::from([192, 168, 0, 12])));
        assert!(!limits.allow(IpAddr::from([192, 168, 0, 13])));
    }
}
