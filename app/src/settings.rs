use booster_core::dsp::BoostMode;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Режим перегляду інтерфейсу (`--preview`): нічого не записуємо на диск.
pub static READ_ONLY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub boost_percent: u32,
    pub step: u32,
    pub mode: BoostMode,
    pub start_with_windows: bool,
    pub show_osd: bool,
    /// Зріз низьких для малих динаміків (ноутбук): звільняє запас під гучність.
    pub small_speakers: bool,
    pub hotkey_up: String,
    pub hotkey_down: String,
    pub hotkey_toggle: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            boost_percent: 200,
            step: 10,
            mode: BoostMode::Limiter,
            start_with_windows: true,
            show_osd: true,
            small_speakers: false,
            hotkey_up: "Ctrl+Alt+Up".into(),
            hotkey_down: "Ctrl+Alt+Down".into(),
            hotkey_toggle: "Ctrl+Alt+B".into(),
        }
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
    base.join("SoundBooster").join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if READ_ONLY.load(Ordering::Relaxed) {
            return;
        }
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, json);
        }
    }
}

/// Автозапуск трей-програми (HKCU\...\Run) — вказує на поточний exe.
pub fn apply_autostart(on: bool) -> std::io::Result<()> {
    use winreg::enums::*;
    let (key, _) = winreg::RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if on {
        let exe = std::env::current_exe()?;
        key.set_value("SoundBooster", &format!("\"{}\"", exe.display()))
    } else {
        match key.delete_value("SoundBooster") {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}
