use super::*;

#[test]
fn pointer_lua_workflow_exports_and_adds_table_records() {
    let data = Box::new(123456_u32);
    let root = Box::new((&*data as *const u32) as usize);
    let slot = (&*root as *const usize) as u64;
    let target = (&*data as *const u32) as u64;
    let temporary = tempfile::tempdir().unwrap();
    let ctx = ScriptContext::new(Arc::new(ProcessSession::open(std::process::id()).unwrap()));
    let mut lua = LuaRuntime::new(ctx).unwrap();
    lua.lua
        .globals()
        .set("directory", temporary.path().to_string_lossy().to_string())
        .unwrap();
    lua.lua.globals().set("slot", slot).unwrap();
    lua.lua.globals().set("target", target).unwrap();
    lua.execute(r#"
      local map=directory..'/map.cerptrmap'
      local paths=directory..'/paths.cerptr'
      local rescan=directory..'/rescan.cerptr'
      local m=cer.pointer.map({output=map,input={options={start=slot,['end']=slot+8}}})
      assert(m.pointers==1)
      cer.pointer.scan({input={map=map},request={output=paths,target=target,max_depth=1,max_offset=0}})
      local rows=cer.pointer.results({directory=paths})
      assert(rows.report.records==1 and rows.results[1].status=='matched')
      cer.pointer.rescan({previous=paths,input={map=map},request={output=rescan,target=target}})
      assert(cer.pointer.verify({directory=rescan}).verified)
      cer.pointer.export({directory=rescan,output=directory..'/pointers.ct',format='ct',value_type='u32'})
      local ids=cer.pointer.add_to_table({directory=rescan,value_type='u32'}).ids
      local batch=cer.table.batch({operation='read',ids=ids})
      assert(batch.items[1].value=='123456')
      local written=cer.table.batch({operation='write',ids=ids,values={[ids[1]]='765432'},verify=true})
      assert(written.items[1].status=='success' and readInteger(target)==765432)
      cer.table.export(directory..'/current.ct')
    "#,"pointer workflow").unwrap();
    assert!(temporary.path().join("pointers.ct").is_file());
    std::hint::black_box((data, root));
}

#[test]
fn memscan_foundlist_pins_generations_and_handles_lifecycle() {
    let mut data = Box::new([123_u32, 123, 99, 88]);
    let start = data.as_ptr() as u64;
    let ctx = ScriptContext::new(Arc::new(ProcessSession::open(std::process::id()).unwrap()));
    let mut runtime = LuaRuntime::new(ctx).unwrap();
    runtime.lua.globals().set("scan_start", start).unwrap();
    runtime.lua.globals().set("scan_stop", start + 15).unwrap();
    runtime.execute(r#"
        ms = createMemScan()
        ms.firstScan(soExactValue, vtDword, rtRounded, '123', nil, scan_start, scan_stop, '+W', fsmAligned, '4', false, true, false, true)
        ms.waitTillDone()
        fl = createFoundList(ms)
        assert(not pcall(function() return fl.Count end))
        fl.initialize()
        assert(fl.Count == 2 and fl.Complete)
        assert(fl.Value[0] == '123' and tonumber(fl.Address[0], 16) == scan_start)
        assert(fl[1] == fl.getAddress(1) and fl.getValue(1) == '123')
        assert(ms.getProgress().ResultsFound == 2)
    "#, "first scan").unwrap();
    data[0] = 124;
    runtime
        .execute(
            r#"
        ms:nextScan(soIncreasedValueBy, rtRounded, '1', nil, false, true, false, true, false)
        ms:waitTillDone()
        assert(fl.Count == 2 and fl.Value[0] == '123')
        newfl = createFoundList(ms); newfl:initialize()
        assert(newfl.Count == 1 and newfl.Value[0] == '124')
        ms.destroy()
        assert(newfl.Value[0] == '124')
        assert(not pcall(function() ms.newScan() end))
        fl.deinitialize(); assert(not pcall(function() return fl.Count end))
        newfl.destroy(); assert(not pcall(function() return newfl[0] end))
        local aob = cer.scan.aob({pattern='7C 00 00 00', start=scan_start, ['end']=scan_stop + 1})
        assert(aob.Count == 1 and aob.Complete)
        aob.destroy()
    "#,
            "rescan and lifetime",
        )
        .unwrap();
    assert_eq!(data[0], 124);
}

#[test]
fn lua_batch_scripts_use_fixed_ids_without_holding_the_table_lock() {
    let ctx = ScriptContext::new(Arc::new(ProcessSession::open(std::process::id()).unwrap()));
    *ctx.table.lock().unwrap() = CheatTable::parse(
        r#"<CheatTable><CheatEntries>
        <CheatEntry><ID>1</ID><Description>parent</Description><AssemblerScript>[ENABLE]
{$lua}
order = order .. 'P'; cer.table.set(1, 'description', 'edited')
[DISABLE]
{$lua}
order = order .. 'p'
</AssemblerScript><CheatEntries><CheatEntry><ID>2</ID><AssemblerScript>[ENABLE]
{$lua}
order = order .. 'C'
[DISABLE]
{$lua}
order = order .. 'c'
</AssemblerScript></CheatEntry></CheatEntries></CheatEntry></CheatEntries></CheatTable>"#,
    )
    .unwrap();
    let mut runtime = LuaRuntime::new(ctx).unwrap();
    runtime.execute(r#"
        order = ''
        local skipped = cer.table.batch({operation='activate', ids={1}, recursive=true})
        assert(order == '' and skipped.items[1].status == 'skipped')
        local enabled = cer.table.batch({operation='activate', ids={1, 2, 1}, recursive=true, include_scripts=true})
        assert(#enabled.items == 2 and order == 'PC')
        assert(getAddressList().getMemoryRecordByID(1).Description == 'edited')
        cer.table.batch({operation='deactivate', ids={1}, recursive=true, include_scripts=true})
        assert(order == 'PCcp')
        assert(not pcall(function() cer.table.move(1, 2) end))
        cer.table.move(2, nil)
        assert(#cer.table.list({1}, true) == 1)
    "#, "CT batch scripts").unwrap();
}

#[test]
fn selected_backend_language_and_cleanup() {
    let context = ScriptContext::new(Arc::new(ProcessSession::open(std::process::id()).unwrap()));
    let mut runtime = LuaRuntime::new(context).unwrap();
    runtime
        .execute(
            &format!(
                "assert(_VERSION == 'Lua {0}' and cer.runtime().lua_version == '{0}')",
                LUA_VERSION
            ),
            "version",
        )
        .unwrap();
    let source = r#"
        closed = 0
        do
            local fixed <const> = 7
            local resource <close> = setmetatable({}, {__close = function() closed = closed + 1 end})
            assert(fixed == 7)
        end
        local co = coroutine.create(function()
            local resource <close> = setmetatable({}, {__close = function() closed = closed + 1 end})
            coroutine.yield()
        end)
        assert(coroutine.resume(co))
        assert(coroutine.close(co))
        assert(closed == 2)
        collectgarbage('generational')
        collectgarbage('collect')
    "#;
    let result = runtime.execute(source, "Lua 5.4 syntax");
    if LUA_VERSION == "5.4" {
        result.unwrap();
    } else {
        assert!(result.is_err());
    }
    runtime
        .execute("assert(readInteger ~= nil)", "shared API remains usable")
        .unwrap();
}

#[test]
fn timer_pump_prunes_completed_chains_and_preserves_disabled_timers() {
    for once in [true, false] {
        let context =
            ScriptContext::new(Arc::new(ProcessSession::open(std::process::id()).unwrap()));
        let mut runtime = LuaRuntime::new(context).unwrap();
        let timers = runtime.timers.clone();
        runtime
            .lua
            .globals()
            .set(
                "trackedTimerCount",
                runtime
                    .lua
                    .create_function(move |_, ()| Ok(timers.lock().map_err(lua_error)?.len()))
                    .unwrap(),
            )
            .unwrap();
        let schedule = if once {
            "createTimer(1, tick)"
        } else {
            "local timer = createTimer(nil, false); timer.Interval = 1; timer.OnTimer = tick; timer.Enabled = true"
        };
        let destroy = if once { "" } else { "sender.destroy()" };
        runtime
            .execute(
                &format!(
                    r#"
                    ticks = 0
                    parked = createTimer(nil, false)
                    parked.Interval = 1
                    parked.OnTimer = function(sender)
                        ticks = ticks + 1
                        sender.destroy()
                    end
                    function tick(sender)
                        assert(trackedTimerCount() == 2, 'completed timers accumulated during execution')
                        {destroy}
                        ticks = ticks + 1
                        if ticks < 64 then scheduleNext() end
                    end
                    function scheduleNext()
                        {schedule}
                    end
                    scheduleNext()
                    "#
                ),
                "timer chain",
            )
            .unwrap();
        assert_eq!(runtime.timers.lock().unwrap().len(), 1);
        runtime
            .execute(
                "assert(ticks == 64); parked.Enabled = true",
                "resume disabled timer",
            )
            .unwrap();
        assert!(runtime.timers.lock().unwrap().is_empty());
        runtime
            .execute("assert(ticks == 65)", "timer completion")
            .unwrap();
    }
}
