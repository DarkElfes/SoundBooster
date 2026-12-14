# Verifies that the Sound Booster APO is installed and actually processes audio.
# Run as normal user AFTER installing. Plays a quiet 2-second tone.
$ErrorActionPreference = 'Continue'
$clsid = '{59FC823C-CC25-43BE-973D-FA49DA34548A}'

Write-Host "== Service"
Get-Service SoundBoosterSvc -ErrorAction SilentlyContinue | Format-Table Name, Status, StartType -AutoSize

Write-Host "== Endpoints with Sound Booster EFX"
$base = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
Get-ChildItem $base | ForEach-Object {
  $fx = Get-ItemProperty "$($_.PSPath)\FxProperties" -ErrorAction SilentlyContinue
  $name = (Get-ItemProperty "$($_.PSPath)\Properties" -ErrorAction SilentlyContinue).'{a45c254e-df1c-4efd-8020-67d146a850e0},2'
  $state = (Get-ItemProperty $_.PSPath).DeviceState
  $has = $fx.'{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7' -eq $clsid
  if ($state -eq 1) { "  [active] {0,-30} APO={1}" -f $name, $has }
}

Write-Host "== Shared memory"
try {
  $mm = [System.IO.MemoryMappedFiles.MemoryMappedFile]::OpenExisting('Global\SoundBooster.Params.v1', [System.IO.MemoryMappedFiles.MemoryMappedFileRights]::ReadWrite)
} catch { Write-Host "  not found: service is not running ($_)"; exit 1 }
$v = $mm.CreateViewAccessor(0, 96)
$origBoost = $v.ReadUInt32(0); $origDisabled = $v.ReadUInt32(4)

# temporary 500% boost, enabled
$v.Write(0, [uint32]500); $v.Write(4, [uint32]0)

# quiet tone: 0.05 amplitude (-26 dBFS), 2 s, 48 kHz mono 16-bit
$rate = 48000; $n = $rate * 2; $ms = New-Object IO.MemoryStream; $bw = New-Object IO.BinaryWriter($ms)
$bw.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $bw.Write([int](36 + $n * 2)); $bw.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '))
$bw.Write([int]16); $bw.Write([int16]1); $bw.Write([int16]1); $bw.Write([int]$rate); $bw.Write([int]($rate * 2)); $bw.Write([int16]2); $bw.Write([int16]16)
$bw.Write([Text.Encoding]::ASCII.GetBytes('data')); $bw.Write([int]($n * 2))
for ($i = 0; $i -lt $n; $i++) { $bw.Write([int16](0.05 * 32767 * [Math]::Sin(2 * [Math]::PI * 440 * $i / $rate))) }
$ms.Position = 0
$player = New-Object Media.SoundPlayer($ms)
$hb0 = $v.ReadUInt64(24)
$player.Play()
$peak = 0.0; $maxInst = 0
for ($t = 0; $t -lt 18; $t++) {
  Start-Sleep -Milliseconds 100
  $peak = [Math]::Max($peak, $v.ReadSingle(12)); $maxInst = [Math]::Max($maxInst, $v.ReadUInt32(32))
}
$hb1 = $v.ReadUInt64(24)
$player.Stop()

# restore user's values
$v.Write(0, [uint32]$origBoost); $v.Write(4, [uint32]$origDisabled)

"  APO instances : $maxInst"
"  process calls : $($hb1 - $hb0)"
"  output peak   : {0:N3}  (input 0.050, expected ~0.25 at 500%)" -f $peak
if ($hb1 -gt $hb0 -and $peak -gt 0.15) { Write-Host "RESULT: APO is loaded and boosting audio" -ForegroundColor Green }
elseif ($hb1 -gt $hb0) { Write-Host "RESULT: APO processes audio, but boost looks low" -ForegroundColor Yellow }
else { Write-Host "RESULT: APO did not process audio (not loaded by audiodg?)" -ForegroundColor Red }
