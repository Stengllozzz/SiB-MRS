//! Интеграция с системными медиа-кнопками и оверлеем ОС через `souvlaki`.
//!
//! На Windows `MediaControls::new` требует действительный HWND окна, поэтому
//! инициализация выполняется после его получения из `iced` (см. `App`).

use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition,
    PlatformConfig,
};
use tokio::sync::broadcast;

/// Менеджер системных медиа-контролов (SMTC в Windows, MPRIS в Linux).
pub struct MediaManager {
    controls: Option<MediaControls>,
    events: broadcast::Sender<MediaControlEvent>,
}

impl MediaManager {
    /// Создаёт менеджер без подключения к ОС; подключение выполняет [`Self::init`].
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(32);
        Self {
            controls: None,
            events,
        }
    }

    /// Подписывает UI на системные медиа-события.
    pub fn subscribe(&self) -> broadcast::Receiver<MediaControlEvent> {
        self.events.subscribe()
    }

    /// Инициализирует системный оверлей. На Windows `hwnd` обязателен.
    /// Возвращает `true`, если подключение удалось.
    pub fn init(&mut self, hwnd: Option<isize>) -> bool {
        if self.controls.is_some() {
            return true;
        }

        #[cfg(target_os = "windows")]
        let raw_hwnd: Option<*mut std::ffi::c_void> = match hwnd {
            Some(value) if value != 0 => Some(value as *mut std::ffi::c_void),
            _ => return false,
        };
        #[cfg(not(target_os = "windows"))]
        let raw_hwnd: Option<*mut std::ffi::c_void> = {
            let _ = hwnd;
            None
        };

        let config = PlatformConfig {
            display_name: "SiB-MRS",
            dbus_name: "io.github.sibmrs.player",
            hwnd: raw_hwnd,
        };

        let mut controls = match MediaControls::new(config) {
            Ok(controls) => controls,
            Err(error) => {
                eprintln!("Не удалось инициализировать системные медиа-контролы: {error:?}");
                return false;
            }
        };

        let sender = self.events.clone();
        if let Err(error) = controls.attach(move |event| {
            let _ = sender.send(event);
        }) {
            eprintln!("Не удалось подписаться на системные медиа-кнопки: {error:?}");
            return false;
        }

        self.controls = Some(controls);
        true
    }

    /// Обновляет метаданные трека в оверлее ОС.
    pub fn set_metadata(&mut self, title: &str, artist: &str, duration_secs: u64) {
        if let Some(controls) = self.controls.as_mut() {
            let _ = controls.set_metadata(MediaMetadata {
                title: Some(title),
                artist: Some(artist),
                album: None,
                cover_url: None,
                duration: Some(Duration::from_secs(duration_secs)),
            });
        }
    }

    /// Показывает статус «воспроизводится» с текущей позицией.
    pub fn set_playing(&mut self, position_secs: f32) {
        if let Some(controls) = self.controls.as_mut() {
            let _ = controls.set_playback(MediaPlayback::Playing {
                progress: Some(media_position(position_secs)),
            });
        }
    }

    /// Показывает статус «пауза» с текущей позицией.
    pub fn set_paused(&mut self, position_secs: f32) {
        if let Some(controls) = self.controls.as_mut() {
            let _ = controls.set_playback(MediaPlayback::Paused {
                progress: Some(media_position(position_secs)),
            });
        }
    }

    /// Показывает статус «остановлено».
    pub fn set_stopped(&mut self) {
        if let Some(controls) = self.controls.as_mut() {
            let _ = controls.set_playback(MediaPlayback::Stopped);
        }
    }

    /// Отключает обработчик событий и отпускает системные ресурсы.
    pub fn detach(&mut self) {
        self.controls = None;
    }
}

impl Default for MediaManager {
    fn default() -> Self {
        Self::new()
    }
}

fn media_position(position_secs: f32) -> MediaPosition {
    let secs = if position_secs.is_finite() && position_secs > 0.0 {
        (position_secs as f64).min(86_400.0 * 365.0)
    } else {
        0.0
    };
    MediaPosition(Duration::from_secs_f64(secs))
}
