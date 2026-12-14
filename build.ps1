# Builds the C++ APO DLL (and tests it), then the Rust exe with the DLL embedded.
# Result: target\release\SoundBooster.exe (single file)
$ErrorActionPreference = 'Stop'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$env:VSINSTALL = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.ATL -property installationPath
if (-not $env:VSINSTALL) { Write-Error 'Visual Studio with C++ and ATL not found'; exit 1 }

cmd /c "`"$PSScriptRoot\apo-cpp\build.cmd`" `"$PSScriptRoot\target\release`""
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p sound-booster
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Host "Done: $(Resolve-Path target\release\SoundBooster.exe)"
