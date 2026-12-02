-- Set fixture_code before running this example against the owned AA fixture.
local source = [[
[ENABLE]
{$lua}
return 'fixture_code:\nmov eax,#43'
{$asm}
[DISABLE]
fixture_code:
db B8 07 00 00 00
]]
local checked, diagnostic = autoAssembleCheck(source, true, false)
assert(checked, diagnostic)
local enabled, disableInfo = autoAssemble(source, false)
assert(enabled, disableInfo)
print('Enabled; the owned fixture execute command now returns 43')
assert(autoAssemble(source, false, disableInfo))
print('Disabled; the fixture returns 7 again')
