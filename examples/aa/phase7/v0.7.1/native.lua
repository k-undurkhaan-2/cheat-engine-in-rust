-- Native x64 owned fixture only. Check deliberately loads and retains the DLL.
local root = os.getenv('CER_PHASE71_EXAMPLES') or 'examples/aa/phase7/v0.7.1'
local source = 'loadlibrary("' .. root .. '/../../../dll/bin/aa_fixture")\n' .. [=[
[ENABLE]
registersymbol(aa_fixture.dll.AaStopA)
aa_fixture.dll.AaStopA:
dd 0
createthreadandwait(aa_fixture.dll.AaIncrement,1000)
createthread(aa_fixture.dll.AaWorkerA)
[DISABLE]
aa_fixture.dll.AaStopA:
dd 1
unregistersymbol(aa_fixture.dll.AaStopA)
]=]
assert(autoAssembleCheck(source))
assert(#cer.aaLibraries() == 1)
local ok, handle = autoAssemble(source)
assert(ok, handle)
assert(autoAssemble('', false, handle))
for _, execution in ipairs(cer.aaExecutions()) do
    assert(cer.aaWait(execution.id, 1000).state == 'completed')
end
assert(#cer.aaLibraries() == 1)
print('The worker stopped; the DLL remains loaded in the owned target.')
