-- Point CER_PHASE71_EXAMPLES to this directory when running from another cwd.
local root = os.getenv('CER_PHASE71_EXAMPLES') or 'examples/aa/phase7/v0.7.1'
local source = 'include("' .. root .. '/parts/schema")\n[ENABLE]\ninclude("' ..
    root .. '/parts/data-enable")\n[DISABLE]\ninclude("' .. root .. '/parts/data-disable")'
assert(autoAssembleCheck(source))
local ok, handle = autoAssemble(source)
assert(ok, handle)
local address = getAddress('compat_data')
assert(readInteger(address) == 9)
assert(readInteger(address + 4) == 0x04030201)
assert(autoAssemble('', false, handle))
assert(readInteger(address + 4) == 0x08070605)
print('Binary assets and saved disable content share the AA journal.')
