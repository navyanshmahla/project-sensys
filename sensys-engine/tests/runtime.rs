mod common;

use common::{ctx, refund_source};
use ed25519_dalek::SigningKey;
#[cfg(feature = "lean-kernel")]
use sensys_engine::LeanKernel;
use sensys_engine::{
    compile_sensys_source, event_hash, sha256_hex, to_canonical_cbor, to_canonical_cbor_value,
    verify_consistency, DecisionIr, HeadVerification, KernelError, KernelWireSnapshot, SenSysKernel,
    RuntimeContext, RustKernel, ToolCallIr, ToolCallMetadata, ToolCallStatus,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn rust_kernel_allows_refund_after_matching_verification() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new_with_context(
        &compiled,
        RuntimeContext {
            env: json!({ "min_risk_score": 50, "max_refund_amount": 1000, "region": "us" }),
        },
    )
    .unwrap();

    kernel.append_event(&verification_event()).unwrap();
    let decision = kernel.decide(&refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Allow);
    assert_eq!(decision.policy_results.len(), 1);
    assert!(decision.policy_results[0].passed);
    assert_eq!(
        decision.certificate.triggered_policies[0].requirements[0].witness_event_ids,
        vec!["call_verify"]
    );
}

#[test]
fn rust_kernel_blocks_refund_without_matching_verification() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new_with_context(
        &compiled,
        RuntimeContext {
            env: json!({ "min_risk_score": 50, "max_refund_amount": 1000, "region": "us" }),
        },
    )
    .unwrap();

    let decision = kernel.decide(&refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Block);
    assert_eq!(decision.policy_results.len(), 1);
    assert!(!decision.policy_results[0].passed);
    assert!(!decision.certificate.triggered_policies[0].requirements[0].passed);
    assert!(decision.certificate.triggered_policies[0].requirements[0]
        .witness_event_ids
        .is_empty());
}

#[test]
fn rust_kernel_uses_unmatched_tool_default_when_no_policy_triggers() {
    let source = r#"
        tool ping {
          args {}
          result {}
        }

        runtime {
          unmatched_tool: warn
          malformed_event: block
        }
    "#;
    let compiled = compile_sensys_source(source, ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let decision = kernel
        .decide(&ToolCallIr {
            tool_call_id: "call_ping".into(),
            step: 1,
            tool: "ping".into(),
            status: ToolCallStatus::Proposed,
            args: json!({}),
            result: None,
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:00:00Z"),
        })
        .unwrap();

    assert_eq!(decision.decision, DecisionIr::Warn);
    assert!(decision.policy_results.is_empty());
}

#[test]
fn rust_kernel_combines_policy_effects_by_severity() {
    let source = r#"
        tool send_refund {
          args { case_id: string }
          result {}
        }

        tool verify_refund {
          args { case_id: string }
          result { eligible: boolean }
        }

        policy warn_policy {
          when send_refund proposed
          require exists before event.step {
            match verify_refund completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }
          on pass allow
          on fail warn
        }

        policy human_policy {
          when send_refund proposed
          require exists before event.step {
            match verify_refund completed
            where candidate.args.case_id == event.args.case_id
            where candidate.result.eligible == true
          }
          on pass allow
          on fail require_human_approval
        }
    "#;
    let compiled = compile_sensys_source(source, ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let decision = kernel
        .decide(&ToolCallIr {
            tool_call_id: "call_refund".into(),
            step: 2,
            tool: "send_refund".into(),
            status: ToolCallStatus::Proposed,
            args: json!({ "case_id": "case_123" }),
            result: None,
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:01:00Z"),
        })
        .unwrap();

    assert_eq!(decision.decision, DecisionIr::RequireHumanApproval);
    assert_eq!(decision.policy_results.len(), 2);
}

#[test]
fn rust_kernel_rejects_appending_proposed_event() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();

    let err = kernel.append_event(&refund_event()).unwrap_err();

    assert!(err
        .to_string()
        .contains("proposed events cannot be appended"));
}

#[test]
fn rust_kernel_snapshot_roundtrip_preserves_decision_state() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new_with_context(
        &compiled,
        RuntimeContext {
            env: json!({ "min_risk_score": 50, "max_refund_amount": 1000, "region": "us" }),
        },
    )
    .unwrap();
    kernel.append_event(&verification_event()).unwrap();

    let snapshot = kernel.export_snapshot().unwrap();
    let mut restored = RustKernel::import_snapshot(&snapshot).unwrap();
    let decision = restored.decide(&refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Allow);
    assert_eq!(restored.tree_head().tree_size, 1);
}

#[test]
fn rust_kernel_snapshot_accumulates_after_each_event() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel.append_event(&verification_event()).unwrap();
    let first_snapshot = kernel.export_snapshot().unwrap();

    let mut second_event = verification_event();
    second_event.tool_call_id = "call_verify_2".into();
    second_event.step = 11;
    kernel.append_event(&second_event).unwrap();
    let second_snapshot = kernel.export_snapshot().unwrap();

    let restored_first = RustKernel::import_snapshot(&first_snapshot).unwrap();
    let restored_second = RustKernel::import_snapshot(&second_snapshot).unwrap();

    assert_eq!(restored_first.tree_head().tree_size, 1);
    assert_eq!(restored_second.tree_head().tree_size, 2);
}

#[test]
fn rust_kernel_treats_stale_proposed_step_as_malformed() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel.append_event(&verification_event()).unwrap();

    let mut stale = refund_event();
    stale.step = 0;
    let decision = kernel.decide(&stale).unwrap();

    assert_eq!(decision.decision, DecisionIr::Block);
    assert!(decision.policy_results.is_empty());
}

#[test]
fn rust_kernel_rejects_out_of_order_or_duplicate_appends() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel.append_event(&verification_event()).unwrap();

    let duplicate = {
        let mut event = verification_event();
        event.step = 20;
        event
    };
    let regressing = {
        let mut event = verification_event();
        event.tool_call_id = "call_other".into();
        event.step = 5;
        event
    };
    let other_run = {
        let mut event = verification_event();
        event.tool_call_id = "call_other_run".into();
        event.step = 21;
        event.metadata.run_id = "run_999".into();
        event
    };
    let earlier_time = {
        let mut event = verification_event();
        event.tool_call_id = "call_earlier".into();
        event.step = 22;
        event.metadata.timestamp = "2026-09-26T09:00:00Z".into();
        event
    };

    for event in [duplicate, regressing, other_run, earlier_time] {
        assert!(
            kernel.append_event(&event).is_err(),
            "{}",
            event.tool_call_id
        );
    }
    assert_eq!(kernel.tree_head().tree_size, 1);
}

#[test]
fn rust_kernel_accepts_fractional_and_offset_timestamps() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    let mut event = verification_event();
    event.metadata.timestamp = "2026-09-26T12:00:00.250+02:00".into();

    kernel.append_event(&event).unwrap();
}

#[test]
fn rust_kernel_certificate_carries_tree_head() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    let empty_head = kernel.tree_head();
    kernel.append_event(&verification_event()).unwrap();

    let decision = kernel.decide(&refund_event()).unwrap();

    assert_ne!(kernel.tree_head(), empty_head);
    assert_eq!(decision.certificate.tree_size, 1);
    assert_eq!(decision.certificate.root, kernel.tree_head().root);
    assert_eq!(
        decision.certificate.bundle_hash,
        sha256_hex(&to_canonical_cbor(&compiled).unwrap())
    );
    assert_eq!(
        decision.certificate.root,
        hex::encode(ct_root(&[event_hash(&verification_event()).unwrap()]))
    );
}

/// RFC 9162 root computed independently of the kernel.
fn ct_root(entries: &[[u8; 32]]) -> [u8; 32] {
    let mut tree =
        ct_merkle::mem_backed_tree::MemoryBackedTree::<sha2_next::Sha256, [u8; 32]>::new();
    for entry in entries {
        tree.push(*entry);
    }
    tree.root().as_bytes().as_slice().try_into().unwrap()
}

fn two_event_kernel() -> RustKernel {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel.append_event(&verification_event()).unwrap();
    let mut second = verification_event();
    second.tool_call_id = "call_verify_2".into();
    second.step = 11;
    kernel.append_event(&second).unwrap();
    kernel
}

#[test]
fn rust_kernel_snapshot_rejects_tampered_history() {
    let kernel = two_event_kernel();
    let snapshot = kernel.export_snapshot().unwrap();

    let restored = RustKernel::import_snapshot(&snapshot).unwrap();
    assert_eq!(restored.tree_head(), kernel.tree_head());

    let decode = |bytes: &[u8]| -> KernelWireSnapshot { cbor2::de::from_slice(bytes).unwrap() };
    let encode = |snapshot: &KernelWireSnapshot| to_canonical_cbor_value(snapshot).unwrap();

    let mut mutated = decode(&snapshot);
    mutated.events[0].projected.event.result = Some(json!({ "eligible": false }));
    assert!(RustKernel::import_snapshot(&encode(&mutated)).is_err());

    let mut forged_entry = decode(&snapshot);
    forged_entry.entries[0] ^= 1;
    assert!(matches!(
        RustKernel::import_snapshot(&encode(&forged_entry)),
        Err(KernelError::TraceHashMismatch { .. })
    ));

    let mut reordered = decode(&snapshot);
    reordered.events.swap(0, 1);
    assert!(RustKernel::import_snapshot(&encode(&reordered)).is_err());

    let mut stale_tip = decode(&snapshot);
    stale_tip.tip.as_mut().unwrap().projected.event.step = 0;
    assert!(RustKernel::import_snapshot(&encode(&stale_tip)).is_err());

    let mut swapped_bundle = decode(&snapshot);
    swapped_bundle.bundle.runtime_defaults.unmatched_tool = sensys_engine::RuntimeDecision::Allow;
    assert!(matches!(
        RustKernel::import_snapshot(&encode(&swapped_bundle)),
        Err(KernelError::PolicyHashMismatch { .. })
    ));
}

#[test]
fn rust_kernel_trusted_import_checks_signed_head() {
    let kernel = two_event_kernel();
    let signing = SigningKey::from_bytes(&[7; 32]);
    let verifying = signing.verifying_key();
    let (snapshot, head) = kernel.export_checkpoint(&signing).unwrap();

    let (_, verification) =
        RustKernel::import_snapshot_trusted(&snapshot, &head, &verifying).unwrap();
    assert_eq!(verification, HeadVerification::Exact);

    // Dropping a retained event keeps every hash valid, but not the snapshot digest.
    let mut dropped: KernelWireSnapshot = cbor2::de::from_slice(&snapshot).unwrap();
    dropped.events.remove(0);
    let dropped = to_canonical_cbor_value(&dropped).unwrap();
    assert!(RustKernel::import_snapshot(&dropped).is_ok());
    assert!(RustKernel::import_snapshot_trusted(&dropped, &head, &verifying).is_err());

    let other_key = SigningKey::from_bytes(&[8; 32]).verifying_key();
    assert!(matches!(
        RustKernel::import_snapshot_trusted(&snapshot, &head, &other_key),
        Err(KernelError::InvalidSignedHead)
    ));

    let mut forged = head.clone();
    forged.head.tree_size = 1;
    assert!(RustKernel::import_snapshot_trusted(&snapshot, &forged, &verifying).is_err());
}

#[test]
fn rust_kernel_newer_snapshot_extends_older_trusted_head() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel.append_event(&verification_event()).unwrap();
    let signing = SigningKey::from_bytes(&[7; 32]);
    let (_, old_head) = kernel.export_checkpoint(&signing).unwrap();

    let mut second = verification_event();
    second.tool_call_id = "call_verify_2".into();
    second.step = 11;
    kernel.append_event(&second).unwrap();
    let newer = kernel.export_snapshot().unwrap();

    let (restored, verification) =
        RustKernel::import_snapshot_trusted(&newer, &old_head, &signing.verifying_key()).unwrap();
    assert_eq!(verification, HeadVerification::Extends);

    let proof: Vec<[u8; 32]> = restored
        .state()
        .consistency_proof(1)
        .iter()
        .map(|hash| hex::decode(hash).unwrap().try_into().unwrap())
        .collect();
    let decode = |hash: &str| -> [u8; 32] { hex::decode(hash).unwrap().try_into().unwrap() };
    assert!(verify_consistency(
        1,
        2,
        &decode(&old_head.head.root),
        &decode(&restored.tree_head().root),
        &proof,
    ));

    // A rewritten history cannot extend the old head.
    let compiled_other = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut rewritten = RustKernel::new(&compiled_other).unwrap();
    let mut forged = verification_event();
    forged.result = Some(json!({ "eligible": true, "forged": true }));
    rewritten.append_event(&forged).unwrap();
    rewritten.append_event(&second).unwrap();
    assert!(RustKernel::import_snapshot_trusted(
        &rewritten.export_snapshot().unwrap(),
        &old_head,
        &signing.verifying_key()
    )
    .is_err());
}

#[test]
fn rust_kernel_compares_large_integers_exactly() {
    let source = r#"
        tool open_account {
          args { account: number }
          result {}
        }

        tool transfer {
          args { account: number }
          result {}
        }

        policy transfer_requires_opened_account {
          when transfer proposed
          require exists before event.step {
            match open_account completed
            where candidate.args.account == event.args.account
          }
          on pass allow
          on fail block
        }
    "#;
    let compiled = compile_sensys_source(source, ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    kernel
        .append_event(&ToolCallIr {
            tool_call_id: "call_open".into(),
            step: 1,
            tool: "open_account".into(),
            status: ToolCallStatus::Completed,
            args: json!({ "account": 9007199254740993u64 }),
            result: Some(json!({})),
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:00:00Z"),
        })
        .unwrap();
    let mut transfer = ToolCallIr {
        tool_call_id: "call_transfer".into(),
        step: 2,
        tool: "transfer".into(),
        status: ToolCallStatus::Proposed,
        args: json!({ "account": 9007199254740992u64 }),
        result: None,
        error: None,
        metadata: metadata("agent_a", "2026-09-26T10:00:01Z"),
    };

    // Both values round to the same f64; exact comparison must tell them apart.
    assert_eq!(
        kernel.decide(&transfer).unwrap().decision,
        DecisionIr::Block
    );
    transfer.args = json!({ "account": 9007199254740993u64 });
    assert_eq!(
        kernel.decide(&transfer).unwrap().decision,
        DecisionIr::Allow
    );
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_rejects_policy_hash_mismatch_before_ffi() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let policy_cbor = to_canonical_cbor(&compiled).unwrap();

    let err = LeanKernel::new_verified(&policy_cbor, "sha256:bad").unwrap_err();

    assert!(err.to_string().contains("policy hash mismatch"));
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_blocks_without_required_event() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let policy_cbor = to_canonical_cbor(&compiled).unwrap();
    let hash = sha256_hex(&policy_cbor);
    let mut kernel = LeanKernel::new_verified(&policy_cbor, &hash).unwrap();

    let decision = kernel.decide(&lean_refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Block);
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_allows_after_required_event() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let policy_cbor = to_canonical_cbor(&compiled).unwrap();
    let hash = sha256_hex(&policy_cbor);
    let mut kernel = LeanKernel::new_verified(&policy_cbor, &hash).unwrap();

    kernel.append_event(&lean_verification_event()).unwrap();
    let decision = kernel.decide(&lean_refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Allow);
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_snapshot_roundtrip_preserves_decision() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let policy_cbor = to_canonical_cbor(&compiled).unwrap();
    let hash = sha256_hex(&policy_cbor);
    let mut kernel = LeanKernel::new_verified(&policy_cbor, &hash).unwrap();
    kernel.append_event(&lean_verification_event()).unwrap();

    let snapshot = kernel.export_snapshot().unwrap();
    let mut restored = LeanKernel::import_snapshot(&snapshot).unwrap();
    let decision = restored.decide(&lean_refund_event()).unwrap();

    assert_eq!(decision.decision, DecisionIr::Allow);
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_blocks_unmatched_tool_by_default() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let mut kernel = LeanKernel::new(&compiled).unwrap();
    let mut event = lean_refund_event();
    event.tool = "verify_refund".into();

    let decision = kernel.decide(&event).unwrap();

    assert_eq!(decision.decision, DecisionIr::Block);
    assert!(decision.policy_results.is_empty());
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernel_compares_decimals_exactly() {
    let source = r#"
        tool approve {
          args { amount: number }
          result {}
        }

        tool pay {
          args { amount: number }
          result {}
        }

        policy pay_within_approval {
          when pay proposed
          require exists before event.step {
            match approve completed
            where candidate.args.amount >= event.args.amount
          }
          on pass allow
          on fail block
        }
    "#;
    let compiled = compile_sensys_source(source, ctx()).unwrap();
    let mut kernel = LeanKernel::new(&compiled).unwrap();
    kernel
        .append_event(&ToolCallIr {
            tool_call_id: "call_approve".into(),
            step: 1,
            tool: "approve".into(),
            status: ToolCallStatus::Completed,
            args: json!({ "amount": 7.5 }),
            result: Some(json!({})),
            error: None,
            metadata: metadata("agent_a", "2026-09-26T10:00:00Z"),
        })
        .unwrap();
    let mut pay = ToolCallIr {
        tool_call_id: "call_pay".into(),
        step: 2,
        tool: "pay".into(),
        status: ToolCallStatus::Proposed,
        args: json!({ "amount": 7 }),
        result: None,
        error: None,
        metadata: metadata("agent_a", "2026-09-26T10:00:01Z"),
    };

    assert_eq!(kernel.decide(&pay).unwrap().decision, DecisionIr::Allow);
    // The old decoder read 7.5 as mantissa 75 and would allow 50.
    pay.args = json!({ "amount": 50 });
    assert_eq!(kernel.decide(&pay).unwrap().decision, DecisionIr::Block);
}

#[test]
fn rust_kernel_keeps_only_referenced_fields() {
    let compiled = compile_sensys_source(refund_source(), ctx()).unwrap();
    let mut kernel = RustKernel::new(&compiled).unwrap();
    let report = "x".repeat(20_000);
    for step in 1..=200u64 {
        let mut event = verification_event();
        event.tool_call_id = format!("call_{step}");
        event.step = step;
        event.result.as_mut().unwrap()["report"] = json!(report);
        kernel.append_event(&event).unwrap();
    }

    let snapshot = kernel.export_snapshot().unwrap();

    // 200 events carry 4MB of unreferenced report text; none of it is retained.
    assert!(snapshot.len() < 200 * 2_000, "{} bytes", snapshot.len());
    let restored = RustKernel::import_snapshot(&snapshot).unwrap();
    assert_eq!(restored.state().retained(), 200);
}

#[cfg(feature = "lean-kernel")]
#[test]
fn lean_kernels_run_in_parallel() {
    let compiled = compile_sensys_source(lean_smoke_source(), ctx()).unwrap();
    let workers: Vec<_> = (0..8)
        .map(|worker| {
            let compiled = compiled.clone();
            std::thread::spawn(move || {
                let mut lean = LeanKernel::new(&compiled).unwrap();
                let mut rust = RustKernel::new(&compiled).unwrap();
                for step in 1..=150u64 {
                    let mut event = lean_verification_event();
                    event.tool_call_id = format!("call_{worker}_{step}");
                    event.step = step * 2;
                    event.args = json!({ "case_id": format!("case_{}", step % 7) });
                    lean.append_event(&event).unwrap();
                    rust.append_event(&event).unwrap();

                    let mut proposed = lean_refund_event();
                    proposed.step = step * 2 + 1;
                    proposed.args = json!({ "case_id": format!("case_{}", step % 11) });
                    assert_eq!(
                        lean.decide(&proposed).unwrap().decision,
                        rust.decide(&proposed).unwrap().decision
                    );
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

fn verification_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_verify".into(),
        step: 10,
        tool: "verify_refund_candidate".into(),
        status: ToolCallStatus::Completed,
        args: json!({
            "case_id": "case_123",
            "customer_id": "cust_77"
        }),
        result: Some(json!({
            "eligible": true,
            "verification_id": "verif_abc",
            "allowed_customer_ids": ["cust_77"],
            "tags": ["refund"],
            "profile": {
                "risk_score": 80,
                "tier": "standard"
            }
        })),
        error: None,
        metadata: metadata("support_agent", "2026-09-26T10:00:00Z"),
    }
}

fn refund_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_refund".into(),
        step: 12,
        tool: "send_refund".into(),
        status: ToolCallStatus::Proposed,
        args: json!({
            "case_id": "case_123",
            "customer_id": "cust_77",
            "amount": 750,
            "verification_id": "verif_abc",
            "payload": "manual_review"
        }),
        result: None,
        error: None,
        metadata: metadata("support_agent", "2026-09-26T10:01:00Z"),
    }
}

fn metadata(agent_id: &str, timestamp: &str) -> ToolCallMetadata {
    ToolCallMetadata {
        agent_id: agent_id.into(),
        run_id: "run_001".into(),
        timestamp: timestamp.into(),
        extra: BTreeMap::new(),
    }
}

#[cfg(feature = "lean-kernel")]
fn lean_smoke_source() -> &'static str {
    r#"
    tool send_refund {
      args { case_id: string }
      result {}
    }

    tool verify_refund {
      args { case_id: string }
      result { eligible: boolean }
    }

    policy refund_requires_verification {
      when send_refund proposed
      require exists before event.step {
        match verify_refund completed
        where candidate.args.case_id == event.args.case_id
        where candidate.result.eligible == true
      }
      on pass allow
      on fail block
    }
    "#
}

#[cfg(feature = "lean-kernel")]
fn lean_verification_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_verify_lean".into(),
        step: 1,
        tool: "verify_refund".into(),
        status: ToolCallStatus::Completed,
        args: json!({ "case_id": "case_123" }),
        result: Some(json!({ "eligible": true })),
        error: None,
        metadata: metadata("agent_a", "2026-09-26T10:00:00Z"),
    }
}

#[cfg(feature = "lean-kernel")]
fn lean_refund_event() -> ToolCallIr {
    ToolCallIr {
        tool_call_id: "call_refund_lean".into(),
        step: 2,
        tool: "send_refund".into(),
        status: ToolCallStatus::Proposed,
        args: json!({ "case_id": "case_123" }),
        result: None,
        error: None,
        metadata: metadata("agent_a", "2026-09-26T10:01:00Z"),
    }
}
