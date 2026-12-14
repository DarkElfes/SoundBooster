use embed_manifest::manifest::DpiAwareness;
use embed_manifest::{embed_manifest, new_manifest};
use std::path::PathBuf;

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Common Controls v6 + Per-Monitor DPI v2: вікна намальовані через Direct2D і масштабуються самі
        embed_manifest(new_manifest("SoundBooster").dpi_awareness(DpiAwareness::PerMonitorV2))
            .expect("unable to embed manifest");
    }

    // Вшиваємо APO-DLL всередину exe, щоб програма була одним файлом.
    // Спершу треба зібрати APO: cargo build --release -p sound-booster-apo (див. build.ps1).
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dll = manifest.join("..").join("target").join(&profile).join("SoundBoosterApo.dll");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("apo.dll");
    match std::fs::read(&dll) {
        Ok(bytes) => std::fs::write(&out, bytes).unwrap(),
        Err(_) => {
            println!("cargo:warning=SoundBoosterApo.dll не знайдено ({}) — exe буде без вбудованого APO", dll.display());
            std::fs::write(&out, []).unwrap();
        }
    }
    println!("cargo:rerun-if-changed={}", dll.display());
    println!("cargo:rerun-if-changed=build.rs");
}
