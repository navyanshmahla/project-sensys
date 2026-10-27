//! Model-based (state-machine) testing of the physical executor.
//!
//! A generated command sequence drives the executor; the model is the
//! full-trace reference evaluator over the same history. Every decision must
//! agree on outcomes and on every retained binding, batch appends must equal
//! single appends, and a replayed executor must agree with the incremental one.
//! Timestamps arrive out of step order; with `MAX_LATENESS` set, events and
//! proposals behind the watermark must be refused exactly as the model says.
//! Proptest shrinks a failure to the shortest command sequence.
use super::{
    execution_tests::check,
    fixtures::{self, Spec},
    test_executor::Executor,
};
use crate::incremental_algebra::ir as a;
use crate::optimizer::reference::{Event, Outcome};
use proptest::prelude::*;

const SECOND: i64 = 1_000_000_000;

#[derive(Debug, Clone)]
enum Command {
    Append(Spec, i64),
    AppendBatch(Vec<(Spec, i64)>),
    /// `offset` is the proposal time relative to the last event's time; it
    /// may be negative (a proposal older than the newest history).
    Decide {
        customer: u64,
        jump: u64,
        offset: i64,
        limit: i64,
    },
    Replay,
}

fn spec(keys: u64, skew: bool) -> impl Strategy<Value = Spec> {
    let customer = if skew {
        // Hot key: most events hit customer_0.
        prop_oneof![4 => Just(0u64), 1 => 0..keys].boxed()
    } else {
        (0..keys).boxed()
    };
    (
        any::<bool>(),
        customer,
        -5i64..8,
        prop_oneof![5 => Just(1i64), 1 => Just(0i64), 1 => Just(2i64)],
        any::<bool>(),
        prop_oneof![5 => Just(false), 1 => Just(true)],
    )
        .prop_map(|(risk, customer, amount, divisor, note, failed)| Spec {
            risk,
            customer,
            amount,
            divisor,
            note,
            failed,
        })
}

/// Gap to the previous event's time: equal timestamps, exact window bounds,
/// window expiry, and out-of-order (negative) arrivals all occur.
fn gap() -> impl Strategy<Value = i64> {
    prop_oneof![
        1 => Just(0i64),
        6 => Just(SECOND),
        2 => (2i64..6).prop_map(|s| s * SECOND),
        1 => Just(12 * SECOND),
        1 => Just(13 * SECOND),
        2 => Just(-SECOND),
        1 => Just(-5 * SECOND),
        1 => Just(-12 * SECOND),
    ]
}

fn command(keys: u64, skew: bool) -> impl Strategy<Value = Command> {
    prop_oneof![
        5 => (spec(keys, skew), gap()).prop_map(|(s, g)| Command::Append(s, g)),
        2 => prop::collection::vec((spec(keys, skew), gap()), 1..5).prop_map(Command::AppendBatch),
        4 => (
            0..keys + 1,
            1u64..3,
            prop_oneof![4 => Just(SECOND), 1 => Just(0i64), 1 => Just(-3 * SECOND), 1 => Just(-15 * SECOND)],
            prop_oneof![Just(0i64), Just(10), Just(1_000_000)],
        )
            .prop_map(|(customer, jump, offset, limit)| Command::Decide {
                customer,
                jump,
                offset,
                limit,
            }),
        1 => Just(Command::Replay),
    ]
}

struct Model {
    exec: Executor,
    plan: super::ir::PhysicalProgramPlan,
    ir: crate::policy_ir::CompiledPolicyProgramIr,
    history: Vec<Event>,
    step: u64,
    time: i64,
    /// Newest admitted timestamp and the bundle's allowed lateness.
    watermark: Option<i64>,
    lateness: Option<i64>,
}

impl Model {
    fn new(text: &str) -> Self {
        let (ir, plan) = fixtures::compile(text);
        let lateness = ir
            .runtime
            .max_lateness
            .as_deref()
            .map(|ns| ns.parse::<i64>().unwrap());
        Self {
            exec: Executor::new(plan.clone()),
            plan,
            ir,
            history: vec![],
            step: 0,
            time: 0,
            watermark: None,
            lateness,
        }
    }

    fn late(&self, watermark: Option<i64>, time: i64) -> bool {
        matches!((self.lateness, watermark), (Some(d), Some(w)) if time < w - d)
    }

    fn events(&mut self, specs: &[(Spec, i64)]) -> Vec<Event> {
        specs
            .iter()
            .map(|(s, gap)| {
                self.step += 1;
                self.time += gap;
                fixtures::build(self.step, self.time, *s)
            })
            .collect()
    }

    /// Admit a batch the way the executor must: an event further than the
    /// lateness behind the running watermark refuses the whole batch.
    fn admit(&mut self, events: Vec<Event>) {
        let mut watermark = self.watermark;
        let mut late = false;
        for e in &events {
            let t: i64 = e.timestamp.to_string().parse().unwrap();
            late |= self.late(watermark, t);
            watermark = Some(watermark.map_or(t, |w| w.max(t)));
        }
        let before = self.exec.retained_rows();
        let result = self.exec.append(&events);
        if late {
            assert!(result.is_err(), "late append must be refused");
            assert_eq!(
                self.exec.retained_rows(),
                before,
                "refused append changed state"
            );
        } else {
            result.unwrap();
            self.history.extend(events);
            self.watermark = watermark;
        }
    }

    fn run(&mut self, command: &Command) {
        match command {
            Command::Append(s, gap) => {
                let events = self.events(&[(*s, *gap)]);
                self.admit(events);
            }
            Command::AppendBatch(specs) => {
                let events = self.events(specs);
                self.admit(events);
            }
            Command::Decide {
                customer,
                jump,
                offset,
                limit,
            } => {
                let customer = format!("customer_{customer}");
                let time = self.time + offset;
                let input =
                    fixtures::context(&self.history, self.step + jump, time, &customer, *limit);
                if self.late(self.watermark, time) {
                    self.exec.set_context(&input);
                    assert!(self.exec.late_proposal());
                    let expected = (Outcome::Error, Some(self.ir.runtime.malformed_event));
                    assert!(self.exec.outcomes().iter().all(|o| *o == expected));
                } else {
                    check(&mut self.exec, &self.ir, &input);
                }
            }
            Command::Replay => {
                let mut fresh = Executor::new(self.plan.clone());
                fresh.append(&self.history).unwrap();
                let input = fixtures::context(
                    &self.history,
                    self.step + 1,
                    self.watermark.unwrap_or(self.time).max(self.time) + SECOND,
                    "customer_0",
                    10,
                );
                check(&mut fresh, &self.ir, &input);
                self.exec.set_context(&input);
                assert_eq!(self.exec.outcomes(), fresh.outcomes());
                for (pi, policy) in self.plan.source.bundle.policies.iter().enumerate() {
                    for (id, _) in &self.plan.dataflow[pi].bindings {
                        let name = &policy.bindings[id.0 as usize].name;
                        for demand in [a::Demand::Presence, a::Demand::Value] {
                            assert_eq!(
                                self.exec.binding(pi, name, demand),
                                fresh.binding(pi, name, demand),
                                "replayed binding {name} differs"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Every fixture and body, each with 10s allowed lateness and unbounded.
fn sources() -> Vec<String> {
    let base: Vec<String> = fixtures::FIXTURES
        .iter()
        .map(|(_, text)| text.to_string())
        .chain(fixtures::BODIES.iter().map(|b| fixtures::policy(b)))
        .chain(
            fixtures::CHURN_BODIES
                .iter()
                .map(|(_, b)| fixtures::policy(b)),
        )
        .collect();
    base.iter()
        .map(|t| fixtures::with_lateness(t, "10s"))
        .chain(base.iter().cloned())
        .collect()
}

const SOURCES: usize =
    2 * (fixtures::FIXTURES.len() + fixtures::BODIES.len() + fixtures::CHURN_BODIES.len());

proptest! {
    // Default 256 cases; PROPTEST_CASES overrides for longer runs.
    #[test]
    fn executor_follows_the_full_trace_model(
        source in 0..SOURCES,
        commands in any::<bool>().prop_flat_map(|skew| prop::collection::vec(command(3, skew), 1..24)),
    ) {
        let mut model = Model::new(&sources()[source]);
        for command in &commands {
            model.run(command);
        }
        model.run(&Command::Replay);
    }
}

#[test]
fn every_fixture_compiles_and_decides_on_an_empty_history() {
    for text in sources() {
        let mut model = Model::new(&text);
        model.run(&Command::Decide {
            customer: 0,
            jump: 1,
            offset: SECOND,
            limit: 10,
        });
        model.run(&Command::Replay);
    }
}

/// Command sequences that proptest once shrank failures to. The seeds were
/// recorded before `Decide` had an `offset` and against an older source
/// list, so each sequence runs against every source with a 1s offset.
fn replay_on_every_source(commands: &[Command]) {
    for text in sources() {
        let mut model = Model::new(&text);
        for command in commands {
            model.run(command);
        }
        model.run(&Command::Replay);
    }
}

fn row(risk: bool, customer: u64) -> Spec {
    Spec {
        risk,
        customer,
        amount: 0,
        divisor: 1,
        note: false,
        failed: false,
    }
}

#[test]
fn decisions_after_a_four_second_gap() {
    let decide = |jump| Command::Decide {
        customer: 1,
        jump,
        offset: SECOND,
        limit: 0,
    };
    replay_on_every_source(&[
        Command::Append(row(true, 1), 0),
        Command::Append(row(false, 0), 4 * SECOND),
        decide(2),
        decide(1),
    ]);
}

#[test]
fn single_risk_event() {
    replay_on_every_source(&[Command::Append(row(true, 0), 0)]);
}

#[test]
fn single_non_risk_event() {
    replay_on_every_source(&[Command::Append(row(false, 0), 0)]);
}

#[test]
fn batch_with_equal_timestamps() {
    replay_on_every_source(&[Command::AppendBatch(vec![
        (row(true, 0), 0),
        (row(false, 0), SECOND),
        (row(false, 0), SECOND),
    ])]);
}
