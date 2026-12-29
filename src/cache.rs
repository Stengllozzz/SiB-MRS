//! Дисковый кэш обложек альбомов.
//!
//! Все операции безопасны: ошибки файловой системы не приводят к панике,
//! а лишь логируются или игнорируются, чтобы не прерывать воспроизведение.

use std::fs::{self, FileTimes, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::models::Track;

/// Возвращает корневую папку кэша приложения.
/// В Windows это `%LOCALAPPDATA%\SiB-MRS\cache`, на других системах —
/// `~/.cache/sib-mrs` (или `$XDG_CACHE_HOME/sib-mrs`).
fn cache_root_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(dir).join("SiB-MRS").join("cache");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("SiB-MRS")
                .join("cache");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(dir).join("sib-mrs").join("cache");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home).join(".cache").join("sib-mrs").join("cache");
        }
    }
    PathBuf::from("cache")
}

/// Папка с миниатюрами обложек.
pub fn cover_cache_dir() -> PathBuf {
    cache_root_dir().join("covers")
}

/// Формирует безопасное имя файла (без расширения) по источнику и ID трека.
pub fn track_key(track: &Track) -> String {
    let mut provider = String::new();
    for ch in track.provider.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            provider.push(ch.to_ascii_lowercase());
        } else {
            provider.push('_');
        }
    }
    if provider.is_empty() {
        provider.push_str("unknown");
    }
    format!("{provider}_{}", track.id)
}

/// Путь к файлу кэша обложки трека.
pub fn cover_cache_path(track: &Track) -> PathBuf {
    cover_cache_dir().join(format!("{}.img", track_key(track)))
}

/// Читает сохранённую обложку трека, если она есть и является изображением.
pub fn load_cover_cache(track: &Track) -> Option<Vec<u8>> {
    let path = cover_cache_path(track);
    match fs::read(&path) {
        Ok(bytes) if looks_like_image(&bytes) => {
            touch_file(&path);
            Some(bytes)
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
            None
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            eprintln!("Не удалось прочитать кэш обложки {}: {error}", path.display());
            None
        }
    }
}

/// Сохраняет байты обложки в кэш, если это похоже на изображение.
pub fn save_cover_cache(track: &Track, bytes: &[u8]) {
    if !looks_like_image(bytes) {
        return;
    }
    let path = cover_cache_path(track);
    if let Err(error) = write_cache_file(&path, bytes) {
        eprintln!("Не удалось сохранить обложку {}: {error}", path.display());
    }
}

/// Проверяет сигнатуру распространённых форматов изображений.
pub fn looks_like_image(bytes: &[u8]) -> bool {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF];
    if bytes.starts_with(PNG) || bytes.starts_with(JPEG) {
        return true;
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return true;
    }
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

/// Суммарный размер файлов кэша обложек в байтах.
pub fn cache_size_bytes() -> u64 {
    dir_size(&cover_cache_dir())
}

/// Полностью очищает папку кэша обложек.
pub fn clear_cache() -> Result<(), String> {
    let path = cover_cache_dir();
    if !path.exists() {
        return Ok(());
    }
    match fs::remove_dir_all(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Не удалось полностью очистить кэш обложек ({}: {error})",
            path.display()
        )),
    }
}

fn write_cache_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("tmp-{}-{nonce}", std::process::id()));
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

fn touch_file(path: &Path) {
    let Ok(file) = OpenOptions::new().write(true).open(path) else {
        return;
    };
    let now = SystemTime::now();
    let times = FileTimes::new().set_accessed(now).set_modified(now);
    let _ = file.set_times(times);
}

fn dir_size(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}
