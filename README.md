<img src="assets/icon.png" width="96" alt="Sound Booster icon">

# Sound Booster

System-wide volume boost for Windows up to **1000%** without distortion.
A single `SoundBooster.exe` — no third-party drivers or virtual audio cables.

## How it works

```
apps → Windows mixer → [our APO effect in audiodg.exe: gain ×1..×10 + limiter] → headphones / speakers
                                        ▲
                     shared memory (level, mode) ◄── tray app
```

- **APO (Audio Processing Object)** — `SoundBoosterApo.dll`, embedded in the exe. Windows loads it into the
  audio service as an *Endpoint Effect (EFX)* that all mixed audio of the device passes through.
  Microsoft's own effects (SFX/MFX) are left untouched: the free EFX slot is used.
- **Limiter with a 5 ms lookahead** lowers the gain before a peak reaches the output, so even 1000% doesn't
  distort. A 10 ms hold keeps the limiter from modulating bass waveforms.
- **`SoundBoosterSvc` service** (SYSTEM) checks output devices every 3 s and adds the effect to new ones
  (headphones, monitors, Bluetooth), and owns the shared memory with the parameters.
- **Tray app** only controls things: slider, hotkeys, OSD. When it's closed, the boost is turned off.

## Installation

Download `SoundBooster.exe` from [Releases](../../releases) (or build it, see below) and run it. On first run it
offers to install itself (UAC prompt). The installer:

1. copies itself to `C:\Program Files\SoundBooster` and extracts the APO DLL;
2. registers the APO (`HKLM\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects`);
3. adds the effect to all output devices, backing up previous EFX slot values in `HKLM\SOFTWARE\SoundBooster\Backup`;
4. installs and starts the service, restarts the Windows audio service (audio drops out for a second).

Uninstall: tray menu → "Uninstall from system…" or "Apps & features". Devices are restored to their original settings.

Manual commands (as administrator): `SoundBooster.exe --install`, `SoundBooster.exe --uninstall`.

Post-install check: `powershell -ExecutionPolicy Bypass -File tools\check.ps1`. The script temporarily sets 500%,
plays a quiet tone and reports whether the APO is actually processing audio.

## Features

- **Tray popup** in shadcn/ui style (light/dark following Windows): level slider 100–1000%, presets,
  mode tabs, output and limiter meter, effect status.
- **Modes**: **Clean** (limiter), **Super Boost** (upward compressor + limiter with headroom + soft clipper),
  **Unprotected** (hard clipping).
- **Small speakers**: cuts bass below 120 Hz that laptop speakers can't reproduce anyway; the freed headroom goes to loudness.
- **Hotkeys + OSD**: `Ctrl+Alt+Up/Down` (configurable step), `Ctrl+Alt+B` toggles; recorded by pressing the combination.
- **Autostart** with Windows (on by default).
- **New devices** are picked up automatically by the `SoundBoosterSvc` service.
- **Crash protection**: if audiodg.exe starts crashing (≥4 restarts per minute), the service removes the effect
  from devices and restores audio; reinstalling clears the safe mode.

## Why loudness has a limit, and what Super Boost does about it

A digital signal can't exceed 0 dBFS. If a track is already mastered loud (as nearly all modern music is),
a ×5 gain only drives it into the limiter: a peak limiter can't make audio louder than the waveform's own
crest factor (~6–7 dB for a mix), so Clean mode gives about **+3 LU** and stops there. Going further requires
changing the waveform shape or spectrum:

| Mode (music, 500%) | Loudness | Sine THD+N |
|---|---|---|
| Clean | +3.2 LU | 0.05 % |
| Clean + small speakers (through a laptop speaker) | +5.0 LU | 0.05 % |
| Super Boost | +6.2 LU | ~17 % on a saturated sine; on music only peaks are affected |
| Super Boost + small speakers (through a laptop speaker) | +8.4 LU | — |
| Unprotected (hard clipping) | +8.6 LU | 28 % — hence the "noise" |

On quiet content (movies, streams) the boost is nearly linear: +12…+18 LU. The numbers come from
`cargo test -p booster-core --release --test loudness -- --nocapture`.

Tip: keep the Windows volume at 100% and adjust the level here, so no headroom is lost.

## Building

```
powershell -ExecutionPolicy Bypass -File build.ps1   # C++ DLL + its test, then the exe with the DLL embedded
cargo test --workspace                                 # DSP, loudness, hotkeys
target\debug\SoundBooster.exe --preview              # show the windows without touching the system (SOUNDBOOSTER_THEME=light|dark)
```

Requires Rust (MSVC) and Visual Studio with the C++ and ATL components.

## Layout

- `core/` — DSP (gain, limiter, compressor, clipper) and cross-process shared memory
- `apo-cpp/` — `SoundBoosterApo.dll` in C++/ATL: the audio effect Windows loads into audiodg.exe.
  C++ is needed because the audio engine creates APOs via COM aggregation. The algorithm is a port of `core/src/dsp.rs`.
  `test_apo.cpp` tests the DLL the way Windows calls it (with aggregation)
- `app/` — `SoundBooster.exe`: tray UI (`ui.rs`, Direct2D drawing in shadcn style — `gfx.rs`, icons — `glyph.rs`),
  installer (`install.rs`), service (`service.rs`)
- `tools/check.ps1` — post-install check, `tools/diag.ps1` — APO diagnostics

## License

MIT — see [LICENSE](LICENSE).
