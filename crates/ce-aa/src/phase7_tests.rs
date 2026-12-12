use super::tests::{Memory, enable, engine};
use super::*;
use ce_core::*;
use iced_x86::{Decoder, DecoderOptions};
use std::sync::atomic::Ordering;

#[test]
fn align_forms_arbitrary_boundaries_and_noop_padding() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(
        &mut engine,
        "10000:\ndb 1\nalign 10 CC\ndb 2\nalign(5)\ndb 3\nalign(1)",
    );
    assert_eq!(memory.bytes(0x10001, 15), vec![0xcc; 15]);
    assert_eq!(memory.bytes(0x10010, 4), vec![2, 0, 0, 3]);
    engine.disable(id, None, &Cancellation::default()).unwrap();
    for source in [
        "10000:\nalign 0",
        "alloc(x,1)\nx:\ndb 1\nalign 10",
        "10000:\nalign 2000000",
    ] {
        assert!(engine.check(source, &Cancellation::default()).is_err());
    }
    engine
        .check("100000000:\nalign 100000000", &Cancellation::default())
        .unwrap();
    let id = enable(&mut engine, "10000:\ndb 1\nalign (int)4 (int)511\ndb 2");
    assert_eq!(memory.bytes(0x10000, 5), [1, 255, 255, 255, 2]);
    engine.disable(id, None, &Cancellation::default()).unwrap();
    assert!(
        engine
            .check("FFFFFFFFFFFFFFFE:\nalign #-1", &Cancellation::default())
            .is_err()
    );
}
#[test]
fn reassemble_preserves_branch_targets_in_both_architectures() {
    for width in [4, 8] {
        for bytes in [&[0xe8, 0x0b, 0, 0, 0][..], &[0xeb, 0x0e], &[0x75, 0x0e]] {
            let memory = Memory::new(width);
            memory.write(0x10000, bytes).unwrap();
            let mut engine = engine(&memory);
            enable(
                &mut engine,
                "10100:\nreassemble(10000)\n10200:\nreadmem(10000,2)",
            );
            let output = memory.bytes(0x10100, 15);
            let mut decoder =
                Decoder::with_ip((width * 8) as u32, &output, 0x10100, DecoderOptions::NONE);
            let instruction = decoder.decode();
            assert_eq!(instruction.near_branch_target(), 0x10010);
            assert!(instruction.len() >= 5);
            assert_eq!(memory.bytes(0x10200, 2), bytes[..2]);
        }
    }
}
#[test]
fn reassemble_preserves_rip_relative_memory_and_rejects_short_range_overflow() {
    let memory = Memory::new(8);
    memory
        .write(0x10000, &[0x48, 0x8b, 0x05, 0xf9, 0x0f, 0, 0])
        .unwrap();
    let mut engine = engine(&memory);
    enable(&mut engine, "10100:\nreassemble(10000)");
    let bytes = memory.bytes(0x10100, 7);
    assert_eq!(
        Decoder::with_ip(64, &bytes, 0x10100, DecoderOptions::NONE)
            .decode()
            .ip_rel_memory_address(),
        0x11000
    );
    memory.write(0x10000, &[0xe2, 0x0e]).unwrap();
    assert!(
        engine
            .check("11000:\nreassemble(10000)", &Cancellation::default())
            .is_err()
    );
    memory
        .state
        .lock()
        .unwrap()
        .data
        .insert(0x1_0000_0000, vec![0; 4096]);
    memory
        .write(0x10000, &[0x48, 0x8b, 0x05, 0xf9, 0x0f, 0, 0])
        .unwrap();
    assert!(
        engine
            .check("100000000:\nreassemble(10000)", &Cancellation::default())
            .is_err()
    );
}
#[test]
fn reassemble_reads_only_the_instruction_and_rechecks_source_before_writing() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    memory.write(0x11fff, &[0xc3]).unwrap();
    let id = enable(&mut engine, "10030:\nreassemble(11FFF)");
    assert_eq!(memory.bytes(0x10030, 1), vec![0xc3]);
    engine.disable(id, None, &Cancellation::default()).unwrap();
    memory.write(0x11fff, &[0x0f]).unwrap();
    assert!(
        engine
            .check("10030:\nreassemble(11FFF)", &Cancellation::default())
            .is_err()
    );
    memory.write(0x10000, &[0xe8, 0x0b, 0, 0, 0]).unwrap();
    {
        let mut state = memory.state.lock().unwrap();
        state.writes = 0;
        state.mutate_source = true;
    }
    let error = engine
        .enable(
            "source",
            "10100:\nreassemble(10000)",
            &Cancellation::default(),
        )
        .unwrap_err();
    assert!(error.message.contains("source changed"));
    assert_eq!(memory.state.lock().unwrap().writes, 0);
}
#[test]
fn globals_share_addresses_and_persist_data_after_disable() {
    for width in [4, 8] {
        let memory = Memory::new(width);
        let mut engine = engine(&memory);
        let first = enable(
            &mut engine,
            "globalalloc(shared,8)\nshared:\ndq 1234\n10000:\ndb 1",
        );
        let address = engine.globals().unwrap()[0].allocation.address;
        let second = enable(&mut engine, "globalalloc(SHARED,8)\nregistersymbol(shared)");
        assert!(engine.clear_globals().is_err());
        memory.write(address, &99_u64.to_le_bytes()).unwrap();
        engine
            .disable(first, None, &Cancellation::default())
            .unwrap();
        engine
            .disable(
                second,
                Some("globalalloc(shared,8)"),
                &Cancellation::default(),
            )
            .unwrap();
        assert_eq!(memory.bytes(address, 8), 99_u64.to_le_bytes());
        assert_eq!(memory.bytes(0x10000, 1), vec![0x90]);
        assert!(engine.globals().unwrap()[0].registered);
        let again = enable(&mut engine, "globalalloc(shared,8)");
        assert_eq!(engine.globals().unwrap()[0].allocation.address, address);
        engine
            .disable(again, None, &Cancellation::default())
            .unwrap();
        engine.clear_globals().unwrap();
        assert!(engine.globals().unwrap().is_empty());
        assert!(memory.state.lock().unwrap().allocations.is_empty());
    }
}
#[test]
fn global_symbol_operations_and_size_conflicts_are_explicit() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "globalalloc(g,8)\nglobalalloc(G,8,10000)");
    assert!(
        engine
            .check("globalalloc(g,4)", &Cancellation::default())
            .is_err()
    );
    assert!(
        engine
            .check_disable(id, "dealloc(g)", &Cancellation::default())
            .is_err()
    );
    engine
        .disable(id, Some("unregistersymbol(g)"), &Cancellation::default())
        .unwrap();
    assert!(!engine.globals().unwrap()[0].registered);
    let id = enable(
        &mut engine,
        "globalalloc(g,8)\nregistersymbol(g)\nregistersymbol(g)",
    );
    assert!(engine.globals().unwrap()[0].registered);
    engine.disable(id, None, &Cancellation::default()).unwrap();
    engine.clear_globals().unwrap();
    let id = enable(&mut engine, "alloc(g,8)\nregistersymbol(g)");
    assert!(
        engine
            .check("globalalloc(g,8)", &Cancellation::default())
            .is_err()
    );
    engine.disable(id, None, &Cancellation::default()).unwrap();
}
#[test]
fn local_labels_cannot_shadow_managed_globals() {
    for width in [4, 8] {
        for hidden in [true, false] {
            let memory = Memory::new(width);
            let mut engine = engine(&memory);
            let id = enable(&mut engine, "globalalloc(g,8)\ng:\ndq 42");
            let address = engine.globals().unwrap()[0].allocation.address;
            engine
                .disable(
                    id,
                    hidden.then_some("unregistersymbol(g)"),
                    &Cancellation::default(),
                )
                .unwrap();
            let writes = memory.state.lock().unwrap().writes;
            for registration in ["\nregistersymbol(g)", ""] {
                let source = format!("label(G)\n10000:\ng:\ndb 1{registration}");
                let error = engine
                    .enable(&source, &source, &Cancellation::default())
                    .unwrap_err();
                assert!(error.message.contains("duplicate symbol: g"), "{error}");
                let error = engine.check(&source, &Cancellation::default()).unwrap_err();
                assert!(error.message.contains("duplicate symbol: g"), "{error}");
                assert!(engine.list().is_empty());
                assert_eq!(memory.state.lock().unwrap().writes, writes);
                assert_eq!(memory.bytes(0x10000, 1), [0x90]);
                assert_eq!(memory.bytes(address, 8), 0x42_u64.to_le_bytes());
                let globals = engine.globals().unwrap();
                assert_eq!(globals.len(), 1);
                assert_eq!(globals[0].allocation.address, address);
                assert_eq!(globals[0].registered, !hidden);
            }
            engine.clear_globals().unwrap();
            let id = enable(&mut engine, "label(g)\n10000:\ng:\ndb 1\nregistersymbol(g)");
            assert_eq!(engine.list()[0].symbols["g"], 0x10000);
            engine.disable(id, None, &Cancellation::default()).unwrap();
        }
    }
}
#[test]
fn disable_labels_cannot_shadow_managed_globals_in_saved_locals() {
    for width in [4, 8] {
        for hidden in [true, false] {
            let memory = Memory::new(width);
            let mut engine = engine(&memory);
            let source = if hidden {
                "globalalloc(g,8)\ng:\ndq 42\nunregistersymbol(g)"
            } else {
                "globalalloc(g,8)\ng:\ndq 42"
            };
            let id = enable(&mut engine, source);
            let address = engine.globals().unwrap()[0].allocation.address;
            let writes = memory.state.lock().unwrap().writes;
            let disable = "label(G)\n10000:\ng:\ndb 1\nregistersymbol(g)";
            let error = engine
                .check_disable(id, disable, &Cancellation::default())
                .unwrap_err();
            assert!(error.message.contains("duplicate symbol: g"), "{error}");
            let error = engine
                .disable(id, Some(disable), &Cancellation::default())
                .unwrap_err();
            assert!(error.message.contains("duplicate symbol: g"), "{error}");
            assert_eq!(engine.list()[0].state, ActivationState::RecoveryRequired);
            assert_eq!(memory.state.lock().unwrap().writes, writes);
            assert_eq!(memory.bytes(0x10000, 1), [0x90]);
            assert_eq!(memory.bytes(address, 8), 0x42_u64.to_le_bytes());
            assert_eq!(engine.globals().unwrap()[0].registered, !hidden);
            engine.disable(id, None, &Cancellation::default()).unwrap();
            engine.clear_globals().unwrap();
        }
    }
}
#[test]
fn global_check_and_failed_initialization_release_or_retain_recoverable_resources() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    engine
        .check("globalalloc(g,8)\ng:\ndq 1", &Cancellation::default())
        .unwrap();
    assert!(engine.globals().unwrap().is_empty());
    assert!(memory.state.lock().unwrap().allocations.is_empty());
    memory.state.lock().unwrap().release_fail = true;
    assert!(
        engine
            .check("globalalloc(g,8)", &Cancellation::default())
            .is_err()
    );
    assert_eq!(
        engine.globals().unwrap()[0].state,
        ActivationState::RecoveryRequired
    );
    assert!(!engine.globals().unwrap()[0].registered);
    assert!(engine.clear_globals().is_err());
    memory.state.lock().unwrap().release_fail = false;
    engine.recover(engine.list()[0].handle).unwrap();
    assert!(engine.globals().unwrap().is_empty());
}
#[test]
fn existing_global_writes_rollback_on_failure_and_disable_writes_commit() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "globalalloc(g,8)\ng:\ndq 42");
    let address = engine.globals().unwrap()[0].allocation.address;
    engine.disable(id, None, &Cancellation::default()).unwrap();
    memory.state.lock().unwrap().partial = true;
    assert!(
        engine
            .enable(
                "test",
                "globalalloc(g,8)\ng:\ndq 1234",
                &Cancellation::default()
            )
            .is_err()
    );
    assert_eq!(memory.bytes(address, 8), 0x42_u64.to_le_bytes());
    let id = enable(&mut engine, "globalalloc(g,8)");
    engine
        .disable(id, Some("g:\ndq 99"), &Cancellation::default())
        .unwrap();
    assert_eq!(memory.bytes(address, 8), 0x99_u64.to_le_bytes());
    let id = enable(&mut engine, "globalalloc(g,8)");
    memory.state.lock().unwrap().partial = true;
    assert!(
        engine
            .disable(id, Some("g:\ndq 1234"), &Cancellation::default())
            .is_err()
    );
    engine.recover(id).unwrap();
    assert_eq!(memory.bytes(address, 8), 0x99_u64.to_le_bytes());
    engine.clear_globals().unwrap();
}
#[test]
fn global_cleanup_failure_is_queryable_and_target_exit_needs_no_remote_free() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "globalalloc(g,8)");
    engine.disable(id, None, &Cancellation::default()).unwrap();
    memory.state.lock().unwrap().release_fail = true;
    assert!(engine.clear_globals().is_err());
    assert!(engine.globals().unwrap()[0].error.is_some());
    assert!(
        engine
            .check("globalalloc(g,8)", &Cancellation::default())
            .is_err()
    );
    memory.alive.store(false, Ordering::Relaxed);
    engine.clear_globals().unwrap();
    assert!(engine.globals().unwrap().is_empty());
}

#[test]
fn global_limit_check_isolation_and_disable_creation_rules() {
    let memory = Memory::new(8);
    let mut first = engine(&memory);
    let id = enable(&mut first, "globalalloc(g,16777216)");
    first.disable(id, None, &Cancellation::default()).unwrap();
    let address = first.globals().unwrap()[0].allocation.address;
    first
        .check(
            "globalalloc(G,16777216,FFFFFFFFFFFF)\ng:\ndb 55",
            &Cancellation::default(),
        )
        .unwrap();
    assert_eq!(memory.bytes(address, 1), [0]);
    assert!(
        first
            .check("globalalloc(other,1)", &Cancellation::default())
            .unwrap_err()
            .message
            .contains("16 MiB")
    );
    first.clear_globals().unwrap();
    let id = enable(&mut first, "globalalloc(g,8)");
    assert!(
        first
            .check_disable(id, "globalalloc(missing,8)", &Cancellation::default())
            .is_err()
    );
    let second = engine(&memory);
    assert!(second.globals().unwrap().is_empty());
    assert!(second.source(id).is_err());
    first.disable(id, None, &Cancellation::default()).unwrap();
    first.clear_globals().unwrap();
}

#[test]
fn failed_global_rollback_preserves_later_target_changes() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    let id = enable(&mut engine, "globalalloc(g,8)\ng:\ndq 42");
    let address = engine.globals().unwrap()[0].allocation.address;
    memory.state.lock().unwrap().partial = true;
    assert!(
        engine
            .disable(id, Some("g:\ndq 1234"), &Cancellation::default())
            .is_err()
    );
    memory.write(address, &[0x77; 8]).unwrap();
    assert!(engine.recover(id).is_err());
    assert_eq!(memory.bytes(address, 8), [0x77; 8]);
    assert!(engine.clear_globals().is_err());
    let expected = engine.list()[0].patches[0].expected.clone();
    memory.write(address, &expected).unwrap();
    engine.recover(id).unwrap();
    assert_eq!(memory.bytes(address, 8), 0x42_u64.to_le_bytes());
    engine.clear_globals().unwrap();
}

#[test]
fn invalid_reassembly_and_allocation_bounds_report_source_lines() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    memory.write(0x10000, &[0x06]).unwrap();
    let error = engine
        .check("10100:\nreassemble(10000)", &Cancellation::default())
        .unwrap_err();
    assert_eq!(error.line, 2);
    for script in [
        "alloc(x,8)\nx:\nreassemble(x)",
        "globalalloc(x,8)\nx:\nreassemble(x)",
        "globalalloc(x,8)\nx+7:\ndq 1",
        "FFFFFFFFFFFFFFFE:\nalign(10)",
    ] {
        assert!(
            engine.check(script, &Cancellation::default()).is_err(),
            "{script}"
        );
    }
    assert!(engine.globals().unwrap().is_empty());
}

#[test]
fn disable_and_pool_release_failures_retain_symbol_operations_for_retry() {
    let memory = Memory::new(8);
    let mut engine = engine(&memory);
    assert!(
        engine
            .check_inactive_disable("globalalloc(g,8)", &Cancellation::default())
            .is_err()
    );
    assert!(memory.state.lock().unwrap().allocations.is_empty());
    let id = enable(&mut engine, "globalalloc(g,8)\nalloc(p,8)");
    memory.state.lock().unwrap().release_fail = true;
    assert!(
        engine
            .disable(
                id,
                Some("globalalloc(g,8)\nunregistersymbol(g)\ndealloc(p)"),
                &Cancellation::default()
            )
            .is_err()
    );
    assert!(!engine.globals().unwrap()[0].registered);
    memory.state.lock().unwrap().release_fail = false;
    engine.recover(id).unwrap();
    assert!(!engine.globals().unwrap()[0].registered);
    memory.state.lock().unwrap().release_fail = true;
    assert!(engine.clear_globals().is_err());
    memory.state.lock().unwrap().release_fail = false;
    engine.clear_globals().unwrap();
    assert!(engine.globals().unwrap().is_empty());
    assert!(memory.state.lock().unwrap().allocations.is_empty());
}

#[test]
fn global_target_creation_identity_and_symbol_ownership_are_enforced() {
    let memory = Memory::new(8);
    let symbols = Symbols::default();
    symbols.write().unwrap().insert("foreign".into(), 0x10000);
    let mut engine = Engine::new(memory.clone(), symbols.clone());
    assert!(
        engine
            .check("globalalloc(foreign,8)", &Cancellation::default())
            .is_err()
    );
    let id = enable(&mut engine, "globalalloc(g,8)");
    let address = engine.globals().unwrap()[0].allocation.address;
    engine.disable(id, None, &Cancellation::default()).unwrap();
    memory.state.lock().unwrap().creation_offset = 1;
    assert!(engine.clear_globals().is_err());
    assert!(
        engine
            .check("globalalloc(g,8)", &Cancellation::default())
            .is_err()
    );
    memory.state.lock().unwrap().creation_offset = 0;
    symbols.write().unwrap().insert("g".into(), 0x10000);
    assert!(engine.clear_globals().is_err());
    assert_eq!(symbols.read().unwrap()["g"], 0x10000);
    symbols.write().unwrap().insert("g".into(), address);
    engine.clear_globals().unwrap();
    assert_eq!(symbols.read().unwrap()["foreign"], 0x10000);
}
