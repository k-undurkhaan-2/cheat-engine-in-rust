local address = getAddress('fixture_value')
local value = assert(readInteger(address, true))
assert(writeInteger(address, value + 1))
print('Updated fixture_value', readInteger(address, true))
