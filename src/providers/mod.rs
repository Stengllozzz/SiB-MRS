//! Поставщики музыкальных треков.
//!
//! Трейт [`MusicProvider`] задаёт общий интерфейс для локальной библиотеки.
//! Онлайн-сервисы (Яндекс Музыка, VK Музыка, Spotify) работают через встроенный
//! веб-плеер WebView2 и не используют неофициальные API или токены.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::Accessor;

use crate::models::{Playlist, Track};

/// Поддерживаемые расширения локальных аудиофайлов.
const SUPPORTED_EXTENSIONS: [&str; 4] = ["mp3", "flac", "ogg", "wav"];
/// Текст результата, которым завершается отменённое пользователем сканирование.
pub const LOCAL_SCAN_CANCELLED: &str = "Сканирование остановлено";
/// Браузерный User-Agent для загрузки аудиоданных, HLS-плейлистов и обложек.
pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Общий интерфейс источника музыки.
pub trait MusicProvider: Send + Sync {
    /// Загружает список треков из локального источника.
    #[allow(dead_code)]
    fn load(&self, source: &Path) -> Result<Vec<Track>, String>;

    /// Возвращает треки указанного плейлиста.
    fn get_playlist_tracks(&self, playlist_id: &str) -> Result<Vec<Track>, String>;

    /// Получает прямую ссылку на аудиопоток трека.
    fn resolve_stream_url(&self, track: &Track) -> Result<String, String>;
}

/// Локальный источник: аудиофайлы в выбранной папке и её подпапках.
#[derive(Debug, Clone, Default)]
pub struct LocalProvider {
    /// Корневая папка библиотеки (если уже выбрана).
    root: Option<PathBuf>,
}

impl LocalProvider {
    /// Создаёт локальный источник с указанной корневой папкой.
    pub fn new(root: Option<PathBuf>) -> Self {
        Self { root }
    }

    /// Рекурсивно сканирует папку и читает теги найденных аудиофайлов.
    pub fn scan_folder(&self, root: &Path) -> Result<Vec<Track>, String> {
        // Обычное сканирование не отменяется: передаём заведомо сброшенный флаг.
        let cancel = AtomicBool::new(false);
        self.scan_folder_cancellable(root, &cancel)
    }

    /// Сканирует папку с проверкой флага отмены между файлами и папками.
    ///
    /// При установленном `cancel` возвращает ошибку с текстом [`LOCAL_SCAN_CANCELLED`],
    /// чтобы фоновая задача могла быстро завершиться, не блокируя интерфейс.
    pub fn scan_folder_cancellable(
        &self,
        root: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<Track>, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err(LOCAL_SCAN_CANCELLED.to_string());
        }
        if !root.is_dir() {
            return Err(format!(
                "Папка «{}» не найдена или не является каталогом",
                root.display()
            ));
        }

        let mut files = Vec::new();
        collect_audio_files(root, &mut files, cancel);
        if cancel.load(Ordering::Relaxed) {
            return Err(LOCAL_SCAN_CANCELLED.to_string());
        }
        files.sort();

        let mut tracks = Vec::with_capacity(files.len());
        for path in files {
            if cancel.load(Ordering::Relaxed) {
                return Err(LOCAL_SCAN_CANCELLED.to_string());
            }
            tracks.push(read_track(path));
        }

        Ok(tracks)
    }

    /// Строит плейлисты «Все треки» и виртуальные плейлисты по подпапкам.
    pub fn playlists_from_tracks(root: &Path, tracks: &[Track]) -> Vec<Playlist> {
        let mut folders: BTreeMap<String, usize> = BTreeMap::new();
        for track in tracks {
            if let Ok(relative) = track.path.strip_prefix(root) {
                let mut components = relative.components();
                if let Some(first) = components.next() {
                    if components.next().is_some() {
                        let name = first.as_os_str().to_string_lossy().into_owned();
                        *folders.entry(name).or_insert(0) += 1;
                    }
                }
            }
        }

        let mut playlists = vec![Playlist {
            id: "all".to_string(),
            title: "Все локальные треки".to_string(),
            track_count: tracks.len(),
        }];
        for (name, count) in folders {
            playlists.push(Playlist {
                id: format!("dir:{name}"),
                title: name,
                track_count: count,
            });
        }
        playlists
    }

    /// Корневая папка источника.
    fn root(&self) -> Result<&Path, String> {
        self.root
            .as_deref()
            .ok_or_else(|| "Сначала выберите папку с музыкой.".to_string())
    }
}

impl MusicProvider for LocalProvider {
    fn load(&self, source: &Path) -> Result<Vec<Track>, String> {
        self.scan_folder(source)
    }

    fn get_playlist_tracks(&self, playlist_id: &str) -> Result<Vec<Track>, String> {
        let root = self.root()?;
        if playlist_id == "all" {
            return self.scan_folder(root);
        }
        let folder = playlist_id
            .strip_prefix("dir:")
            .ok_or_else(|| "Неизвестный локальный плейлист.".to_string())?;
        let prefix = root.join(folder);
        let tracks = self.scan_folder(root)?;
        Ok(tracks
            .into_iter()
            .filter(|track| track.path.starts_with(&prefix))
            .collect())
    }

    fn resolve_stream_url(&self, _track: &Track) -> Result<String, String> {
        Err("Локальные треки воспроизводятся напрямую с диска.".to_string())
    }
}

/// Создаёт провайдер по имени источника.
///
/// Онлайн-сервисы переведены на встроенный веб-плеер, поэтому через этот
/// интерфейс доступен только локальный источник.
pub fn provider_from_config(name: &str) -> Result<Box<dyn MusicProvider>, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(Box::new(LocalProvider::new(None))),
        other => Err(format!(
            "Источник «{other}» работает через встроенный веб-плеер и не использует API."
        )),
    }
}

/// Создаёт HTTP-клиент с браузерным `User-Agent` для CDN и HLS-плейлистов.
///
/// Клиент не добавляет заголовок `Authorization`, чтобы подписанные ссылки
/// CDN не отклонялись с `401 Unauthorized`.
pub fn browser_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .user_agent(BROWSER_UA)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

/// Выполняет GET-запрос и возвращает текст ответа (HLS-плейлисты).
pub fn http_get_text(url: &str) -> Result<String, String> {
    let response = browser_client()
        .get(url)
        .send()
        .map_err(|error| format!("Сетевая ошибка: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|error| format!("Не удалось прочитать ответ сервиса: {error}"))?;
    if !status.is_success() {
        return Err(format!("Сервис вернул ошибку {status}."));
    }
    Ok(body)
}

/// Загружает аудиоданные или обложку в память.
///
/// Используется чистый GET с браузерным `User-Agent` и без `Authorization`.
pub fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let response = browser_client()
        .get(url)
        .send()
        .map_err(|error| format!("Не удалось загрузить данные: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Сервер вернул ошибку {status}."));
    }
    response
        .bytes()
        .map(|bytes| bytes.to_vec())
        .map_err(|error| format!("Не удалось прочитать данные: {error}"))
}

/// Стабильный числовой идентификатор по строковому ключу.
pub fn stable_id(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let id = hasher.finish();
    if id == 0 {
        1
    } else {
        id
    }
}

/// Рекурсивно собирает пути к поддерживаемым аудиофайлам.
fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>, cancel: &AtomicBool) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // Недоступные подпапки пропускаем, чтобы одна ошибка не ломала всё сканирование.
        Err(_) => return,
    };

    for entry in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };

        if file_type.is_dir() {
            collect_audio_files(&path, out, cancel);
        } else if file_type.is_file() && is_supported_audio(&path) {
            out.push(path);
        }
    }
}

/// Проверяет расширение файла без учёта регистра.
fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let extension = extension.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&extension.as_str())
        })
        .unwrap_or(false)
}

/// Читает метаданные трека через `lofty`, подставляя запасные значения при ошибке.
fn read_track(path: PathBuf) -> Track {
    let fallback_title = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("Без названия")
        .to_string();

    let mut title = fallback_title;
    let mut artist = String::from("Неизвестный исполнитель");
    let mut duration_secs = 0;

    if let Ok(tagged_file) = lofty::read_from_path(&path) {
        duration_secs = tagged_file.properties().duration().as_secs();

        if let Some(tag) = tagged_file.primary_tag().or_else(|| tagged_file.first_tag()) {
            if let Some(value) = tag.title() {
                let value = value.trim();
                if !value.is_empty() {
                    title = value.to_string();
                }
            }

            if let Some(value) = tag.artist() {
                let value = value.trim();
                if !value.is_empty() {
                    artist = value.to_string();
                }
            }
        }
    }

    let id = stable_id(&path.to_string_lossy());

    Track {
        id,
        title,
        artist,
        duration_secs,
        path,
        url: None,
        provider: "local".to_string(),
        cover_url: None,
    }
}
