-- Set CER_PHASE7_EXAMPLES to the absolute path of this example directory when
-- running from another working directory. autoAssemble text has no file origin.
local root = os.getenv('CER_PHASE7_EXAMPLES') or 'examples/aa/phase7'
local source = 'include("' .. root .. '/parts/shared.cea")'
assert(autoAssembleCheck(source))
local ok, first = autoAssemble(source)
assert(ok, first)
local address = getAddress('shared_counter')
local reused, second = autoAssemble('globalalloc(SHARED_COUNTER,16)')
assert(reused, second)
assert(getAddress('shared_counter') == address and readQword(address) == 0x2A)
assert(autoAssemble(source, false, first))
assert(autoAssemble('', false, second))
assert(readQword(address) == 0x2A)
print('Shared allocation survived both disables; session cleanup will release it.')
