//! Counted-work scaling invariants. Like rustc-perf, the gate is a counted
//! metric rather than wall time: for windowed policies the rows, groups and
//! buckets a decision touches must not depend on how much history precedes
//! the window, and with bounded lateness the retained state must not either.
//!
//! Sizes: the small checkpoint is `SENSYS_SCALE` × 2048 events (default 1 in
//! debug, 10 in release) and the large one is ten times that. Both are
//! multiples of every synthetic stream's period (256 keys × 2 tools × 4-step
//! failure cycle; skew period 4), so the window contents are identical at both
//! sizes and the counted work must be exactly equal, not merely bounded.
use super::{fixtures, test_executor::Executor};
use crate::optimizer::reference::Event;
use std::hint::black_box;
use std::time::Instant;

const PERIOD: u64 = 2048;
const SECOND: i64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    /// Customers round-robin over `keys`, time in step order.
    RoundRobin(u64),
    /// Same, with timestamps jittered out of step order (±2s, period 4).
    Skewed(u64),
    /// Every event is a fresh customer and a fresh amount.
    Churn,
}

impl Stream {
    fn event(self, step: u64) -> Event {
        match self {
            Stream::RoundRobin(keys) => fixtures::generated(step, keys),
            Stream::Skewed(keys) => fixtures::generated_skewed(step, keys),
            Stream::Churn => fixtures::generated_churn(step),
        }
    }
    fn label(self) -> String {
        match self {
            Stream::RoundRobin(k) => format!("{k} keys"),
            Stream::Skewed(k) => format!("{k} keys skewed"),
            Stream::Churn => "churn".into(),
        }
    }
    /// The customer that has in-window rows at `tip`.
    fn hot(self, tip: u64) -> String {
        match self {
            Stream::Churn => format!("customer_{tip}"),
            _ => "customer_0".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Work {
    rows_read: usize,
    join_pairs: usize,
    groups_visited: usize,
    buckets_visited: usize,
}

impl Work {
    fn show(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.rows_read, self.join_pairs, self.groups_visited, self.buckets_visited
        )
    }
}

struct Sample {
    work: Work,
    nanos: u128,
}

fn small() -> u64 {
    PERIOD
        * std::env::var("SENSYS_SCALE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(if cfg!(debug_assertions) { 1 } else { 10 })
}

fn load(exec: &mut Executor, stream: Stream, from: u64, to: u64) -> u128 {
    let start = Instant::now();
    for step in from..=to {
        exec.append(std::slice::from_ref(&stream.event(step)))
            .unwrap();
    }
    start.elapsed().as_nanos()
}

fn decide(exec: &mut Executor, tip: u64, customer: &str, jump: u64, limit: i64) -> Sample {
    let input = fixtures::context(
        &[],
        tip + jump,
        (tip + jump) as i64 * SECOND,
        customer,
        limit,
    );
    exec.metrics = Default::default();
    let start = Instant::now();
    exec.set_context(black_box(&input));
    black_box(exec.outcomes());
    let nanos = start.elapsed().as_nanos();
    assert!(!exec.late_proposal());
    Sample {
        work: Work {
            rows_read: exec.metrics.rows_read,
            join_pairs: exec.metrics.join_pairs,
            groups_visited: exec.metrics.groups_visited,
            buckets_visited: exec.metrics.buckets_visited,
        },
        nanos,
    }
}

struct Case {
    name: String,
    text: String,
    stream: Stream,
    /// Decision work must be identical at both sizes.
    bounded_work: bool,
    /// Retained rows must be identical at both sizes (bounded lateness).
    bounded_state: bool,
}

/// `weighted_exposure` has no window: its maintained join grows with history
/// by construction, so only its decision reads are gated and the one-customer
/// stream (a quadratic pair count) is not loaded at all.
fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    for (name, text) in fixtures::FIXTURES {
        let unbounded = name == "weighted_exposure";
        for stream in [
            Stream::RoundRobin(256),
            Stream::RoundRobin(1),
            Stream::Skewed(256),
            Stream::Skewed(1),
        ] {
            if unbounded && stream != Stream::RoundRobin(256) {
                continue;
            }
            // Unbounded lateness: time windows never expire rows.
            out.push(Case {
                name: name.into(),
                text: text.into(),
                stream,
                bounded_work: !unbounded,
                bounded_state: false,
            });
            // Bounded lateness: rows expire once past window + lateness.
            out.push(Case {
                name: format!("{name}+lateness"),
                text: fixtures::with_lateness(text, "10s"),
                stream,
                bounded_work: !unbounded,
                bounded_state: !unbounded,
            });
        }
    }
    for (name, body) in fixtures::CHURN_BODIES {
        out.push(Case {
            name: name.into(),
            text: fixtures::with_lateness(&fixtures::policy(body), "10s"),
            stream: Stream::Churn,
            bounded_work: true,
            bounded_state: true,
        });
    }
    out
}

#[test]
fn decision_work_is_independent_of_history_length() {
    let small = small();
    let large = small * 10;
    let mut failures = Vec::new();
    println!(
        "{:<34} {:<16} {:<20} {:>18} {:>18} {:>9} {:>9}",
        "policy", "stream", "scenario", "work@S r/j/g/b", "work@L r/j/g/b", "µs@S", "µs@L"
    );
    for case in cases() {
        let (_, plan) = fixtures::compile(&case.text);
        let mut exec = Executor::new(plan);
        let scenarios = |tip: u64| {
            [
                (
                    "matching_high_limit",
                    case.stream.hot(tip),
                    1u64,
                    1_000_000_000_000i64,
                ),
                ("matching_low_limit", case.stream.hot(tip), 1, 0),
                (
                    "absent_customer",
                    "absent".to_string(),
                    1,
                    1_000_000_000_000,
                ),
                (
                    "expired_window",
                    case.stream.hot(tip),
                    20,
                    1_000_000_000_000,
                ),
            ]
        };
        let load_small = load(&mut exec, case.stream, 1, small);
        let retained_small = exec.retained_rows();
        let at_small: Vec<_> = scenarios(small)
            .iter()
            .map(|(_, c, j, l)| decide(&mut exec, small, c, *j, *l))
            .collect();
        let load_large = load(&mut exec, case.stream, small + 1, large);
        let retained_large = exec.retained_rows();
        let at_large: Vec<_> = scenarios(large)
            .iter()
            .map(|(_, c, j, l)| decide(&mut exec, large, c, *j, *l))
            .collect();
        let label = case.stream.label();
        println!(
            "{:<34} {label:<16} {:<20} load {:>8.1}ms -> {:>8.1}ms, retained rows {retained_small} -> {retained_large}",
            case.name,
            "(append)",
            load_small as f64 / 1e6,
            load_large as f64 / 1e6,
        );
        if case.bounded_state && retained_small != retained_large {
            failures.push(format!(
                "{}/{label}: retained rows {retained_small} at {small} events vs {retained_large} at {large}",
                case.name
            ));
        }
        for ((scenario, ..), (s, l)) in scenarios(small).iter().zip(at_small.iter().zip(&at_large))
        {
            println!(
                "{:<34} {label:<16} {scenario:<20} {:>18} {:>18} {:>9.1} {:>9.1}",
                case.name,
                s.work.show(),
                l.work.show(),
                s.nanos as f64 / 1e3,
                l.nanos as f64 / 1e3
            );
            if case.bounded_work && s.work != l.work {
                failures.push(format!(
                    "{}/{label}/{scenario}: work {} at {small} events vs {} at {large}",
                    case.name,
                    s.work.show(),
                    l.work.show()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "work or state grew with history:\n{}",
        failures.join("\n")
    );
}
