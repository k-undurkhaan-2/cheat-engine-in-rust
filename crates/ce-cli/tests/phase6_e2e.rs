//! Read-only region metadata acceptance on owned x64/WOW64 targets.
#![cfg(all(windows, target_arch = "x86_64"))]
use ce_core::*;
use ce_native::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(30);
fn host() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_cer-script-host"))
}
struct Fixture {
    child: Child,
    output: BufReader<std::process::ChildStdout>,
    base: u64,
}
impl Fixture {
    fn new(x86: bool) -> Self {
        assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted")
        );
        let exe = if x86 {
            host()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("i686-pc-windows-msvc/debug/cer-test-target.exe")
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_cer-test-target"))
        };
        let mut child = Command::new(exe)
            .arg("--region-fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let info: Value = serde_json::from_str(&line).unwrap();
        Self {
            child,
            output,
            base: info["region_base"].as_u64().unwrap(),
        }
    }
    fn context(&self) -> ScriptContext {
        let ctx = ScriptContext::new(Arc::new(ProcessSession::open(self.child.id()).unwrap()));
        ctx.symbols
            .write()
            .unwrap()
            .insert("fixture_region_start".into(), self.base + 16);
        ctx.symbols
            .write()
            .unwrap()
            .insert("fixture_region_end".into(), self.base + 16384 - 16);
        ctx
    }
    fn send(&mut self, text: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{text}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["ok"], true);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn assert_initial(regions: &[MemoryRegion], base: u64) {
    assert_eq!(regions.len(), 4);
    for (i, region) in regions.iter().enumerate() {
        assert_eq!((region.base, region.size), (base + i as u64 * 4096, 4096));
        let raw = region.win32.unwrap();
        assert_eq!(raw.allocation_base, base);
        assert_eq!(raw.allocation_protect, 4);
        assert_eq!(raw.state, if i == 3 { 0x2000 } else { 0x1000 });
        assert_eq!(raw.valid_fields, if i == 3 { 29 } else { 31 });
        if i != 3 {
            assert_eq!(raw.protect, [4, 2, 1][i]);
        }
    }
}
fn snapshots(x86: bool) {
    let mut fixture = Fixture::new(x86);
    let ctx = fixture.context();
    let temp = tempfile::tempdir().unwrap();
    let addresses = temp.path().join("addresses.jsonl");
    std::fs::write(
        &addresses,
        serde_json::to_vec(&json!({"address":format!("{:X}",fixture.base+32),"value_type":"u8"}))
            .unwrap(),
    )
    .unwrap();
    let mut requests = Vec::new();
    for sampling in [SamplingMode::Fixed, SamplingMode::Rediscover] {
        let mut request = SnapshotRequest::new(
            temp.path().join(format!("{sampling:?}")),
            SnapshotMode::CandidateWindows,
            SnapshotSource::Addresses {
                path: addresses.clone(),
            },
        );
        request.sampling = sampling;
        request.before = Some(16);
        request.after = Some(16384 - 49);
        let report = capture_snapshot(&ctx, &request, None, &SnapshotProgress::default()).unwrap();
        assert!(!report.complete);
        assert_eq!(report.last.region_metadata_complete, Some(true));
        let reader = SnapshotReader::open(&request.output).unwrap();
        reader.verify().unwrap();
        assert_initial(
            &reader
                .frame(0)
                .unwrap()
                .regions
                .iter()
                .map(Into::into)
                .collect::<Vec<MemoryRegion>>(),
            fixture.base,
        );
        assert_eq!(report.last.readable_bytes, 8192 - 16);
        request.append = true;
        requests.push(request);
    }
    for (index, command) in ["region-protect", "region-decommit", "region-release"]
        .into_iter()
        .enumerate()
    {
        fixture.send(command);
        for request in &requests {
            capture_snapshot(&ctx, request, None, &SnapshotProgress::default()).unwrap();
            let reader = SnapshotReader::open(&request.output).unwrap();
            reader.verify().unwrap();
            let observed = reader
                .window_regions(index as u64 + 1, fixture.base + 16, 16384 - 32)
                .unwrap();
            assert_eq!(observed.region_metadata_complete, Some(true));
            let raw = observed.regions[0].win32.unwrap();
            match index {
                0 => {
                    assert_eq!(raw.protect, 2);
                    assert_eq!(observed.regions[0].size, 8192);
                }
                1 => {
                    assert_eq!(raw.state, 0x2000);
                    assert_eq!(raw.valid_fields, 29);
                }
                _ => {
                    assert_eq!(raw.state, 0x10000);
                    assert_eq!(raw.valid_fields, 1);
                    assert!(observed.regions[0].base <= fixture.base);
                }
            }
        }
    }
}
fn native(x86: bool) {
    let fixture = Fixture::new(x86);
    let dll = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/phase4/dlls/regions.dll");
    let modes = if x86 {
        vec![DllMode::Inproc, DllMode::Isolated]
    } else {
        vec![DllMode::Inproc, DllMode::Isolated, DllMode::Injected]
    };
    for mode in modes {
        let registry = DllRegistry::default();
        let context = NativeContext::from_script(fixture.context());
        let module = registry
            .load(host(), &dll, mode, context.clone(), TIMEOUT)
            .unwrap();
        registry
            .invoke(module.id, DllInvocation::Cer, context.clone(), TIMEOUT)
            .unwrap();
        let logs = context.logs.lock().unwrap().clone();
        let observation: RegionQueryResult = logs
            .iter()
            .find_map(|line| serde_json::from_str(line).ok())
            .expect("region JSON log");
        assert!(observation.complete);
        assert!(observation.query.errors.is_empty());
        assert_initial(&observation.regions, fixture.base);
        registry.unload(module.id, TIMEOUT).unwrap();
        registry.shutdown().unwrap();
    }
}
#[test]
#[ignore = "hosted phase 6 acceptance"]
fn x64_snapshot_metadata_refreshes_across_protection_reservation_and_free() {
    snapshots(false);
}
#[test]
#[ignore = "hosted phase 6 acceptance"]
fn wow64_snapshot_metadata_refreshes_across_protection_reservation_and_free() {
    snapshots(true);
}
#[test]
#[ignore = "hosted phase 6 acceptance"]
fn x64_region_api_agrees_in_all_dll_modes() {
    native(false);
}
#[test]
#[ignore = "hosted phase 6 acceptance"]
fn wow64_region_api_agrees_in_controller_and_isolated_modes() {
    native(true);
}
