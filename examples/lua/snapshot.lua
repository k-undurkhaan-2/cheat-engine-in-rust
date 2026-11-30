-- Register fixture_value and add CT data records before running this example.
-- Choose a new output directory for each target process/session.
local result = cer.snapshot.capture {
  output = 'snapshots/lua-windows.cersnap',
  mode = 'candidate-windows', sampling = 'rediscover',
  source = {kind = 'table', ids = {}}, before = 16, after = 32,
  frames = 3, interval_ms = 100
}
print('Frames:', result.frames_written, 'Complete:', result.complete)
print('Candidates:', result.last.records, 'Readable:', result.last.valid_records)
