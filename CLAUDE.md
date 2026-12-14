# Sound Booster — нотатки для роботи з кодом

Системне підсилення звуку Windows до 1000%: APO-ефект (C++) в `audiodg.exe` + служба й трей-програма (Rust).
Коментарі, рядки інтерфейсу й README — українською.

## Команди

```
powershell -ExecutionPolicy Bypass -File build.ps1          # повна збірка: APO-DLL (+test_apo.exe), потім exe з вшитою DLL
cargo test --workspace                                        # усі тести Rust
cargo test -p booster-core --release --test loudness -- --nocapture   # звіт гучності (LU) і THD по режимах
cargo clippy -p sound-booster
target\debug\SoundBooster.exe --preview                       # вікна UI без впливу на систему
target\debug\SoundBooster.exe --preview-offscreen             # те саме поза екраном, без активації (скріншоти через PrintWindow)
```

`SOUNDBOOSTER_THEME=light|dark` перевизначає тему Windows. Збірка exe з `build.ps1` падає, якщо
`target\release\SoundBooster.exe` зараз запущений (файл заблокований) — спершу закрити програму в треї.
Встановлення (`--install`) змінює систему (UAC, перезапуск аудіосервісу) — лише з дозволу користувача.

## Інваріанти

- **DSP існує у двох копіях**: `core/src/dsp.rs` (еталон, покритий тестами) і порт у
  `apo-cpp/SoundBoosterApo.cpp` (`namespace dsp` + `class BoostProcessor`). Будь-яку зміну алгоритму чи
  констант робити в обох; `test_apo.cpp` перевіряє лише базову поведінку.
- **`Params` у спільній пам'яті** (`Global\SoundBooster.Params.v1`): 96 байт, розкладка однакова в Rust
  (`#[repr(C)]`, тест `layout_matches_cpp`) і C++ (`static_assert`). Нульові байти = безпечні значення
  (100%, увімкнено, чистий режим, без флагів). Нові поля — лише так, щоб це зберігалось.
- `BoostProcessor::process` працює в real-time потоці аудіорушія: без алокацій, блокувань і паніки.
- Пік-лімітер не робить гучний мастер гучнішим за ~+3 LU (crest-фактор хвилі); більше дає лише
  м'який кліпер (Super Boost) або зріз басу (`flags::SMALL_SPEAKERS`). Перевіряти зміни звітом `loudness`.

## UI

- nwg дає вікна, трей, меню, таймер і цикл повідомлень; вміст спливаючого вікна, налаштувань і OSD
  намальований Direct2D/DirectWrite (`app/src/gfx.rs`) у стилі shadcn/ui (палітра zinc).
- Координати в DIP; маніфест Per-Monitor DPI v2. Області кліків (`View::regions`) заповнюються під час
  малювання; повідомлення вікон обробляє `App::window_msg`.
- `App::with` позичає `RefCell` стану: всередині не викликати Win32-функції, що синхронно шлють
  повідомлення нашим вікнам (SetWindowPos, ShowWindow, SetCapture тощо) — буде подвійне позичання.
- Поки відкрите вікно налаштувань, глобальні гарячі клавіші зняті (інакше їх не записати в поле).
