//! Pure mock-memory AA integration tests. Generated code is never executed locally.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
struct Mock {
    bytes: Mutex<Vec<u8>>,
    protection: Mutex<PageProtection>,
    alive: AtomicBool,
}
impl MemoryAccess for Mock {
    fn pid(&self) -> u32 {
        77
    }
    fn creation_time(&self) -> Result<u64> {
        Ok(100)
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
