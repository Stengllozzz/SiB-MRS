//! Лёгкий фоновый менеджер Discord Rich Presence.
//!
//! Работает в отдельном потоке и никогда не паникует, если Discord не запущен
//! или соединение оборвалось: ошибки IPC игнорируются, а подключение
//! периодически повторяется, пока трек воспроизводится.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use discord_rich_presence::activity::{Activity, ActivityType, Assets, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

/// Идентификатор приложения Discord по умолчанию.
/// Его можно переопределить переменной окружения `SIB_MRS_DISCORD_CLIENT_ID`.
pub const DEFAULT_DISCORD_CLIENT_ID: &str = "1584115416429760614";
/// Переменная окружения с пользовательским Application ID Discord.
const CLIENT_ID_ENV: &str = "SIB_MRS_DISCORD_CLIENT_ID";
/// Минимальный интервал между попытками подключиться к Discord.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Ожидание команд, когда нет необходимости немедленно переподключаться.
const IDLE_WAIT: Duration = Duration::from_secs(30);
/// Ожидание, пока активность ожидает подключения к Discord.
const RETRY_WAIT: Duration = Duration::from_secs(2);

/// Данные активности, которые нужно показать в Discord.
#[derive(Debug, Clone)]
struct Presence {
    title: String,
    artist: String,
    start: i64,
    end: i64,
    cover_url: Option<String>,
}

enum DiscordCommand {
    Update(Presence),
    Clear,
    SetEnabled(bool),
    Shutdown,
}

/// Публичный дескриптор фонового менеджера Discord RPC.
pub struct DiscordManager {
    tx: Option<Sender<DiscordCommand>>,
    join: Option<JoinHandle<()>>,
}

impl DiscordManager {
    /// Запускает фоновый поток. При `enabled == false` он не подключается к Discord.
    pub fn new(enabled: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("sib-mrs-discord".to_string())
            .spawn(move || discord_worker(rx, enabled))
        {
            Ok(join) => Self {
                tx: Some(tx),
                join: Some(join),
            },
            Err(error) => {
                eprintln!("Не удалось запустить фоновый поток Discord RPC: {error}");
                Self {
                    tx: None,
                    join: None,
                }
            }
        }
    }

    /// Включает или выключает отображение статуса.
    pub fn set_enabled(&self, enabled: bool) {
        self.send(DiscordCommand::SetEnabled(enabled));
    }

    /// Показывает воспроизводимый трек с таймером от текущей позиции до конца.
    pub fn set_playing(
        &self,
        title: &str,
        artist: &str,
        duration_secs: u64,
        position_secs: f32,
        cover_url: Option<&str>,
    ) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        let position = if position_secs.is_finite() && position_secs > 0.0 {
            position_secs as i64
        } else {
            0
        };
        let start = now.saturating_sub(position);
        let duration = duration_secs.min(i64::MAX as u64) as i64;
        let end = start.saturating_add(duration.max(1));
        self.send(DiscordCommand::Update(Presence {
            title: title.to_string(),
            artist: artist.to_string(),
            start,
            end,
            cover_url: cover_url
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_string),
        }));
    }

    /// Убирает активность из профиля Discord (пауза, остановка, отключение настройки).
    pub fn clear(&self) {
        self.send(DiscordCommand::Clear);
    }

    /// Отправляет команду завершения и дожидается очистки активности.
    pub fn shutdown(&mut self) {
        self.send(DiscordCommand::Shutdown);
        self.tx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    fn send(&self, command: DiscordCommand) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(command);
        }
    }
}

impl Drop for DiscordManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn client_id() -> String {
    std::env::var(CLIENT_ID_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DISCORD_CLIENT_ID.to_string())
}

fn discord_worker(rx: Receiver<DiscordCommand>, initial_enabled: bool) {
    let mut enabled = initial_enabled;
    let mut client: Option<DiscordIpcClient> = None;
    let mut desired: Option<Presence> = None;
    let mut pending_update = false;
    let mut last_attempt: Option<Instant> = None;

    loop {
        let wait = if enabled && pending_update && desired.is_some() && client.is_none() {
            RETRY_WAIT
        } else {
            IDLE_WAIT
        };

        match rx.recv_timeout(wait) {
            Ok(DiscordCommand::Update(presence)) => {
                desired = Some(presence);
                pending_update = true;
                if enabled {
                    let applied = apply_presence(&mut client, desired.as_ref(), &mut last_attempt);
                    pending_update = !applied;
                }
            }
            Ok(DiscordCommand::Clear) => {
                desired = None;
                pending_update = false;
                clear_remote(&mut client);
            }
            Ok(DiscordCommand::SetEnabled(value)) => {
                enabled = value;
                if enabled {
                    pending_update = desired.is_some();
                    last_attempt = None;
                    if pending_update {
                        let applied = apply_presence(&mut client, desired.as_ref(), &mut last_attempt);
                        pending_update = !applied;
                    }
                } else {
                    pending_update = false;
                    clear_remote(&mut client);
                    if let Some(mut old_client) = client.take() {
                        let _ = old_client.close();
                    }
                }
            }
            Ok(DiscordCommand::Shutdown) => {
                clear_remote(&mut client);
                if let Some(mut old_client) = client.take() {
                    let _ = old_client.close();
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if enabled && pending_update && desired.is_some() {
                    let applied = apply_presence(&mut client, desired.as_ref(), &mut last_attempt);
                    pending_update = !applied;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                clear_remote(&mut client);
                if let Some(mut old_client) = client.take() {
                    let _ = old_client.close();
                }
                break;
            }
        }
    }
}

/// Пытается подключиться (с троттлингом) и отправить активность. `true` — успешно.
fn apply_presence(
    client: &mut Option<DiscordIpcClient>,
    presence: Option<&Presence>,
    last_attempt: &mut Option<Instant>,
) -> bool {
    let Some(presence) = presence else {
        return false;
    };

    if client.is_none() {
        if last_attempt.is_some_and(|attempt| attempt.elapsed() < RETRY_INTERVAL) {
            return false;
        }
        *last_attempt = Some(Instant::now());
        let mut fresh = match DiscordIpcClient::new(&client_id()) {
            Ok(fresh) => fresh,
            Err(_) => return false,
        };
        if fresh.connect().is_err() {
            return false;
        }
        *client = Some(fresh);
    }

    // Если у трека есть HTTPS-обложка, показываем её; иначе — загруженный ассет «logo».
    let large_image = presence
        .cover_url
        .as_deref()
        .filter(|url| url.starts_with("https://"))
        .unwrap_or("logo");

    let activity = Activity::new()
        .activity_type(ActivityType::Listening)
        .details(&presence.title)
        .state(&presence.artist)
        .assets(Assets::new().large_image(large_image).large_text("SiB-MRS"))
        .timestamps(Timestamps::new().start(presence.start).end(presence.end));

    let success = match client.as_mut() {
        Some(active_client) => active_client.set_activity(activity).is_ok(),
        None => false,
    };
    if !success {
        if let Some(mut old_client) = client.take() {
            let _ = old_client.close();
        }
    }
    success
}

fn clear_remote(client: &mut Option<DiscordIpcClient>) {
    let failed = match client.as_mut() {
        Some(active_client) => active_client.clear_activity().is_err(),
        None => false,
    };
    if failed {
        if let Some(mut old_client) = client.take() {
            let _ = old_client.close();
        }
    }
}
