# Sound Booster — notes for working on the code

System-wide Windows volume boost up to 1000%: an APO effect (C++) in `audiodg.exe` + a service and tray app (Rust).
Code, comments, UI strings and docs are in English.

## Commands

```
powershell -ExecutionPolicy Bypass -File build.ps1          # full build: APO DLL (+test_apo.exe), then the exe with the DLL embedded
cargo test --workspace                                        # all Rust tests
cargo test -p booster-core --release --test loudness -- --nocapture   # loudness (LU) and THD report per mode
cargo clippy -p sound-booster
target\debug\SoundBooster.exe --preview                       # UI windows without touching the system
target\debug\SoundBooster.exe --preview-offscreen             # same, off-screen and never activated (screenshots via PrintWindow)
```

`SOUNDBOOSTER_THEME=light|dark` overrides the Windows theme. Building the exe with `build.ps1` fails while
`target\release\SoundBooster.exe` is running (file locked) — close the tray app first, or use `--target-dir target\stage`.
Installing (`--install`) changes the system (UAC, audio service restart) — only with the user's permission.

## Invariants

- **The DSP exists twice**: `core/src/dsp.rs` (reference, covered by tests) and the port in
  `apo-cpp/SoundBoosterApo.cpp` (`namespace dsp` + `class BoostProcessor`). Change algorithms and constants in both;
  `test_apo.cpp` only checks basic behavior.
- **`Params` in shared memory** (`Global\SoundBooster.Params.v1`): 96 bytes, identical layout in Rust
  (`#[repr(C)]`, test `layout_matches_cpp`) and C++ (`static_assert`). Zero bytes = safe values
  (100%, enabled, clean mode, no flags). New fields must keep that true.
- `BoostProcessor::process` runs on the audio engine's real-time thread: no allocations, locks or panics.
- A peak limiter can't make a loud master louder than ~+3 LU (waveform crest factor); only the soft clipper
  (Super Boost) or the bass cut (`flags::SMALL_SPEAKERS`) go further. Check changes with the `loudness` report.

## UI

- nwg provides windows, tray, menu, timer and the message loop; the popup, settings and OSD contents are
  drawn with Direct2D/DirectWrite (`app/src/gfx.rs`) in shadcn/ui style (zinc palette).
- Coordinates are DIPs; the manifest is Per-Monitor DPI v2. Click regions (`View::regions`) are filled while
  painting; window messages go through `App::window_msg`.
- `App::with` borrows the state `RefCell`: inside it, don't call Win32 functions that synchronously send messages
  to our windows (SetWindowPos, ShowWindow, SetCapture, …) — that double-borrows.
- While the settings window is open, global hotkeys are unregistered (otherwise they can't be recorded).
- Icons: `app/src/glyph.rs` is a dependency-free rasterizer shared by the tray icon (`icon.rs`) and `build.rs`,
  which generates the exe's `.ico` at build time.
