use crate::*;
use ce_core::Cancellation;
use std::{path::Path, sync::Arc};

fn prepared(source: &str, directory: &Path, width: usize) -> PreparedScript {
    let doc = SourceDocument::load_for_target(
        source,
        SourceOrigin::file(directory.join("script.cea")),
        directory,
        width,
    )
    .unwrap();
    PreparedScript {
        text: doc.text.clone(),
        locations: Vec::new(),
        binaries: (1..=doc.text.lines().count())
            .filter_map(|line| doc.binary(line).map(|bytes| (line, bytes)))
            .collect(),
    }
}

#[test]
fn binary_assets_keep_the_cursor_and_use_the_patch_journal_in_both_architectures() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("asset.bin"), [0, 255, 42, 13]).unwrap();
    for width in [4, 8] {
        let memory = tests::Memory::new(width);
        let mut engine = tests::engine(&memory);
        let source = prepared(
            "define(asset,missing)\n10000:\ndb 11\nloadbinary(10010,asset.bin)\ndb 22",
            dir.path(),
            width,
        );
        engine
            .check_prepared(&source, &Cancellation::default())
            .unwrap();
        assert_eq!(memory.bytes(0x10000, 2), [0x90; 2]);
        assert_eq!(memory.state.lock().unwrap().writes, 0);
        let handle = engine
            .enable_prepared(&source.text, &source, &Cancellation::default())
            .unwrap();
        assert_eq!(memory.bytes(0x10000, 2), [0x11, 0x22]);
        assert_eq!(memory.bytes(0x10010, 4), [0, 255, 42, 13]);
        engine
            .disable(handle, None, &Cancellation::default())
            .unwrap();
        assert_eq!(memory.bytes(0x10000, 2), [0x90; 2]);
        assert_eq!(memory.bytes(0x10010, 4), [0x90; 4]);
    }
}

#[test]
fn binary_preflight_overlap_and_partial_write_failures_preserve_original_bytes() {
    let memory = tests::Memory::new(8);
    let mut engine = tests::engine(&memory);
    let mut script = PreparedScript::plain("loadbinary(10000,literal)\n10001:\ndb 42");
    script.binaries.insert(1, Arc::from([1, 2, 3, 4]));
    assert!(
        engine
            .check_prepared(&script, &Cancellation::default())
            .unwrap_err()
            .message
            .contains("overlapping")
    );
    assert_eq!(memory.state.lock().unwrap().writes, 0);
    script.text = "loadbinary(10000,literal)".into();
    memory.state.lock().unwrap().partial = true;
    assert!(
        engine
            .enable_prepared(&script.text, &script, &Cancellation::default())
            .is_err()
    );
    assert_eq!(memory.bytes(0x10000, 4), [0x90; 4]);
    assert!(engine.list().is_empty());
    assert!(
        engine
            .check("loadbinary(10000,missing)", &Cancellation::default())
            .unwrap_err()
            .message
            .contains("static dependency snapshot")
    );
}

#[test]
fn binary_snapshots_use_nested_origins_and_enforce_the_combined_limit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("part")).unwrap();
    std::fs::write(
        dir.path().join("part/fragment.cea"),
        "loadbinary(10000,bytes.raw)",
    )
    .unwrap();
    std::fs::write(dir.path().join("part/bytes.raw"), [7, 8]).unwrap();
    let source = prepared(
        "[32-BIT]\nloadbinary(10000,missing)\n[/32-BIT]\n[64-BIT]\ninclude(part/fragment)\n[/64-BIT]",
        dir.path(),
        8,
    );
    assert_eq!(&**source.binaries.values().next().unwrap(), &[7, 8]);
    std::fs::write(dir.path().join("part/bytes.raw"), [9]).unwrap();
    assert_eq!(&**source.binaries.values().next().unwrap(), &[7, 8]);
    let large = std::fs::File::create(dir.path().join("large")).unwrap();
    large.set_len(16 * 1024 * 1024).unwrap();
    let error = SourceDocument::load_for_target(
        "loadbinary(10000,large)\nloadbinary(10000,part/bytes.raw)",
        SourceOrigin::default(),
        dir.path(),
        8,
    )
    .unwrap_err();
    assert!(error.message.contains("snapshots exceed 16 MiB"));
    assert_eq!(error.line, 2);
}
