use super::*;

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
