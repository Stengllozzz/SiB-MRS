//! Скрипт сборки: собирает многоразмерный ICO из `assets/logo.png`
//! и встраивает его в исполняемый файл Windows.

use std::env;
use std::fs::File;
use std::path::PathBuf;

/// Размеры кадров генерируемого значка.
const ICON_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// Манифест Windows с DPI-awareness PerMonitorV2 для чёткого интерфейса
/// при масштабировании 125–200%.
const WINDOWS_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    // Пересобирать скрипт при изменении логотипа или самого build.rs.
    println!("cargo:rerun-if-changed=assets/logo.png");
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = match env::var("CARGO_CFG_TARGET_OS") {
        Ok(value) => value,
        Err(error) => {
            eprintln!("build.rs: не удалось определить целевую ОС: {error}");
            return;
        }
    };

    // Значок встраивается только в исполняемый файл Windows.
    if target_os != "windows" {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(value) => PathBuf::from(value),
        Err(error) => {
            eprintln!("build.rs: не задана переменная CARGO_MANIFEST_DIR: {error}");
            return;
        }
    };
    let out_dir = match env::var("OUT_DIR") {
        Ok(value) => PathBuf::from(value),
        Err(error) => {
            eprintln!("build.rs: не задана переменная OUT_DIR: {error}");
            return;
        }
    };

    let logo_path = manifest_dir.join("assets").join("logo.png");
    let img = match image::open(&logo_path) {
        Ok(image) => image,
        Err(error) => {
            eprintln!(
                "build.rs: не удалось открыть {}: {error}",
                logo_path.display()
            );
            return;
        }
    };

    let mut icon_dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in ICON_SIZES {
        let resized = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        let width = rgba.width();
        let height = rgba.height();
        let icon_image = ico::IconImage::from_rgba_data(width, height, rgba.into_raw());
        match ico::IconDirEntry::encode(&icon_image) {
            Ok(entry) => icon_dir.add_entry(entry),
            Err(error) => {
                eprintln!("build.rs: не удалось закодировать кадр {size}x{size}: {error}");
            }
        }
    }

    if icon_dir.entries().is_empty() {
        eprintln!("build.rs: ни один кадр значка не был закодирован");
        return;
    }

    let ico_path = out_dir.join("logo.ico");
    let mut file = match File::create(&ico_path) {
        Ok(file) => file,
        Err(error) => {
            eprintln!(
                "build.rs: не удалось создать {}: {error}",
                ico_path.display()
            );
            return;
        }
    };
    if let Err(error) = icon_dir.write(&mut file) {
        eprintln!(
            "build.rs: не удалось записать {}: {error}",
            ico_path.display()
        );
        return;
    }

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let ico_path_str = ico_path.to_string_lossy();
    let compile_result = winresource::WindowsResource::new()
        .set_icon(ico_path_str.as_ref())
        .set("FileDescription", "SiB-MRS")
        .set("ProductName", "SiB-MRS")
        .set("FileVersion", &version)
        .set("ProductVersion", &version)
        .set("LegalCopyright", "SiB-MRS")
        .set_manifest(WINDOWS_MANIFEST)
        .compile();
    if let Err(error) = compile_result {
        eprintln!("build.rs: не удалось скомпилировать ресурсы Windows: {error}");
    }
}
