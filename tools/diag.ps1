# Prints Sound Booster APO diagnostics: counters from shared memory + APO log.
# Run as a normal user while some audio is playing.
$names = @('DllGetClassObject','CreateInstance','Initialize','IsInputFormatSupported','  rejected',
  'IsOutputFormatSupported','  rejected','LockForProcess','  failed','GetRegistrationProperties',
  'last reject tag|bits<<16','last reject ch|rate<<8','host PID','UnlockForProcess','last lock ch|bits<<8|float<<16')
try {
  $mm = [System.IO.MemoryMappedFiles.MemoryMappedFile]::OpenExisting('Global\SoundBooster.Params.v1', [System.IO.MemoryMappedFiles.MemoryMappedFileRights]::Read)
  $v = $mm.CreateViewAccessor(0, 96, [System.IO.MemoryMappedFiles.MemoryMappedFileAccess]::Read)
  "== Shared memory"
  "  boost=$($v.ReadUInt32(0))% disabled=$($v.ReadUInt32(4)) mode=$($v.ReadUInt32(8))"
  "  peak={0:N3} limiter={1:N1}dB heartbeat={2} instances={3}" -f $v.ReadSingle(12), $v.ReadSingle(16), $v.ReadUInt64(24), $v.ReadUInt32(32)
  "== APO counters"
  for ($i = 0; $i -lt 15; $i++) { "  {0,-28} {1}" -f $names[$i], $v.ReadUInt32(36 + 4 * $i) }
} catch { "Shared memory not available: $_" }
$log = 'C:\ProgramData\SoundBooster\apo.log'
"== $log"
if (Test-Path $log) { Get-Content $log -Tail 60 } else { "  (no log: audiodg.exe never loaded the DLL, or cannot write there)" }
