//! Wall-clock report for the physical executor. Reporting only, never a gate:
//! timings are noisy, so the gate is the counted-work scaling test.
//!
//! Run with `cargo test --release --lib physical_report -- --ignored --nocapture`.
//! Sizes follow `SENSYS_SCALE` as in the scaling test. Output is a Markdown table.
use super::{fixtures, test_executor::Executor};
use std::hint::black_box;
use std::time::Instant;

const PERIOD: u64 = 2048;
const WARMUP: usize = 10;
const SAMPLES: usize = 200;

const SCENARIOS: [(&str, &str, u64, i64); 4] = [
    ("matching_high_limit", "customer_0", 1, 1_000_000_000_000),
    ("matching_low_limit", "customer_0", 1, 0),
    ("absent_customer", "absent", 1, 1_000_000_000_000),
    ("expired_window", "customer_0", 20, 1_000_000_000_000),
];

fn percentile(samples: &mut [u128], p: usize) -> f64 {
    samples.sort_unstable();
    samples[(samples.len() * p).div_ceil(100).saturating_sub(1)] as f64 / 1e3
}

#[test]
#[ignore = "release-mode wall-clock report; see module docs"]
fn physical_report() {
    if cfg!(debug_assertions) {
        eprintln!("physical_report: run with --release for meaningful timings");
        return;
    }
    let scale: u64 = std::env::var("SENSYS_SCALE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let sizes = [PERIOD * scale, PERIOD * scale * 10];
    println!("| policy | keys | events | append µs/event | retained rows | scenario | decision p50 µs | decision p95 µs |");
    println!("|---|---|---|---|---|---|---|---|");
    for (name, text) in fixtures::FIXTURES {
        for keys in [256u64, 1] {
            if name == "weighted_exposure" && keys == 1 {
                continue; // quadratic pair count by construction; see scaling test
            }
            let (_, plan) = fixtures::compile(text);
            let mut exec = Executor::new(plan);
            let mut from = 1;
            for &size in &sizes {
                let start = Instant::now();
                for step in from..=size {
                    exec.append(std::slice::from_ref(&fixtures::generated(step, keys)))
                        .unwrap();
                }
                let append = start.elapsed().as_nanos() as f64 / 1e3 / (size - from + 1) as f64;
                from = size + 1;
                let retained = exec.retained_rows();
                for (scenario, customer, jump, limit) in SCENARIOS {
                    let input = fixtures::context(
                        &[],
                        size + jump,
                        (size + jump) as i64 * 1_000_000_000,
                        customer,
                        limit,
                    );
                    let mut samples = vec![0u128; SAMPLES];
                    for i in 0..WARMUP + SAMPLES {
                        let start = Instant::now();
                        exec.set_context(black_box(&input));
                        black_box(exec.outcomes());
                        if i >= WARMUP {
                            samples[i - WARMUP] = start.elapsed().as_nanos();
                        }
                    }
                    println!(
                        "| {name} | {keys} | {size} | {append:.2} | {retained} | {scenario} | {:.1} | {:.1} |",
                        percentile(&mut samples, 50),
                        percentile(&mut samples, 95)
                    );
                }
            }
        }
    }
}
