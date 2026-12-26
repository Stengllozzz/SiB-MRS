//! Базовые модели данных музыкального плеера.

use std::path::PathBuf;

/// Описание музыкального трека из любого источника.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Уникальный идентификатор трека в пределах источника.
    pub id: u64,
    /// Название композиции.
    pub title: String,
    /// Исполнитель.
    pub artist: String,
    /// Длительность в секундах (0, если метаданные недоступны).
    pub duration_secs: u64,
    /// Путь к локальному файлу (пустой для сетевых треков).
    pub path: PathBuf,
    /// Прямая HTTP-ссылка на аудиопоток для сетевых треков.
    pub url: Option<String>,
    /// Ключ источника: `local`, `yandex`, `vk` или `spotify`.
    pub provider: String,
    /// Ссылка на миниатюру обложки альбома (если доступна).
    pub cover_url: Option<String>,
}

impl Track {
    /// Проверяет, что это тот же трек (с учётом источника).
    pub fn same_as(&self, other: &Track) -> bool {
        self.provider == other.provider && self.id == other.id && self.path == other.path
    }
}

/// Описание плейлиста источника музыки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// Идентификатор плейлиста внутри источника.
    pub id: String,
    /// Название плейлиста.
    pub title: String,
    /// Количество треков (может быть приблизительным для онлайн-сервисов).
    pub track_count: usize,
}

/// Режим повтора воспроизведения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    /// Без повтора: список играет до конца и останавливается.
    #[default]
    Off,
    /// Повтор всех песен текущего списка по кругу.
    All,
    /// Повтор текущей песни.
    One,
}

/// Снимок состояния плеера, который аудиопоток передаёт интерфейсу.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerStatus {
    /// Текущий выбранный трек (даже если воспроизведение на паузе).
    pub current_track: Option<Track>,
    /// Позиция воспроизведения в секундах.
    pub position: f32,
    /// Громкость от 0.0 до 1.0.
    pub volume: f32,
    /// Идёт ли воспроизведение прямо сейчас.
    pub is_playing: bool,
}

impl Default for PlayerStatus {
    fn default() -> Self {
        Self {
            current_track: None,
            position: 0.0,
            volume: 0.8,
            is_playing: false,
        }
    }
}
