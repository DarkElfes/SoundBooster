use embed_manifest::manifest::DpiAwareness;
use embed_manifest::{embed_manifest, new_manifest};
use std::path::{Path, PathBuf};

#[path = "src/glyph.rs"]
mod glyph;

/// Resource ID of the application icon (`LoadImageW(hinstance, 1, IMAGE_ICON, …)`).
const APP_ICON_ID: u16 = 1;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Common Controls v6 + Per-Monitor DPI v2: windows are drawn with Direct2D and scale themselves
        embed_manifest(new_manifest("SoundBooster").dpi_awareness(DpiAwareness::PerMonitorV2))
            .expect("unable to embed manifest");
        // Application icon (Explorer, taskbar, settings window) as a compiled resource file
        let res = out_dir.join("icon.res");
        std::fs::write(&res, icon_res()).unwrap();
        println!("cargo:rustc-link-arg-bins={}", res.display());
    }

    // Embed the APO DLL into the exe so the program is a single file.
    // Build the APO first (see build.ps1).
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dll = manifest.join("..").join("target").join(&profile).join("SoundBoosterApo.dll");
    let out = out_dir.join("apo.dll");
    match std::fs::read(&dll) {
        Ok(bytes) => std::fs::write(&out, bytes).unwrap(),
        Err(_) => {
            println!("cargo:warning=SoundBoosterApo.dll not found ({}) — exe will have no embedded APO", dll.display());
            std::fs::write(&out, []).unwrap();
        }
    }
    println!("cargo:rerun-if-changed={}", dll.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", Path::new("src").join("glyph.rs").display());
}

/// A `.res` file (the format `rc.exe` produces) with RT_ICON images and one RT_GROUP_ICON.
fn icon_res() -> Vec<u8> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    let mut res = Vec::new();
    let entry = |res: &mut Vec<u8>, ty: u16, id: u16, flags: u16, data: &[u8]| {
        let mut h = Vec::new();
        h.extend_from_slice(&(data.len() as u32).to_le_bytes());
        h.extend_from_slice(&32u32.to_le_bytes()); // header size
        h.extend_from_slice(&[0xFF, 0xFF]);
        h.extend_from_slice(&ty.to_le_bytes());
        h.extend_from_slice(&[0xFF, 0xFF]);
        h.extend_from_slice(&id.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes()); // data version
        h.extend_from_slice(&flags.to_le_bytes());
        h.extend_from_slice(&0x0409u16.to_le_bytes()); // en-US
        h.extend_from_slice(&0u32.to_le_bytes()); // version
        h.extend_from_slice(&0u32.to_le_bytes()); // characteristics
        res.extend_from_slice(&h);
        res.extend_from_slice(data);
        while !res.len().is_multiple_of(4) {
            res.push(0);
        }
    };
    entry(&mut res, 0, 0, 0, &[]); // mandatory empty first entry

    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(glyph::APP_ICON_SIZES.len() as u16).to_le_bytes());
    for (i, &size) in glyph::APP_ICON_SIZES.iter().enumerate() {
        let img = glyph::icon_image(size, &glyph::app_icon(size));
        let id = 100 + i as u16;
        entry(&mut res, RT_ICON, id, 0x1010, &img);
        let dim = if size >= 256 { 0 } else { size as u8 };
        group.extend_from_slice(&[dim, dim, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planes
        group.extend_from_slice(&32u16.to_le_bytes()); // bit count
        group.extend_from_slice(&(img.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, APP_ICON_ID, 0x1030, &group);
    res
}
