//! Recently proxied exchanges per agent, kept in memory so expectations can be
//! evaluated against traffic that arrived before their phase became active.
use std::collections::{HashMap, VecDeque};

use crate::services::expectations::ObservedExchange;

/// Per-agent cap. A heartbeat every few seconds fills this in hours, long past any
/// scenario's observation window.
const MAX_PER_AGENT: usize = 2_000;

#[derive(Default)]
pub struct TrafficBuffer {
    per_agent: HashMap<String, VecDeque<ObservedExchange>>,
    last_uid: u64,
}

impl TrafficBuffer {
    pub fn push(&mut self, agent: &str, mut exchange: ObservedExchange) {
        self.last_uid += 1;
        exchange.uid = self.last_uid;
        let q = self.per_agent.entry(agent.to_string()).or_default();
        if q.len() >= MAX_PER_AGENT {
            q.pop_front();
        }
        q.push_back(exchange);
    }

    /// The agent's exchanges that started at or after `since_ms`, oldest first.
    pub fn since(&self, agent: &str, since_ms: i64) -> impl Iterator<Item = &ObservedExchange> {
        self.per_agent
            .get(agent)
            .into_iter()
            .flat_map(|q| q.iter())
            .filter(move |e| e.ts_ms >= since_ms)
    }

    /// Every agent that has had traffic observed.
    pub fn agents(&self) -> impl Iterator<Item = &String> {
        self.per_agent.keys()
    }

    #[cfg(test)]
    pub fn len(&self, agent: &str) -> usize {
        self.per_agent.get(agent).map_or(0, |q| q.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(seq: u64, ts: i64) -> ObservedExchange {
        ObservedExchange {
            seq,
            ts_ms: ts,
            ..Default::default()
        }
    }

    #[test]
    fn keeps_only_the_most_recent_exchanges_per_agent() {
        let mut b = TrafficBuffer::default();
        for i in 0..(MAX_PER_AGENT as u64 + 10) {
            b.push("a", ex(i, i as i64));
        }
        b.push("b", ex(1, 1));
        assert_eq!(b.len("a"), MAX_PER_AGENT);
        assert_eq!(b.len("b"), 1);
        assert_eq!(
            b.since("a", 0).next().unwrap().seq,
            10,
            "oldest were dropped"
        );
    }

    #[test]
    fn every_exchange_gets_its_own_nonzero_id() {
        let mut b = TrafficBuffer::default();
        b.push("a", ex(7, 1));
        b.push("b", ex(7, 1));
        b.push("a", ex(7, 1));
        let ids: Vec<u64> = ["a", "b"]
            .iter()
            .flat_map(|agent| b.since(agent, 0).map(|e| e.uid))
            .collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|&id| id != 0));
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), 3);
    }

    #[test]
    fn since_filters_by_start_time_and_unknown_agents_are_empty() {
        let mut b = TrafficBuffer::default();
        b.push("a", ex(1, 100));
        b.push("a", ex(2, 200));
        let seqs: Vec<u64> = b.since("a", 150).map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2]);
        assert_eq!(b.since("nobody", 0).count(), 0);
    }
}
