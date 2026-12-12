//! Pure mock-memory AA integration tests. Generated code is never executed locally.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
struct Mock {
    bytes: Mutex<Vec<u8>>,
    protection: Mutex<PageProtection>,
    alive: AtomicBool,
    created: std::sync::atomic::AtomicU64,
    allocations: Mutex<std::collections::BTreeSet<u64>>,
}
impl MemoryAccess for Mock {
    fn pid(&self) -> u32 {
        77
    }
    fn creation_time(&self) -> Result<u64> {
        Ok(self.created.load(Ordering::Relaxed))
    }
    fn pointer_width(&self) -> usize {
        8
    }
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }
    fn regions(&self) -> Result<Vec<MemoryRegion>> {
        Ok(Vec::new())
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>> {
        Ok(Vec::new())
    }
    fn read_into(&self, address: u64, buffer: &mut [u8]) -> Result<usize> {
        let offset = address
            .checked_sub(0x10000)
            .ok_or_else(|| invalid("mock address"))? as usize;
        let bytes = self.bytes.lock().unwrap();
        let data = bytes
            .get(offset..offset + buffer.len())
            .ok_or_else(|| invalid("mock read range"))?;
        buffer.copy_from_slice(data);
        Ok(buffer.len())
    }
    fn write(&self, address: u64, buffer: &[u8]) -> Result<usize> {
        let offset = address
            .checked_sub(0x10000)
            .ok_or_else(|| invalid("mock address"))? as usize;
        self.bytes
            .lock()
            .unwrap()
            .get_mut(offset..offset + buffer.len())
            .ok_or_else(|| invalid("mock write range"))?
            .copy_from_slice(buffer);
        Ok(buffer.len())
    }
    fn allocate(&self, size: usize, _: Option<u64>, _: PageProtection) -> Result<u64> {
        let mut bytes = self.bytes.lock().unwrap();
        let start = bytes.len();
        bytes.resize(start + size.div_ceil(4096) * 4096, 0);
        let address = 0x10000 + start as u64;
        self.allocations.lock().unwrap().insert(address);
        Ok(address)
    }
    fn release(&self, address: u64) -> Result<()> {
        assert!(self.allocations.lock().unwrap().remove(&address));
        Ok(())
    }
    fn protection(&self, address: u64) -> Result<ProtectionRegion> {
        Ok(ProtectionRegion {
            base: address & !4095,
            size: 4096,
            protection: *self.protection.lock().unwrap(),
        })
    }
    fn protect(&self, _: u64, _: usize, p: PageProtection) -> Result<()> {
        *self.protection.lock().unwrap() = p;
        Ok(())
    }
    fn flush_instructions(&self, _: u64, _: usize) -> Result<()> {
        Ok(())
    }
}
fn runtime() -> (LuaRuntime, Arc<Mock>) {
    let memory = Arc::new(Mock {
        bytes: Mutex::new(vec![0x90; 4096]),
        protection: Mutex::new(PageProtection(0x20)),
        alive: AtomicBool::new(true),
        created: std::sync::atomic::AtomicU64::new(100),
        allocations: Mutex::default(),
    });
    (
        LuaRuntime::new(ScriptContext::new(memory.clone())).unwrap(),
        memory,
    )
}
fn table(runtime: &LuaRuntime, script: &str) {
    let mut ct = CheatTable::default();
    let id = ct.add("script", ValueType::U8, "10000", None).unwrap();
    assert_eq!(id, 1);
    ct.set(id, "script", script).unwrap();
    *runtime.context.table.lock().unwrap() = ct;
}

#[test]
fn inactive_architecture_has_no_lua_or_dependency_side_effects() {
    let (mut r, memory) = runtime();
    r.execute(
        r#"
        local script = [=[
[32-BIT]
include(must_not_exist)
{$lua}
error('inactive architecture')
{$asm}
[/32-BIT]
[64-BIT]
{$lua}
architecture_visits = (architecture_visits or 0) + 1
{$asm}
10000:
db 64
[/64-BIT]
]=]
        assert(autoAssembleCheck(script))
        assert(architecture_visits == 1)
        local ok, info = autoAssemble(script)
        assert(ok, info)
        assert(architecture_visits == 2 and readByte(0x10000) == 0x64)
        assert(autoAssemble(script, false, info))
    "#,
        "architecture branches",
    )
    .unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
}

#[test]
fn library_checks_inline_order_ct_and_failures_share_the_executor() {
    struct Backend {
        calls: Mutex<Vec<ce_aa::ExecutionInfo>>,
        symbols: Symbols,
    }
    impl ce_aa::AaExecutor for Backend {
        fn start(&self, request: &ce_aa::ExecutionInfo) -> Result<ce_aa::ExecutionProgress> {
            assert_eq!(
                self.symbols.read().unwrap().get("before_library"),
                Some(&17)
            );
            assert_eq!(
                request.path.as_ref().unwrap().file_name().unwrap(),
                "fixture.dll"
            );
            let mut calls = self.calls.lock().unwrap();
            let reused = !calls.is_empty();
            calls.push(request.clone());
            Ok(ce_aa::ExecutionProgress::Completed {
                exit_code: Some(0x8000_0000),
                library: Some(ce_aa::LibraryInfo {
                    target: request.target,
                    path: request.path.clone().unwrap(),
                    base: 0x1_8000_0000,
                    reused,
                }),
            })
        }
        fn poll(&self, _: u64, _: ProcessIdentity) -> Result<ce_aa::ExecutionProgress> {
            unreachable!()
        }
        fn exports(&self, _: ProcessIdentity) -> Result<Vec<ce_aa::ExportSymbol>> {
            Ok(vec![ce_aa::ExportSymbol {
                module: "fixture.dll".into(),
                name: "Sample".into(),
                address: 0x10040,
            }])
        }
        fn forget_exited(&self, _: ProcessIdentity) {}
    }
    let (_, memory) = runtime();
    let context = ScriptContext::new(memory.clone());
    let backend = Arc::new(Backend {
        calls: Mutex::default(),
        symbols: context.symbols.clone(),
    });
    let mut r = LuaRuntime::with_aa_executor(context, backend.clone()).unwrap();
    let script = r#"[ENABLE]
[32-BIT]
loadlibrary(missing)
luacall(error('inactive'))
[/32-BIT]
define(fixture,never_expand_this_filename)
luacall(registerSymbol('before_library',17))
loadlibrary(fixture)
luacall(assert(cer.aaLibraries()[1].base == 0x180000000); checked = syntaxcheck)
10000:
dq "fixture.dll".Sample
[DISABLE]
loadlibrary(fixture)
"#;
    r.lua.globals().set("script", script).unwrap();
    r.execute("syntaxcheck='saved'; assert(autoAssembleCheck(script)); assert(checked==true and syntaxcheck=='saved'); assert(#cer.aaExecutions()==1); assert(cer.aaWait(cer.aaExecutions()[1].id).state=='completed')", "library check").unwrap();
    assert_eq!(&memory.bytes.lock().unwrap()[..8], &[0x90; 8]);
    table(&r, script);
    r.execute("local record=getAddressList().getMemoryRecordByID(1); record.Active=true; assert(readQword(0x10000)==0x10040 and not checked); record.Active=false; assert(#cer.aaLibraries()==1)", "library CT").unwrap();
    assert_eq!(&memory.bytes.lock().unwrap()[..8], &[0x90; 8]);
    assert_eq!(backend.calls.lock().unwrap().len(), 3);
    assert!(r.aa_enable("loadlibrary(fixture)\ninvalid_opcode").is_err());
    assert_eq!(r.aa_libraries().unwrap().len(), 1);
    assert_eq!(r.aa_executions().unwrap().len(), 4);
    assert!(r.aa_list().unwrap().is_empty());
    assert_eq!(
        r.lua.globals().get::<String>("syntaxcheck").unwrap(),
        "saved"
    );
}

#[test]
fn structure_layout_is_shared_by_lua_checks_and_ct_records() {
    let (mut r, _) = runtime();
    let script = "[ENABLE]\nstruct Item\nCount: dd ?\nPointer: dq ?\nendstruct\nalloc(layout_data,Item_size)\nregistersymbol(layout_data)\nlayout_data:\ndd Item_size\ndq Item.Pointer\n[DISABLE]\nunregistersymbol(layout_data)\ndealloc(layout_data)";
    r.lua.globals().set("layout_script", script).unwrap();
    r.execute("assert(autoAssembleCheck(layout_script)); local ok, info = autoAssemble(layout_script); assert(ok, info); assert(readInteger(getAddress('layout_data')) == 12); assert(autoAssemble(layout_script, false, info))", "structure Lua").unwrap();
    table(&r, script);
    r.execute("local record = getAddressList().getMemoryRecordByID(1); record.Active = true; assert(readInteger(getAddress('layout_data')) == 12); record.Active = false", "structure CT").unwrap();
    assert!(r.aa_list().unwrap().is_empty());
}
#[test]
fn inline_lua_runs_after_blocks_in_source_order_and_restores_check_mode() {
    let (mut r, memory) = runtime();
    let source = r#"[ENABLE]
{AA comment} luacall(order = order .. 'A'; inline_check = syntaxcheck; local t = {x=';{}//)'}; assert(t.x == ';{}//)'))
{$lua}
order = (order or '') .. 'B'
return "luacall(order = order .. 'C'; return 'ignored assembly')"
{$asm}
luacall(order = order .. 'D'; assert(9 // 2 == 4); assert([=[)]=] == ')'); --[[ ) ]] )
10000:
db 01
[DISABLE]
luacall(stopped = (stopped or 0) + 1)
"#;
    r.lua.globals().set("script", source).unwrap();
    r.execute("syntaxcheck='saved'; assert(autoAssembleCheck(script)); assert(order=='BACD' and inline_check==true and syntaxcheck=='saved')", "check inline order").unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
    r.execute("order=''; local ok; ok, handle = autoAssemble(script); assert(ok, handle); assert(order=='BACD' and inline_check==false and syntaxcheck=='saved'); assert(autoAssemble(script, false, handle)); assert(stopped==1)", "enable inline order").unwrap();
    table(&r, source);
    r.execute("local record=getAddressList().getMemoryRecordByID(1); record.Active=true; record.Active=false; assert(stopped==2)", "inline CT").unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
}

#[test]
fn binary_dependencies_are_snapshotted_before_lua_and_survive_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("enable.bin"), [1, 2, 3]).unwrap();
    std::fs::write(dir.path().join("disable.bin"), [7, 8, 9]).unwrap();
    let (mut r, memory) = runtime();
    let source = "[ENABLE]\nluacall(binary_visits=(binary_visits or 0)+1)\nloadbinary(10000,enable.bin)\n[DISABLE]\nloadbinary(10000,disable.bin)";
    r.aa_check_with_origin(source, SourceOrigin::file(dir.path().join("test.cea")))
        .unwrap();
    assert_eq!(&memory.bytes.lock().unwrap()[..3], &[0x90; 3]);
    table(&r, source);
    let path = dir.path().join("test.ct");
    r.context.table.lock().unwrap().save(&path).unwrap();
    *r.context.table.lock().unwrap() = CheatTable::load(&path).unwrap();
    r.execute(
        "record=getAddressList().getMemoryRecordByID(1); record.Active=true",
        "binary CT enable",
    )
    .unwrap();
    assert_eq!(&memory.bytes.lock().unwrap()[..3], &[1, 2, 3]);
    std::fs::remove_file(dir.path().join("enable.bin")).unwrap();
    std::fs::write(dir.path().join("disable.bin"), [0]).unwrap();
    std::fs::remove_file(dir.path().join("disable.bin")).unwrap();
    r.execute(
        "record.Active=false; assert(binary_visits==2)",
        "binary CT disable snapshot",
    )
    .unwrap();
    assert_eq!(&memory.bytes.lock().unwrap()[..3], &[7, 8, 9]);
    let error = r
        .aa_check_with_origin(source, SourceOrigin::file(dir.path().join("test.cea")))
        .unwrap_err()
        .to_string();
    assert!(error.contains("enable.bin"), "{error}");
    assert_eq!(r.lua.globals().get::<u32>("binary_visits").unwrap(), 2);
    let error = r
        .aa_check("{$lua}\nreturn 'loadbinary(10000,dynamic.bin)'\n{$asm}")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("AA 2:") && error.contains("static dependency snapshot"),
        "{error}"
    );
}

#[test]
fn inline_lua_errors_keep_file_and_generated_block_locations() {
    let (mut r, memory) = runtime();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("part.cea"),
        "\nluacall(error('inline failure'))",
    )
    .unwrap();
    r.execute("syntaxcheck='saved'", "saved mode").unwrap();
    let error = r
        .aa_check_with_origin(
            "include(part)",
            SourceOrigin::table(dir.path().join("table.ct"), 7),
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("part.cea:2:") && error.contains("included from") && error.contains("CT 7"),
        "{error}"
    );
    assert_eq!(
        r.lua.globals().get::<String>("syntaxcheck").unwrap(),
        "saved"
    );
    let error = r
        .aa_check("{$lua}\nreturn \"luacall(error('generated failure'))\"\n{$asm}")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("AA 2:") && error.contains("generated failure"),
        "{error}"
    );
    r.execute(r#"
        assert(not autoAssembleCheck('luacall(error("failure"))'))
        assert(syntaxcheck == 'saved')
        local nested = [=[luacall(assert(autoAssembleCheck("10000:\ndb 01")); assert(syntaxcheck==true))]=]
        assert(autoAssembleCheck(nested))
        assert(syntaxcheck == 'saved')
    "#, "inline nested checks").unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
    assert!(r.aa_list().unwrap().is_empty());
}

#[test]
fn mixed_blocks_return_assembly_and_restore_syntaxcheck_after_errors() {
    let (mut r, memory) = runtime();
    r.execute(
        r#"
      syntaxcheck = 'previous'
      local script = [[
[ENABLE]
{$lua}
visits = (visits or 0) + 1
if syntaxcheck then return '10000:\ndb 01' end
return '10000:\ndb 02'
{$asm}
[DISABLE]
10000:
db 90
]]
      assert(autoAssembleCheck(script, true, false))
      assert(visits == 1 and syntaxcheck == 'previous' and readByte(0x10000) == 0x90)
      local ok, info = autoAssemble(script, false)
      assert(ok, info)
      assert(visits == 2 and readByte(0x10000) == 2)
      assert(autoAssemble(script, false, info))
      assert(autoAssemble(script, false, info))
      assert(not autoAssembleCheck('{$lua}\nerror("failure")', true, false))
      assert(syntaxcheck == 'previous')
      assert(not autoAssemble(script, true))
    "#,
        "mock mixed AA",
    )
    .unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
    assert!(r.aa_list().unwrap().is_empty());
}
#[test]
fn ct_import_does_not_execute_and_activation_is_idempotent() {
    let (mut r, memory) = runtime();
    table(
        &r,
        "[ENABLE]\n{$lua}\nvisits=(visits or 0)+1\n{$asm}\n10000:\ndb 01\n[DISABLE]\n10000:\ndb 90",
    );
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
    r.execute("local x=getAddressList().getMemoryRecordByID(1); assert(not x.Active); x.Active=true; x.Active=true; assert(visits==1 and x.Active); x.Active=false; x.Active=false", "CT").unwrap();
    assert!(r.aa_list().unwrap().is_empty());
}
#[test]
fn editing_and_deleting_scripts_runs_saved_disable() {
    let (mut r, memory) = runtime();
    table(
        &r,
        "[ENABLE]\n10000:\ndb 01\n[DISABLE]\n{$lua}\ndisabled=(disabled or 0)+1\n{$asm}\n10000:\ndb 90",
    );
    r.execute("local x=getAddressList().getMemoryRecordByID(1); x.Active=true; x.Script='10000:\\ndb 02'; assert(disabled==1 and not x.Active); x.Active=true; x.destroy(); assert(getAddressList().Count==0)", "edit").unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
}
#[test]
fn converting_frozen_records_to_scripts_stops_numeric_freezes() {
    for via_lua_property in [false, true] {
        let (mut r, memory) = runtime();
        let id = r
            .context
            .table
            .lock()
            .unwrap()
            .add("value", ValueType::U8, "10000", None)
            .unwrap();
        assert_eq!(id, 1);
        r.execute(
            "record=getAddressList().getMemoryRecordByID(1); record.Active=true; assert(record.Active)",
            "freeze numeric record",
        )
        .unwrap();
        assert!(r.context.freezes.active(id));
        if via_lua_property {
            r.execute("record.Script='10000:\\ndb 01'", "convert through Lua")
                .unwrap();
        } else {
            r.set_record_field(id, "script", "10000:\ndb 01").unwrap();
        }
        assert!(r.context.freezes.statuses().is_empty());
        assert!(r.aa_list().unwrap().is_empty());
        r.execute(
            "assert(not record.Active); record.Active=false; record.Active=true; assert(record.Active and readByte(0x10000)==1); record.Active=false; assert(not record.Active and readByte(0x10000)==0x90)",
            "activate converted script",
        )
        .unwrap();
        assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
        assert!(r.context.freezes.statuses().is_empty());
        assert!(r.aa_list().unwrap().is_empty());
    }
}
#[test]
fn cleanup_uses_independent_token_and_reverse_activation_order() {
    let (mut r, memory) = runtime();
    for (address, name) in [(0x10000, "a"), (0x10001, "b")] {
        r.aa_enable(&format!("[ENABLE]\n{address:X}:\ndb 01\n[DISABLE]\n{{$lua}}\norder=(order or '')..'{name}'\n{{$asm}}\n{address:X}:\ndb 90")).unwrap();
    }
    r.context.cancel.cancel();
    r.cleanup().unwrap();
    assert!(r.context.cancel.is_cancelled());
    assert_eq!(r.lua.globals().get::<String>("order").unwrap(), "ba");
    assert_eq!(&memory.bytes.lock().unwrap()[..2], &[0x90, 0x90]);
}
#[test]
fn cleanup_conflict_preserves_session_and_original_table() {
    let (mut r, memory) = runtime();
    table(&r, "10000:\ndb 01");
    r.execute(
        "getAddressList().getMemoryRecordByID(1).Active=true",
        "enable",
    )
    .unwrap();
    memory.write(0x10000, &[3]).unwrap();
    assert!(r.remove_record(1).is_err());
    assert!(r.context.table.lock().unwrap().record(1).is_ok());
    assert_eq!(r.aa_list().unwrap().len(), 1);
    memory.write(0x10000, &[1]).unwrap();
    r.remove_record(1).unwrap();
    assert!(r.aa_list().unwrap().is_empty());
}
#[test]
fn mixed_diagnostics_reference_original_assembly_line() {
    let (mut r, _) = runtime();
    let error = r
        .aa_check("[ENABLE]\n{$lua}\nreturn nil\n{$asm}\n10000:\ninvalid_opcode eax")
        .unwrap_err();
    assert!(error.to_string().contains("AA 6:"), "{error}");
}

#[test]
fn include_snapshots_survive_edits_deletion_and_ct_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("table.ct");
    std::fs::create_dir(dir.path().join("parts with spaces")).unwrap();
    let fragment = dir.path().join("parts with spaces/restore.cea");
    std::fs::write(&fragment, "10000:\ndb 77").unwrap();
    let (mut r, memory) = runtime();
    table(
        &r,
        "globalalloc(shared,8)\n[ENABLE]\nshared:\ndq 42\n10000:\ndb 1\n[DISABLE]\ninclude(\"parts with spaces/restore\")",
    );
    r.context.table.lock().unwrap().save(&path).unwrap();
    *r.context.table.lock().unwrap() = CheatTable::load(&path).unwrap();
    r.execute(
        "record=getAddressList().getMemoryRecordByID(1); record.Active=true",
        "activate CT",
    )
    .unwrap();
    let global = r.aa_globals().unwrap()[0].allocation.address;
    let elsewhere = tempfile::tempdir().unwrap();
    r.context
        .table
        .lock()
        .unwrap()
        .save(elsewhere.path().join("copy.ct"))
        .unwrap();
    assert_eq!(
        r.context.table.lock().unwrap().source_path().unwrap(),
        std::fs::canonicalize(&path).unwrap()
    );
    std::fs::write(&fragment, "invalid_opcode").unwrap();
    std::fs::remove_file(&fragment).unwrap();
    r.execute("record.Active=false", "disable saved CT")
        .unwrap();
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x77);
    assert_eq!(r.aa_globals().unwrap()[0].allocation.address, global);
    assert!(r.aa_list().unwrap().is_empty());
    r.cleanup().unwrap();
    assert!(memory.allocations.lock().unwrap().is_empty());
}

#[test]
fn lua_autoassemble_uses_static_includes_and_shared_pool() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.cea");
    std::fs::write(&path, "globalalloc(shared,8)\nshared:\ndq 42").unwrap();
    let (mut r, memory) = runtime();
    r.lua
        .globals()
        .set(
            "script",
            format!(
                "[ENABLE]\ninclude(\"{}\")\n[DISABLE]\nshared:\ndq 99\nunregistersymbol(shared)",
                path.display()
            ),
        )
        .unwrap();
    r.execute("syntaxcheck='saved'; assert(autoAssembleCheck(script)); assert(syntaxcheck=='saved'); local ok; ok,handle=autoAssemble(script); assert(ok,handle); address=getAddress('shared')", "Lua include").unwrap();
    assert_eq!(r.aa_globals().unwrap().len(), 1);
    std::fs::remove_file(path).unwrap();
    r.execute(
        "assert(autoAssemble(script,false,handle)); assert(readQword(address)==0x99)",
        "Lua disable",
    )
    .unwrap();
    assert!(!r.aa_globals().unwrap()[0].registered);
    let id = r
        .aa_enable("globalalloc(SHARED,8)\nregistersymbol(shared)")
        .unwrap();
    r.aa_disable(id.id).unwrap();
    r.aa_clear_globals().unwrap();
    assert!(memory.allocations.lock().unwrap().is_empty());
}

#[test]
fn source_diagnostics_and_dynamic_include_rejection_precede_writes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("nested.cea"), "10000:\ninvalid_opcode").unwrap();
    let (mut r, memory) = runtime();
    let error = r
        .aa_check_with_origin(
            "include(nested)",
            SourceOrigin::table(dir.path().join("test.ct"), 17),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("nested.cea:2:"), "{error}");
    assert!(
        error.contains("CT 17") && error.contains("included from"),
        "{error}"
    );
    let error = r
        .aa_enable("{$lua}\nside_effect=true\nreturn 'include(missing)'\n{$asm}")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("AA 2:") && error.contains("include"),
        "{error}"
    );
    assert!(r.lua.globals().get::<bool>("side_effect").unwrap());
    assert_eq!(memory.bytes.lock().unwrap()[0], 0x90);
    assert!(r.aa_list().unwrap().is_empty());
    // A pseudo-section inside Lua text must not make disable execute the enable block again.
    let id = r
        .aa_enable(
            "{$lua}\nlocal text = [[\n[DISABLE]\n]]\nvisits=(visits or 0)+1\nreturn nil\n{$asm}",
        )
        .unwrap();
    r.aa_disable(id.id).unwrap();
    assert_eq!(r.lua.globals().get::<u32>("visits").unwrap(), 1);
}

struct WorkerExecutor {
    memory: Arc<Mock>,
    requests: Mutex<Vec<ce_aa::ExecutionInfo>>,
    done: AtomicBool,
    require_two: bool,
    premature_wait: AtomicBool,
}
impl ce_aa::AaExecutor for WorkerExecutor {
    fn start(&self, request: &ce_aa::ExecutionInfo) -> Result<ce_aa::ExecutionProgress> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(ce_aa::ExecutionProgress::Running)
    }
    fn poll(&self, _: u64, _: ProcessIdentity) -> Result<ce_aa::ExecutionProgress> {
        if self.done.load(Ordering::Relaxed) {
            return Ok(ce_aa::ExecutionProgress::Completed {
                exit_code: Some(0),
                library: None,
            });
        }
        let requests = self.requests.lock().unwrap();
        let flags: Vec<_> = requests
            .iter()
            .map(|r| {
                let mut flag = [0];
                read_exact(&*self.memory, r.entry.unwrap() - 1, &mut flag).unwrap();
                flag[0] == 1
            })
            .collect();
        if self.require_two
            && flags.len() == 2
            && flags.iter().any(|b| *b)
            && !flags.iter().all(|b| *b)
        {
            self.premature_wait.store(true, Ordering::Relaxed);
        }
        Ok(
            if (!self.require_two || flags.len() == 2) && flags.iter().all(|b| *b) {
                ce_aa::ExecutionProgress::Completed {
                    exit_code: Some(0),
                    library: None,
                }
            } else {
                ce_aa::ExecutionProgress::Running
            },
        )
    }
    fn exports(&self, _: ProcessIdentity) -> Result<Vec<ce_aa::ExportSymbol>> {
        Ok(Vec::new())
    }
    fn forget_exited(&self, _: ProcessIdentity) {}
}
fn worker_runtime(require_two: bool) -> (LuaRuntime, Arc<WorkerExecutor>) {
    let (_, memory) = runtime();
    let backend = Arc::new(WorkerExecutor {
        memory: memory.clone(),
        requests: Mutex::default(),
        done: AtomicBool::new(false),
        require_two,
        premature_wait: AtomicBool::new(false),
    });
    (
        LuaRuntime::with_aa_executor(ScriptContext::new(memory), backend.clone()).unwrap(),
        backend,
    )
}
fn worker_script(name: &str) -> String {
    format!(
        "[ENABLE]\nalloc(worker_{name},64)\nlabel(stop_{name})\nlabel(entry_{name})\nregistersymbol(stop_{name})\nworker_{name}:\nstop_{name}:\ndb 0\nentry_{name}:\nret\ncreatethread(entry_{name})\n[DISABLE]\nluacall(stops=(stops or '')..'{name}')\nstop_{name}:\ndb 01\nunregistersymbol(stop_{name})\ndealloc(worker_{name})"
    )
}
#[test]
fn session_cleanup_stops_every_worker_before_waiting_or_freeing_resources() {
    let (mut r, backend) = worker_runtime(true);
    r.aa_enable(&worker_script("a")).unwrap();
    table(&r, &worker_script("b"));
    r.execute(
        "getAddressList().getMemoryRecordByID(1).Active=true",
        "worker CT",
    )
    .unwrap();
    r.context.cancel.cancel();
    r.cleanup().unwrap();
    assert_eq!(r.lua.globals().get::<String>("stops").unwrap(), "ba");
    assert!(!backend.premature_wait.load(Ordering::Relaxed));
    assert_eq!(backend.requests.lock().unwrap().len(), 2);
    assert!(backend.memory.allocations.lock().unwrap().is_empty());
    assert!(r.aa_list().unwrap().is_empty());
    assert!(r.context.active_scripts.lock().unwrap().is_empty());
}
#[test]
fn disable_lua_failure_is_recorded_before_execution_and_retry_never_replays_it() {
    let (mut r, backend) = worker_runtime(false);
    let source = worker_script("a").replace(
        "luacall(stops=(stops or '')..'a')",
        "luacall(stops=(stops or '')..'a'; error('stop failed'))",
    );
    let handle = r.aa_enable(&source).unwrap();
    assert!(r.aa_disable(handle.id).is_err());
    assert_eq!(r.lua.globals().get::<String>("stops").unwrap(), "a");
    assert!(!backend.memory.allocations.lock().unwrap().is_empty());
    backend.done.store(true, Ordering::Relaxed);
    r.aa_disable(handle.id).unwrap();
    assert_eq!(r.lua.globals().get::<String>("stops").unwrap(), "a");
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
    assert!(backend.memory.allocations.lock().unwrap().is_empty());
}

#[test]
fn lua_and_ct_wait_barriers_share_check_and_recovery_semantics() {
    let (mut r, backend) = worker_runtime(false);
    let source = worker_script("a").replace(
        "createthread(entry_a)",
        "createthreadandwait(entry_a,1)\n10000:\ndb 44",
    );
    r.aa_check(&source).unwrap();
    assert!(backend.requests.lock().unwrap().is_empty());
    table(&r, &source);
    assert!(
        r.execute(
            "getAddressList().getMemoryRecordByID(1).Active=true",
            "timed CT"
        )
        .is_err()
    );
    assert_eq!(backend.memory.bytes.lock().unwrap()[0], 0x90);
    assert_eq!(r.aa_list().unwrap().len(), 1);
    assert_eq!(
        r.aa_executions().unwrap()[0].state,
        ce_aa::ExecutionState::TimedOut
    );
    r.execute(
        "getAddressList().getMemoryRecordByID(1).Active=false",
        "stop timed CT",
    )
    .unwrap();
    assert_eq!(backend.requests.lock().unwrap().len(), 1);
    assert_eq!(r.lua.globals().get::<String>("stops").unwrap(), "a");
    backend.done.store(true, Ordering::Relaxed);
    r.lua
        .globals()
        .set("barrier_source", source.replace(",1)", ",0)"))
        .unwrap();
    r.execute("local ok,h=autoAssemble(barrier_source); assert(ok,h); assert(readByte(0x10000)==0x44); assert(cer.aaExecutions()[2].kind=='create_thread_and_wait'); assert(autoAssemble('',false,h))", "Lua barrier").unwrap();
    assert_eq!(backend.requests.lock().unwrap().len(), 2);
    assert!(backend.memory.allocations.lock().unwrap().is_empty());
}

#[test]
fn generated_assembly_comments_and_inactive_blocks_cannot_start_inline_side_effects() {
    let (mut r, backend) = worker_runtime(false);
    let source = r#"{$lua}
return [=[
{
luacall(error('commented inline code'))
loadlibrary(missing-commented-library)
}
[32-BIT]
luacall(error('inactive generated inline code'))
loadlibrary(missing-inactive-library)
[/32-BIT]
{leading comment} luacall(generated_inline_ok=true)
]=]
{$asm}"#;
    r.aa_check(source).unwrap();
    assert!(r.lua.globals().get::<bool>("generated_inline_ok").unwrap());
    assert!(backend.requests.lock().unwrap().is_empty());
    assert!(r.aa_executions().unwrap().is_empty());
}

#[test]
fn changed_target_identity_refuses_stop_lua_before_any_side_effects() {
    let (mut r, backend) = worker_runtime(false);
    let handle = r.aa_enable(&worker_script("a")).unwrap();
    backend.memory.created.store(101, Ordering::Relaxed);
    assert!(
        r.aa_disable(handle.id)
            .unwrap_err()
            .to_string()
            .contains("identity changed")
    );
    assert!(
        r.lua
            .globals()
            .get::<Option<String>>("stops")
            .unwrap()
            .is_none()
    );
    backend.memory.created.store(100, Ordering::Relaxed);
    r.aa_disable(handle.id).unwrap();
    assert_eq!(r.lua.globals().get::<String>("stops").unwrap(), "a");
}
