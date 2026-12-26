//! Аудиодвижок плеера.
//!
//! Воспроизведение работает в отдельном фоновом потоке и общается с интерфейсом
//! через стандартные каналы [`std::sync::mpsc`]. Сетевая загрузка и декодирование
//! выполняются в отдельных потоках, чтобы интерфейс не блокировался, а быстрые
//! переключения треков объединялись дебаунсом.

use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rodio::source::SeekError;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};

use crate::cache;
use crate::models::{PlayerStatus, RepeatMode, Track};
use crate::providers;

/// Интервал обновления состояния во время воспроизведения.
const PLAYING_TICK: Duration = Duration::from_millis(100);
/// Интервал обновления состояния в простое (не чаще 4 раз в секунду).
const IDLE_TICK: Duration = Duration::from_millis(250);
/// Громкость по умолчанию (80 %).
const DEFAULT_VOLUME: f32 = 0.8;
/// Максимальное число сегментов HLS, скачиваемых в один буфер.
const MAX_HLS_SEGMENTS: usize = 256;
/// Задержка дебаунса при быстром переключении треков.
const DEBOUNCE_DELAY: Duration = Duration::from_millis(700);
/// Сколько первых сегментов HLS скачивается до старта воспроизведения (~15 сек).
const HLS_INITIAL_SEGMENTS: usize = 3;
/// Период пробуждения ожидающих потоков для проверки токена отмены.
const WAIT_TICK: Duration = Duration::from_millis(50);
/// Текст ошибки, когда загрузка трека отменена.
const CANCELLED_MESSAGE: &str = "Загрузка трека отменена.";

/// Токен отмены загрузки конкретного трека.
type CancelToken = Arc<AtomicBool>;

/// Проверяет, запрошена ли отмена загрузки.
fn cancelled(token: &CancelToken) -> bool {
    token.load(Ordering::SeqCst)
}

/// Запрашивает отмену загрузки.
fn cancel(token: &CancelToken) {
    token.store(true, Ordering::SeqCst);
}

/// Команды, которые интерфейс отправляет аудиопотоку.
#[derive(Debug)]
pub enum AudioCommand {
    /// Заменить текущий плейлист (используется для Next/Prev).
    SetPlaylist(Vec<Track>),
    /// Воспроизвести трек (с дебаунсом при быстром переключении).
    Play(Track),
    /// Заранее загрузить первые сегменты следующего трека в кэш.
    Prefetch(Track),
    /// Переключить воспроизведение/паузу.
    TogglePause,
    /// Включить или выключить случайный порядок воспроизведения.
    SetShuffle(bool),
    /// Установить режим повтора.
    SetRepeatMode(RepeatMode),
    /// Перейти к следующему треку.
    Next,
    /// Перейти к предыдущему треку.
    Prev,
    /// Перемотать на позицию в секундах.
    Seek(f32),
    /// Установить громкость от 0.0 до 1.0.
    SetVolume(f32),
    /// Включить/выключить дисковый кэш аудио и задать лимит в мегабайтах.
    SetCacheSettings {
        enabled: bool,
        limit_mb: u64,
    },
}

/// События, которые аудиопоток отправляет интерфейсу.
#[derive(Debug)]
pub enum AudioEvent {
    /// Актуальное состояние плеера.
    Status(PlayerStatus),
    /// Индекс следующего трека с учётом Shuffle и RepeatMode.
    Upcoming(Option<usize>),
    /// Текст ошибки для показа пользователю.
    Error(String),
}

/// Каналы для связи интерфейса с аудиопотоком.
pub struct AudioHandle {
    /// Отправка команд аудиопотоку.
    pub commands: Sender<AudioCommand>,
    /// Получение событий от аудиопотока.
    pub events: Receiver<AudioEvent>,
}

/// Внутреннее событие цикла аудиопотока (команда UI или результат загрузчика).
enum LoopEvent {
    Command(AudioCommand),
    PlayReady {
        load_id: u64,
        result: Result<LoadedAudio, String>,
    },
    PrefetchReady {
        request_id: u64,
        result: Result<PrefetchedTrack, String>,
    },
}

/// Запускает фоновый аудиопоток и возвращает каналы для общения с ним.
pub fn spawn_audio() -> AudioHandle {
    let (command_tx, command_rx) = mpsc::channel::<AudioCommand>();
    let (event_tx, event_rx) = mpsc::channel::<AudioEvent>();
    let (loop_tx, loop_rx) = mpsc::channel::<LoopEvent>();

    // Перенаправляем команды UI в общий цикл событий аудиопотока.
    let forward_tx = loop_tx.clone();
    if let Err(error) = thread::Builder::new()
        .name("rust-music-player-commands".to_string())
        .spawn(move || {
            while let Ok(command) = command_rx.recv() {
                if forward_tx.send(LoopEvent::Command(command)).is_err() {
                    break;
                }
            }
        })
    {
        eprintln!("Не удалось запустить поток команд аудиоплеера: {error}");
    }

    if let Err(error) = thread::Builder::new()
        .name("rust-music-player-audio".to_string())
        .spawn(move || audio_loop(loop_rx, loop_tx, event_tx))
    {
        // Поток не запустился: канал команд закроется, UI покажет ошибку.
        eprintln!("Не удалось запустить аудиопоток: {error}");
    }

    AudioHandle {
        commands: command_tx,
        events: event_rx,
    }
}

/// Основной цикл фонового аудиопотока.
fn audio_loop(
    commands: Receiver<LoopEvent>,
    internal_tx: Sender<LoopEvent>,
    events: Sender<AudioEvent>,
) {
    let (stream, stream_handle) = match OutputStream::try_default() {
        Ok(pair) => pair,
        Err(error) => {
            let _ = events.send(AudioEvent::Error(format!(
                "Не удалось открыть аудиоустройство: {error}"
            )));
            drain_events(commands);
            return;
        }
    };

    let sink = match Sink::try_new(&stream_handle) {
        Ok(sink) => sink,
        Err(error) => {
            let _ = events.send(AudioEvent::Error(format!(
                "Не удалось создать аудиопоток: {error}"
            )));
            drain_events(commands);
            return;
        }
    };
    sink.set_volume(DEFAULT_VOLUME);

    let mut worker = AudioWorker {
        _stream: stream,
        stream_handle,
        sink,
        internal_tx,
        playlist: Vec::new(),
        current_index: None,
        current_track: None,
        upcoming_index: None,
        volume: DEFAULT_VOLUME,
        shuffle: false,
        repeat_mode: RepeatMode::Off,
        shuffle_order: Vec::new(),
        shuffle_pos: None,
        rng_state: seed_rng(),
        track_cancel: Arc::new(AtomicBool::new(false)),
        pending_play: None,
        active_load: None,
        playback_started: false,
        load_seq: 0,
        prefetch_seq: 0,
        prefetch_cache: None,
        active_prefetch: None,
        cache_enabled: true,
        cache_limit_mb: 1024,
    };

    // Сразу сообщаем UI начальное состояние (в том числе громкость).
    worker.emit_status(&events);
    let _ = events.send(AudioEvent::Upcoming(None));

    loop {
        let timeout = worker.next_timeout();

        match commands.recv_timeout(timeout) {
            Ok(event) => {
                worker.handle_loop_event(event, &events);
                // Забираем все накопившиеся события, чтобы не отставать от UI.
                loop {
                    match commands.try_recv() {
                        Ok(next_event) => worker.handle_loop_event(next_event, &events),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        worker.advance(&events);
        worker.emit_status(&events);
    }
}

/// Ожидает закрытия канала событий, если аудиоустройство недоступно.
fn drain_events(events: Receiver<LoopEvent>) {
    while events.recv().is_ok() {}
}

/// Источник звука: локальный файл, скачанный поток или прогрессивный HLS.
enum PlaybackSource {
    Local(Decoder<BufReader<File>>),
    Remote(Decoder<Cursor<Vec<u8>>>),
    Hls(Decoder<StreamingBuffer>),
}

impl Iterator for PlaybackSource {
    type Item = i16;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            PlaybackSource::Local(decoder) => decoder.next(),
            PlaybackSource::Remote(decoder) => decoder.next(),
            PlaybackSource::Hls(decoder) => decoder.next(),
        }
    }
}

impl Source for PlaybackSource {
    fn current_frame_len(&self) -> Option<usize> {
        match self {
            PlaybackSource::Local(decoder) => decoder.current_frame_len(),
            PlaybackSource::Remote(decoder) => decoder.current_frame_len(),
            PlaybackSource::Hls(decoder) => decoder.current_frame_len(),
        }
    }

    fn channels(&self) -> u16 {
        match self {
            PlaybackSource::Local(decoder) => decoder.channels(),
            PlaybackSource::Remote(decoder) => decoder.channels(),
            PlaybackSource::Hls(decoder) => decoder.channels(),
        }
    }

    fn sample_rate(&self) -> u32 {
        match self {
            PlaybackSource::Local(decoder) => decoder.sample_rate(),
            PlaybackSource::Remote(decoder) => decoder.sample_rate(),
            PlaybackSource::Hls(decoder) => decoder.sample_rate(),
        }
    }

    fn total_duration(&self) -> Option<Duration> {
        match self {
            PlaybackSource::Local(decoder) => decoder.total_duration(),
            PlaybackSource::Remote(decoder) => decoder.total_duration(),
            PlaybackSource::Hls(decoder) => decoder.total_duration(),
        }
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        match self {
            PlaybackSource::Local(decoder) => decoder.try_seek(pos),
            PlaybackSource::Remote(decoder) => decoder.try_seek(pos),
            PlaybackSource::Hls(decoder) => decoder.try_seek(pos),
        }
    }
}

/// Состояние общего буфера прогрессивной загрузки HLS.
struct StreamState {
    /// Уже скачанные и склеенные байты init-сегмента и медиасегментов.
    data: Vec<u8>,
    /// Текущая позиция чтения/перемотки.
    position: u64,
    /// Все ли сегменты плейлиста загружены.
    finished: bool,
    /// Ошибка загрузки сегмента, если она произошла.
    error: Option<String>,
}

/// Потоковый буфер (`Read + Seek`) для прогрессивного воспроизведения HLS.
///
/// Буфер начинает отдавать данные сразу после загрузки init-сегмента и первых
/// сегментов, а остальные сегменты докачиваются в фоновом потоке. Если декодер
/// догоняет загрузчик, чтение ждёт поступления следующих данных. Токен отмены
/// позволяет мгновенно прервать цикл скачивания сегментов при смене трека.
struct StreamingBuffer {
    shared: Arc<(Mutex<StreamState>, Condvar)>,
    cancel: CancelToken,
}

impl StreamingBuffer {
    /// Создаёт буфер с уже загруженным префиксом и запускает докачку остатка.
    fn new(
        initial_bytes: Vec<u8>,
        segments: Vec<String>,
        prefetched_segments: usize,
        cancel: CancelToken,
        cache_target: Option<(Track, u64)>,
    ) -> Self {
        let total = segments.len();
        let prefetched = prefetched_segments.min(total);
        let finished = prefetched >= total;

        // Если все сегменты уже были предзагружены, сразу сохраняем готовый трек.
        if finished && !cancelled(&cancel) {
            if let Some((track, limit_mb)) = &cache_target {
                cache::save_audio_cache(track, &initial_bytes, *limit_mb);
            }
        }

        let shared = Arc::new((
            Mutex::new(StreamState {
                data: initial_bytes,
                position: 0,
                finished,
                error: None,
            }),
            Condvar::new(),
        ));

        if !finished && !cancelled(&cancel) {
            let remaining: Vec<String> = segments.into_iter().skip(prefetched).collect();
            let shared_for_thread = Arc::clone(&shared);
            let token_for_thread = Arc::clone(&cancel);
            let spawn_result = thread::Builder::new()
                .name("rust-music-player-hls".to_string())
                .spawn(move || {
                    stream_hls_segments(
                        shared_for_thread,
                        remaining,
                        token_for_thread,
                        cache_target,
                    )
                });
            if let Err(error) = spawn_result {
                let (lock, condvar) = &*shared;
                let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
                state.error = Some(format!("Не удалось запустить загрузчик HLS: {error}"));
                state.finished = true;
                condvar.notify_all();
            }
        }

        Self { shared, cancel }
    }
}

/// Фоновая докачка HLS-сегментов в [`StreamingBuffer`].
fn stream_hls_segments(
    shared: Arc<(Mutex<StreamState>, Condvar)>,
    segments: Vec<String>,
    cancel: CancelToken,
    cache_target: Option<(Track, u64)>,
) {
    for segment in segments {
        if cancelled(&cancel) {
            break;
        }
        match providers::fetch_bytes(&segment) {
            Ok(bytes) => {
                if cancelled(&cancel) {
                    break;
                }
                let (lock, condvar) = &*shared;
                let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
                state.data.extend_from_slice(&bytes);
                condvar.notify_all();
            }
            Err(error) => {
                if cancelled(&cancel) {
                    break;
                }
                let (lock, _) = &*shared;
                let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
                state.error = Some(format!("Не удалось загрузить сегмент HLS: {error}"));
                break;
            }
        }
    }

    let cached_audio = {
        let (lock, condvar) = &*shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        state.finished = true;
        condvar.notify_all();
        // Сохраняем на диск только полностью успешно загруженный и не отменённый поток.
        match cache_target {
            Some((track, limit_mb))
                if state.error.is_none() && !cancelled(&cancel) && !state.data.is_empty() =>
            {
                Some((track, limit_mb, state.data.clone()))
            }
            _ => None,
        }
    };
    if let Some((track, limit_mb, data)) = cached_audio {
        cache::save_audio_cache(&track, &data, limit_mb);
    }
}

impl Read for StreamingBuffer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let (lock, condvar) = &*self.shared;
        loop {
            let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            if state.position < state.data.len() as u64 {
                let start = state.position as usize;
                let count = (state.data.len() - start).min(buf.len());
                buf[..count].copy_from_slice(&state.data[start..start + count]);
                state.position = (start + count) as u64;
                return Ok(count);
            }
            if cancelled(&self.cancel) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    CANCELLED_MESSAGE,
                ));
            }
            if let Some(error) = &state.error {
                return Err(io::Error::new(io::ErrorKind::Other, error.clone()));
            }
            if state.finished {
                return Ok(0);
            }
            state = match condvar.wait_timeout(state, WAIT_TICK) {
                Ok((guard, _)) => guard,
                Err(poison) => poison.into_inner().0,
            };
        }
    }
}

impl Seek for StreamingBuffer {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let (lock, condvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poison| poison.into_inner());

        let target = match style {
            SeekFrom::Start(offset) => i64::try_from(offset).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "Слишком большая позиция перемотки.")
            })?,
            SeekFrom::Current(delta) => (state.position as i64).saturating_add(delta),
            SeekFrom::End(delta) => loop {
                if cancelled(&self.cancel) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        CANCELLED_MESSAGE,
                    ));
                }
                if let Some(error) = &state.error {
                    return Err(io::Error::new(io::ErrorKind::Other, error.clone()));
                }
                if state.finished {
                    break (state.data.len() as i64).saturating_add(delta);
                }
                state = match condvar.wait_timeout(state, WAIT_TICK) {
                    Ok((guard, _)) => guard,
                    Err(poison) => poison.into_inner().0,
                };
            },
        };

        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Отрицательная позиция перемотки.",
            ));
        }
        let target = target as u64;

        loop {
            if target <= state.data.len() as u64 {
                state.position = target;
                return Ok(target);
            }
            if cancelled(&self.cancel) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    CANCELLED_MESSAGE,
                ));
            }
            if let Some(error) = &state.error {
                return Err(io::Error::new(io::ErrorKind::Other, error.clone()));
            }
            if state.finished {
                state.position = state.data.len() as u64;
                return Ok(state.position);
            }
            state = match condvar.wait_timeout(state, WAIT_TICK) {
                Ok((guard, _)) => guard,
                Err(poison) => poison.into_inner().0,
            };
        }
    }
}

/// Описание HLS-потока: init-сегмент и список медиасегментов.
struct HlsPlan {
    segments: Vec<String>,
    init: Option<String>,
}

/// Заранее загруженный префикс трека, лежащий в кэше предзагрузки.
enum PrefetchPayload {
    Hls {
        segments: Vec<String>,
        initial_bytes: Vec<u8>,
        prefetched_segments: usize,
    },
    Direct(Vec<u8>),
}

/// Запись кэша предзагрузки (хранится только для одного следующего трека).
struct PrefetchCacheEntry {
    track: Track,
    /// Уже разрешённая прямая ссылка на поток (чтобы старт из кэша был мгновенным).
    resolved_url: Option<String>,
    payload: PrefetchPayload,
}

/// Результат фоновой предзагрузки трека.
struct PrefetchedTrack {
    resolved_url: Option<String>,
    payload: PrefetchPayload,
}

/// Активная фоновая предзагрузка следующего трека.
struct ActivePrefetch {
    request_id: u64,
    track: Track,
    token: CancelToken,
}

/// Ожидание дебаунса перед запуском загрузки выбранного трека.
struct PendingPlay {
    track: Track,
    deadline: Instant,
    token: CancelToken,
}

/// Активная загрузка выбранного трека в фоновом потоке.
struct ActiveLoad {
    load_id: u64,
    token: CancelToken,
}

/// Результат фоновой загрузки трека, готовый для декодирования.
enum LoadedAudio {
    Local(Track),
    Direct(Vec<u8>),
    Hls(StreamingBuffer),
}

/// Проверяет, является ли ссылка HLS-плейлистом (`.m3u8`).
fn is_hls_url(url: &str) -> bool {
    url.to_ascii_lowercase().contains(".m3u8")
}

/// Загружает HLS-плейлист и возвращает план сегментов с проверкой отмены.
fn resolve_hls_plan(playlist_url: &str, cancel: &CancelToken) -> Result<HlsPlan, String> {
    if cancelled(cancel) {
        return Err(CANCELLED_MESSAGE.to_string());
    }
    let playlist = providers::http_get_text(playlist_url)?;
    if cancelled(cancel) {
        return Err(CANCELLED_MESSAGE.to_string());
    }
    // Мастер-плейлист указывает на медиаплейлист с максимальным битрейтом.
    let (media_url, media_playlist) = resolve_hls_media_playlist(playlist_url, &playlist, 0)?;

    let mut segments = hls_segments(&media_url, &media_playlist);
    let init = hls_init_segment(&media_url, &media_playlist);
    if segments.is_empty() {
        return Err("HLS-плейлист не содержит ссылок на сегменты.".to_string());
    }
    segments.truncate(MAX_HLS_SEGMENTS);
    Ok(HlsPlan { segments, init })
}

/// Скачивает init-сегмент и первые медиасегменты HLS для быстрого старта.
fn fetch_hls_initial(
    segments: &[String],
    init: Option<&str>,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, usize), String> {
    let mut bytes = Vec::new();

    if let Some(init_url) = init {
        if cancelled(cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        let part = providers::fetch_bytes(init_url)?;
        if cancelled(cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        bytes.extend_from_slice(&part);
    }

    let initial_count = segments.len().min(HLS_INITIAL_SEGMENTS);
    for segment in segments.iter().take(initial_count) {
        if cancelled(cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        let part = providers::fetch_bytes(segment)?;
        if cancelled(cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        bytes.extend_from_slice(&part);
    }

    if bytes.is_empty() {
        return Err("HLS-сегменты не содержат аудиоданных.".to_string());
    }
    Ok((bytes, initial_count))
}

/// Создаёт прогрессивный HLS-буфер из кэша предзагрузки или с нуля.
fn build_hls_buffer(
    url: &str,
    cancel: &CancelToken,
    prefetched: Option<(Vec<String>, Vec<u8>, usize)>,
    cache_target: Option<(Track, u64)>,
) -> Result<StreamingBuffer, String> {
    let (segments, initial_bytes, prefetched_segments) = match prefetched {
        Some((segments, initial_bytes, prefetched_segments)) => {
            (segments, initial_bytes, prefetched_segments)
        }
        None => {
            let plan = resolve_hls_plan(url, cancel)?;
            let (initial_bytes, prefetched_segments) =
                fetch_hls_initial(&plan.segments, plan.init.as_deref(), cancel)?;
            (plan.segments, initial_bytes, prefetched_segments)
        }
    };
    Ok(StreamingBuffer::new(
        initial_bytes,
        segments,
        prefetched_segments,
        Arc::clone(cancel),
        cache_target,
    ))
}

/// Загружает трек в фоновом потоке: локальный путь, дисковый кэш, прямой поток или HLS.
fn load_track_audio(
    mut track: Track,
    prefetched: Option<PrefetchPayload>,
    cancel: CancelToken,
    cache_enabled: bool,
    cache_limit_mb: u64,
) -> Result<LoadedAudio, String> {
    if cancelled(&cancel) {
        return Err(CANCELLED_MESSAGE.to_string());
    }

    // Прослушанный сетевой трек уже на диске — запускаем его без обращения к API.
    if cache_enabled && track.provider != "local" {
        if let Some(bytes) = cache::load_audio_cache(&track) {
            return Ok(LoadedAudio::Direct(bytes));
        }
    }

    // Для онлайн-источников сначала получаем прямую ссылку на поток.
    if track.url.is_none() && track.provider != "local" {
        let provider = providers::provider_from_config(&track.provider)?;
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        track.url = Some(provider.resolve_stream_url(&track)?);
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
    }

    match track.url.as_deref() {
        Some(url) if is_hls_url(url) => {
            let cached = match prefetched {
                Some(PrefetchPayload::Hls {
                    segments,
                    initial_bytes,
                    prefetched_segments,
                }) => Some((segments, initial_bytes, prefetched_segments)),
                _ => None,
            };
            let cache_target = cache_enabled
                .then(|| (track.clone(), cache_limit_mb.max(1)));
            let buffer = build_hls_buffer(url, &cancel, cached, cache_target)?;
            if cancelled(&cancel) {
                return Err(CANCELLED_MESSAGE.to_string());
            }
            Ok(LoadedAudio::Hls(buffer))
        }
        Some(url) => {
            let bytes = match prefetched {
                Some(PrefetchPayload::Direct(bytes)) => bytes,
                _ => {
                    if cancelled(&cancel) {
                        return Err(CANCELLED_MESSAGE.to_string());
                    }
                    let bytes = providers::fetch_bytes(url)?;
                    if cancelled(&cancel) {
                        return Err(CANCELLED_MESSAGE.to_string());
                    }
                    bytes
                }
            };
            if cancelled(&cancel) {
                return Err(CANCELLED_MESSAGE.to_string());
            }
            // Полностью скачанный сетевой трек сохраняем для мгновенного повтора.
            if cache_enabled && track.provider != "local" {
                cache::save_audio_cache(&track, &bytes, cache_limit_mb.max(1));
            }
            Ok(LoadedAudio::Direct(bytes))
        }
        None => Ok(LoadedAudio::Local(track)),
    }
}

/// Фоновая предзагрузка первых сегментов следующего трека.
fn prefetch_track(
    mut track: Track,
    cancel: CancelToken,
) -> Result<PrefetchedTrack, String> {
    if cancelled(&cancel) {
        return Err(CANCELLED_MESSAGE.to_string());
    }

    if track.url.is_none() && track.provider != "local" {
        let provider = providers::provider_from_config(&track.provider)?;
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        track.url = Some(provider.resolve_stream_url(&track)?);
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
    }

    let resolved_url = track.url.clone();
    let url = track
        .url
        .as_deref()
        .ok_or_else(|| "У трека нет ссылки на аудиопоток для предзагрузки.".to_string())?;

    let payload = if is_hls_url(url) {
        let plan = resolve_hls_plan(url, &cancel)?;
        let (initial_bytes, prefetched_segments) =
            fetch_hls_initial(&plan.segments, plan.init.as_deref(), &cancel)?;
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        PrefetchPayload::Hls {
            segments: plan.segments,
            initial_bytes,
            prefetched_segments,
        }
    } else {
        let bytes = providers::fetch_bytes(url)?;
        if cancelled(&cancel) {
            return Err(CANCELLED_MESSAGE.to_string());
        }
        PrefetchPayload::Direct(bytes)
    };

    Ok(PrefetchedTrack {
        resolved_url,
        payload,
    })
}

/// Спускается по мастер-плейлисту HLS к медиаплейлисту с сегментами.
///
/// Если вложенных вариантов нет, возвращает переданный плейлист как есть.
fn resolve_hls_media_playlist(
    playlist_url: &str,
    playlist: &str,
    depth: usize,
) -> Result<(String, String), String> {
    let variants = hls_variant_urls(playlist_url, playlist);
    if variants.is_empty() {
        return Ok((playlist_url.to_string(), playlist.to_string()));
    }
    if depth >= 2 {
        return Err("HLS-плейлист содержит слишком много вложенных уровней.".to_string());
    }

    // Варианты отсортированы по возрастанию BANDWIDTH — берём лучший.
    let variant_url = variants
        .last()
        .cloned()
        .ok_or_else(|| "Не удалось выбрать вариант HLS-потока.".to_string())?;
    let variant_playlist = providers::http_get_text(&variant_url)?;
    resolve_hls_media_playlist(&variant_url, &variant_playlist, depth + 1)
}

/// Возвращает URL вариантов мультибитрейтного HLS-плейлиста по BANDWIDTH.
fn hls_variant_urls(playlist_url: &str, playlist: &str) -> Vec<String> {
    let mut variants: Vec<(u64, String)> = Vec::new();
    let mut in_variant = false;
    let mut bandwidth = 0_u64;

    for line in playlist.lines().map(str::trim) {
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            in_variant = true;
            bandwidth = hls_attr_value(attrs, "BANDWIDTH")
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
        } else if !line.is_empty() && !line.starts_with('#') && in_variant {
            variants.push((bandwidth, resolve_hls_url(playlist_url, line)));
            in_variant = false;
        }
    }

    variants.sort_by_key(|(bandwidth, _)| *bandwidth);
    variants.into_iter().map(|(_, url)| url).collect()
}

/// Возвращает URL init-сегмента из тега `#EXT-X-MAP`, если он есть.
fn hls_init_segment(playlist_url: &str, playlist: &str) -> Option<String> {
    playlist.lines().find_map(|line| {
        let attrs = line.trim().strip_prefix("#EXT-X-MAP:")?;
        let uri = hls_attr_value(attrs, "URI")?;
        (!uri.is_empty()).then(|| resolve_hls_url(playlist_url, uri))
    })
}

/// Ищет значение атрибута в строке параметров HLS-тега (`KEY=VALUE,...`).
fn hls_attr_value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    attrs.split(',').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim() == name).then(|| value.trim().trim_matches('"'))
    })
}

/// Извлекает ссылки на сегменты из текста HLS-плейлиста.
///
/// Строки, начинающиеся с `#`, являются тегами и пропускаются. Относительные
/// пути дополняются базовым URL плейлиста.
fn hls_segments(playlist_url: &str, playlist: &str) -> Vec<String> {
    playlist
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| resolve_hls_url(playlist_url, line))
        .collect()
}

/// Дополняет относительную ссылку из HLS-плейлиста базовым URL.
fn resolve_hls_url(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return reference.to_string();
    }
    if let Some(rest) = reference.strip_prefix("//") {
        let scheme = base.split("://").next().unwrap_or("https");
        return format!("{scheme}://{rest}");
    }

    // Отделяем схему, хост и путь базового URL плейлиста.
    let (scheme, rest) = match base.split_once("://") {
        Some(pair) => pair,
        None => return reference.to_string(),
    };
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    let path_only = path.split(['?', '#']).next().unwrap_or("/");

    if let Some(absolute) = reference.strip_prefix('/') {
        return format!("{scheme}://{host}/{absolute}");
    }

    let base_dir = match path_only.rfind('/') {
        Some(index) => &path_only[..=index],
        None => "/",
    };
    format!("{scheme}://{host}{base_dir}{reference}")
}

/// Состояние фонового аудиопотока.
struct AudioWorker {
    /// Поток вывода звука должен жить всё время работы плеера.
    _stream: OutputStream,
    /// Позволяет создавать новые [`Sink`] для каждого трека.
    stream_handle: OutputStreamHandle,
    /// Текущая очередь воспроизведения.
    sink: Sink,
    /// Канал для получения результатов фоновых загрузчиков.
    internal_tx: Sender<LoopEvent>,
    /// Плейлист, по которому работают команды Next/Prev.
    playlist: Vec<Track>,
    /// Индекс текущего трека в плейлисте, если он там есть.
    current_index: Option<usize>,
    /// Текущий выбранный трек.
    current_track: Option<Track>,
    /// Индекс следующего трека (с учётом Shuffle и RepeatMode).
    upcoming_index: Option<usize>,
    /// Текущая громкость от 0.0 до 1.0.
    volume: f32,
    /// Включён ли случайный порядок воспроизведения.
    shuffle: bool,
    /// Текущий режим повтора.
    repeat_mode: RepeatMode,
    /// Перемешанный порядок индексов плейлиста.
    shuffle_order: Vec<usize>,
    /// Позиция текущего трека в перемешанном порядке.
    shuffle_pos: Option<usize>,
    /// Состояние генератора случайных чисел для перемешивания.
    rng_state: u64,
    /// Токен отмены текущего выбора/загрузки/воспроизведения.
    track_cancel: CancelToken,
    /// Ожидание дебаунса перед загрузкой выбранного трека.
    pending_play: Option<PendingPlay>,
    /// Активная загрузка трека (после дебаунса или при естественном переходе).
    active_load: Option<ActiveLoad>,
    /// Реально ли сейчас запущен звук для текущего трека.
    playback_started: bool,
    /// Счётчик идентификаторов загрузок для отбрасывания устаревших результатов.
    load_seq: u64,
    /// Счётчик идентификаторов предзагрузок.
    prefetch_seq: u64,
    /// Кэш предзагрузки (не более одного следующего трека).
    prefetch_cache: Option<PrefetchCacheEntry>,
    /// Активная фоновая предзагрузка.
    active_prefetch: Option<ActivePrefetch>,
    /// Включено ли сохранение прослушанных треков на диск.
    cache_enabled: bool,
    /// Лимит дискового кэша аудио в мегабайтах.
    cache_limit_mb: u64,
}

/// Начальное ненулевое зерно генератора случайных чисел.
fn seed_rng() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1
}

/// Простой генератор xorshift64 для случайного порядка треков.
fn next_random(state: &mut u64) -> u64 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *state = value;
    value
}

impl AudioWorker {
    /// Ближайший момент пробуждения аудиопотока.
    fn next_timeout(&self) -> Duration {
        if let Some(pending) = &self.pending_play {
            return pending.deadline.saturating_duration_since(Instant::now());
        }
        if self.is_playing() {
            PLAYING_TICK
        } else {
            IDLE_TICK
        }
    }

    /// Обрабатывает событие внутреннего цикла (команду или результат загрузки).
    fn handle_loop_event(&mut self, event: LoopEvent, events: &Sender<AudioEvent>) {
        match event {
            LoopEvent::Command(command) => {
                self.handle_command(command, events);
                // Индекс следующего трека мог измениться — сразу сообщаем UI.
                let _ = events.send(AudioEvent::Upcoming(self.upcoming_index));
            }
            LoopEvent::PlayReady { load_id, result } => {
                self.handle_play_ready(load_id, result, events);
            }
            LoopEvent::PrefetchReady { request_id, result } => {
                self.handle_prefetch_ready(request_id, result);
            }
        }
    }

    /// Выполняет действия, привязанные ко времени (дебаунс и конец трека).
    fn advance(&mut self, events: &Sender<AudioEvent>) {
        let due = self
            .pending_play
            .as_ref()
            .is_some_and(|pending| Instant::now() >= pending.deadline);
        if due {
            if let Some(pending) = self.pending_play.take() {
                if !cancelled(&pending.token) {
                    if let Err(message) = self.begin_load(pending.track, pending.token) {
                        self.reset_playback();
                        let _ = events.send(AudioEvent::Error(message));
                        let _ = events.send(AudioEvent::Upcoming(None));
                    }
                }
            }
        }
        self.check_track_end(events);
    }

    /// Обрабатывает одну команду интерфейса.
    fn handle_command(&mut self, command: AudioCommand, events: &Sender<AudioEvent>) {
        let result = match command {
            AudioCommand::SetPlaylist(playlist) => {
                self.set_playlist(playlist);
                Ok(())
            }
            AudioCommand::Play(track) => self.play_selected(track),
            AudioCommand::Prefetch(track) => {
                self.request_prefetch(track);
                Ok(())
            }
            AudioCommand::TogglePause => {
                self.toggle_pause();
                Ok(())
            }
            AudioCommand::SetShuffle(enabled) => {
                self.set_shuffle(enabled);
                self.refresh_upcoming();
                Ok(())
            }
            AudioCommand::SetRepeatMode(mode) => {
                self.repeat_mode = mode;
                self.refresh_upcoming();
                Ok(())
            }
            AudioCommand::Next => self.play_next_button(),
            AudioCommand::Prev => self.play_relative(-1),
            AudioCommand::Seek(position) => self.seek(position),
            AudioCommand::SetVolume(volume) => {
                self.set_volume(volume);
                Ok(())
            }
            AudioCommand::SetCacheSettings { enabled, limit_mb } => {
                self.cache_enabled = enabled;
                self.cache_limit_mb = limit_mb.max(1);
                Ok(())
            }
        };

        if let Err(message) = result {
            let _ = events.send(AudioEvent::Error(message));
        }
    }

    /// Обновляет плейлист, сохраняя привязку к текущему треку, если он остался.
    fn set_playlist(&mut self, playlist: Vec<Track>) {
        self.playlist = playlist;
        self.current_index = self
            .current_track
            .as_ref()
            .and_then(|current| self.playlist.iter().position(|track| track.same_as(current)));
        if self.shuffle {
            self.rebuild_shuffle_order(self.current_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = None;
        }
        if self.current_track.is_some() {
            self.refresh_upcoming();
        } else {
            self.upcoming_index = None;
        }
    }

    /// Включает или выключает случайный порядок воспроизведения.
    fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle == enabled {
            return;
        }
        self.shuffle = enabled;
        if enabled {
            self.rebuild_shuffle_order(self.current_index);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = None;
        }
    }

    /// Строит новый случайный порядок треков, ставя опорный трек первым.
    fn rebuild_shuffle_order(&mut self, anchor: Option<usize>) {
        let length = self.playlist.len();
        let mut order: Vec<usize> = (0..length).collect();
        for index in (1..length).rev() {
            let swap_with = (next_random(&mut self.rng_state) as usize) % (index + 1);
            order.swap(index, swap_with);
        }

        self.shuffle_pos = match anchor.and_then(|anchor| order.iter().position(|&item| item == anchor))
        {
            Some(position) => {
                order.swap(0, position);
                Some(0)
            }
            None => None,
        };
        self.shuffle_order = order;
    }

    /// Синхронизирует позицию в случайном порядке с выбранным треком.
    fn sync_shuffle_position(&mut self, index: usize) {
        if !self.shuffle {
            self.shuffle_pos = None;
            return;
        }
        if self.shuffle_order.len() != self.playlist.len() {
            self.rebuild_shuffle_order(Some(index));
            return;
        }
        match self.shuffle_order.iter().position(|&item| item == index) {
            Some(position) => self.shuffle_pos = Some(position),
            None => self.rebuild_shuffle_order(Some(index)),
        }
    }

    /// Возвращает соседний трек в перемешанном порядке.
    fn shuffled_neighbor(&mut self, delta: isize, wrap: bool) -> Option<usize> {
        if self.shuffle_order.len() != self.playlist.len() {
            let anchor = self.current_index;
            self.rebuild_shuffle_order(anchor);
        }
        let length = self.shuffle_order.len();
        if length == 0 {
            return None;
        }

        let next_pos = match self.shuffle_pos {
            Some(position) => {
                let position = position.min(length - 1) as isize;
                let candidate = position + delta;
                if candidate >= 0 && (candidate as usize) < length {
                    candidate as usize
                } else if wrap {
                    candidate.rem_euclid(length as isize) as usize
                } else {
                    return None;
                }
            }
            None => {
                if delta < 0 {
                    length - 1
                } else {
                    0
                }
            }
        };

        self.shuffle_order.get(next_pos).copied()
    }

    /// Индекс следующего трека при естественном окончании текущего.
    fn next_auto_index(&mut self) -> Option<usize> {
        let length = self.playlist.len();
        if length == 0 {
            return None;
        }
        if self.shuffle {
            return self.shuffled_neighbor(1, self.repeat_mode == RepeatMode::All);
        }

        match self.current_index {
            Some(index) => {
                let index = index.min(length - 1);
                if index + 1 < length {
                    Some(index + 1)
                } else if self.repeat_mode == RepeatMode::All {
                    Some(0)
                } else {
                    None
                }
            }
            None => Some(0),
        }
    }

    /// Вычисляет индекс следующего трека с учётом RepeatMode и Shuffle.
    fn compute_upcoming_index(&mut self, current_index: Option<usize>) -> Option<usize> {
        let length = self.playlist.len();
        if length == 0 {
            return None;
        }
        // Повтор одного трека: следующим играет он же.
        if self.repeat_mode == RepeatMode::One {
            return current_index.map(|index| index.min(length - 1));
        }
        // Случайный порядок: выбираем случайный трек, отличный от текущего.
        if self.shuffle && length > 1 {
            let current = current_index.unwrap_or(0).min(length - 1);
            let offset = 1 + (next_random(&mut self.rng_state) as usize % (length - 1));
            return Some((current + offset) % length);
        }
        // Обычный порядок: следующий по списку (с учётом повтора всего списка).
        match current_index {
            Some(index) => {
                let index = index.min(length - 1);
                if index + 1 < length {
                    Some(index + 1)
                } else if self.repeat_mode == RepeatMode::All {
                    Some(0)
                } else {
                    None
                }
            }
            None => Some(0),
        }
    }

    /// Пересчитывает `upcoming_index` для текущего выбранного трека.
    fn refresh_upcoming(&mut self) {
        if self.current_track.is_none() {
            self.upcoming_index = None;
            return;
        }
        let current_index = self.current_index;
        self.upcoming_index = self.compute_upcoming_index(current_index);
    }

    /// Отменяет текущую загрузку/воспроизведение и останавливает звук.
    fn cancel_playback(&mut self) {
        cancel(&self.track_cancel);
        self.sink.stop();
        self.pending_play = None;
        self.active_load = None;
        self.playback_started = false;
    }

    /// Отменяет активную фоновую предзагрузку (кэш не трогает).
    fn cancel_prefetch(&mut self) {
        if let Some(active) = self.active_prefetch.take() {
            cancel(&active.token);
        }
    }

    /// Останавливает воспроизведение и сбрасывает текущий трек.
    fn reset_playback(&mut self) {
        self.cancel_playback();
        self.current_track = None;
        self.current_index = None;
        self.upcoming_index = None;
        self.prefetch_cache = None;
        self.cancel_prefetch();
    }

    /// Выбирает трек для воспроизведения (с дебаунсом или мгновенно).
    fn select_track(
        &mut self,
        track: Track,
        index: Option<usize>,
        debounce: bool,
    ) -> Result<(), String> {
        self.cancel_playback();
        self.current_track = Some(track.clone());
        self.current_index = index;
        if let Some(index) = index {
            self.sync_shuffle_position(index);
        } else {
            self.shuffle_pos = None;
        }
        self.refresh_upcoming();

        let token: CancelToken = Arc::new(AtomicBool::new(false));
        self.track_cancel = Arc::clone(&token);
        if debounce {
            self.pending_play = Some(PendingPlay {
                track,
                deadline: Instant::now() + DEBOUNCE_DELAY,
                token,
            });
            Ok(())
        } else {
            self.begin_load(track, token)
        }
    }

    /// Выбирает трек по индексу плейлиста.
    fn select_by_index(&mut self, index: usize, debounce: bool) -> Result<(), String> {
        let track = self
            .playlist
            .get(index)
            .cloned()
            .ok_or_else(|| "Трек отсутствует в плейлисте.".to_string())?;
        // Уже прослушанный трек есть на диске — запускаем мгновенно, без дебаунса.
        let cached = self.cache_enabled && cache::has_audio_cache(&track);
        self.select_track(track, Some(index), debounce && !cached)
    }

    /// Запускает загрузчик трека в фоновом потоке (используя кэш предзагрузки).
    fn begin_load(&mut self, mut track: Track, token: CancelToken) -> Result<(), String> {
        self.pending_play = None;
        self.track_cancel = Arc::clone(&token);

        // Забираем кэш, только если он относится к этому же треку.
        let prefetched = match self.prefetch_cache.take() {
            Some(entry) if entry.track.same_as(&track) => {
                if track.url.is_none() {
                    track.url = entry.resolved_url;
                }
                Some(entry.payload)
            }
            _ => None,
        };
        // Старая предзагрузка для другого следующего трека больше не нужна.
        self.cancel_prefetch();

        self.load_seq = self.load_seq.wrapping_add(1);
        let load_id = self.load_seq;
        self.active_load = Some(ActiveLoad {
            load_id,
            token: Arc::clone(&token),
        });

        let cache_enabled = self.cache_enabled;
        let cache_limit_mb = self.cache_limit_mb;
        let tx = self.internal_tx.clone();
        let spawn_result = thread::Builder::new()
            .name("rust-music-player-loader".to_string())
            .spawn(move || {
                let result =
                    load_track_audio(track, prefetched, token, cache_enabled, cache_limit_mb);
                let _ = tx.send(LoopEvent::PlayReady { load_id, result });
            });
        if let Err(error) = spawn_result {
            self.active_load = None;
            return Err(format!("Не удалось запустить загрузчик трека: {error}"));
        }
        Ok(())
    }

    /// Обрабатывает готовый результат фоновой загрузки трека.
    fn handle_play_ready(
        &mut self,
        load_id: u64,
        result: Result<LoadedAudio, String>,
        events: &Sender<AudioEvent>,
    ) {
        let matches = self
            .active_load
            .as_ref()
            .is_some_and(|active| active.load_id == load_id);
        if !matches {
            return;
        }
        let active = match self.active_load.take() {
            Some(active) => active,
            None => return,
        };
        if cancelled(&active.token) {
            return;
        }

        match result {
            Ok(loaded) => {
                if let Err(message) = self.start_playback(loaded) {
                    self.reset_playback();
                    let _ = events.send(AudioEvent::Error(message));
                    let _ = events.send(AudioEvent::Upcoming(None));
                }
            }
            Err(message) => {
                if cancelled(&active.token) {
                    return;
                }
                self.reset_playback();
                let _ = events.send(AudioEvent::Error(message));
                let _ = events.send(AudioEvent::Upcoming(None));
            }
        }
    }

    /// Создаёт декодер и запускает воспроизведение загруженного трека.
    fn start_playback(&mut self, loaded: LoadedAudio) -> Result<(), String> {
        let title = self
            .current_track
            .as_ref()
            .map(|track| track.title.clone())
            .unwrap_or_default();
        let current_track = self.current_track.clone();

        let source = match loaded {
            LoadedAudio::Local(track) => {
                let file = File::open(&track.path).map_err(|error| {
                    format!(
                        "Не удалось открыть файл «{}»: {error}",
                        track.path.display()
                    )
                })?;
                let decoder = Decoder::new(BufReader::new(file)).map_err(|error| {
                    format!(
                        "Не удалось декодировать файл «{}»: {error}",
                        track.path.display()
                    )
                })?;
                PlaybackSource::Local(decoder)
            }
            LoadedAudio::Direct(bytes) => {
                let decoder = match Decoder::new(Cursor::new(bytes)) {
                    Ok(decoder) => decoder,
                    Err(error) => {
                        // Битый файл кэша удаляем, чтобы при следующем запуске скачать заново.
                        if let Some(track) = current_track.as_ref() {
                            if track.provider != "local" {
                                cache::remove_audio_cache(track);
                            }
                        }
                        return Err(format!(
                            "Не удалось декодировать сетевой трек «{title}»: {error}"
                        ));
                    }
                };
                PlaybackSource::Remote(decoder)
            }
            LoadedAudio::Hls(buffer) => {
                let decoder = Decoder::new(buffer).map_err(|error| {
                    format!("Не удалось декодировать HLS-поток «{title}»: {error}")
                })?;
                PlaybackSource::Hls(decoder)
            }
        };

        let sink = Sink::try_new(&self.stream_handle)
            .map_err(|error| format!("Не удалось создать аудиопоток: {error}"))?;
        sink.set_volume(self.volume);
        sink.append(source);
        sink.play();

        // Заменяем Sink: старый при удалении останавливает воспроизведение.
        self.sink = sink;
        self.playback_started = true;
        Ok(())
    }

    /// Воспроизводит выбранный пользователем трек с дебаунсом.
    fn play_selected(&mut self, track: Track) -> Result<(), String> {
        let index = match self
            .playlist
            .iter()
            .position(|item| item.same_as(&track))
        {
            Some(index) => index,
            None => {
                // Трек не входит в текущий список — добавляем его для Next/Prev.
                self.playlist.push(track.clone());
                self.playlist.len() - 1
            }
        };
        let selected = self.playlist[index].clone();
        let cached = self.cache_enabled && cache::has_audio_cache(&selected);
        self.select_track(selected, Some(index), !cached)
    }

    /// Кнопка Next: использует предзагруженный `upcoming_index` (с дебаунсом).
    fn play_next_button(&mut self) -> Result<(), String> {
        if self.playlist.is_empty() {
            return Ok(());
        }
        let target = match self.upcoming_index {
            Some(index) if index < self.playlist.len() => Some(index),
            _ => self.relative_index(1),
        };
        match target {
            Some(index) => self.select_by_index(index, true),
            None => Ok(()),
        }
    }

    /// Переход к соседнему треку по кругу; при отсутствии выбора — к краю списка.
    fn play_relative(&mut self, delta: isize) -> Result<(), String> {
        match self.relative_index(delta) {
            Some(index) => self.select_by_index(index, true),
            None => Ok(()),
        }
    }

    /// Вычисляет индекс соседнего трека (с учётом Shuffle).
    fn relative_index(&mut self, delta: isize) -> Option<usize> {
        if self.playlist.is_empty() {
            return None;
        }
        if self.shuffle {
            return self.shuffled_neighbor(delta, true);
        }
        let length = self.playlist.len();
        Some(match self.current_index {
            Some(index) => {
                let index = index.min(length - 1) as isize;
                (index + delta).rem_euclid(length as isize) as usize
            }
            None => {
                if delta < 0 {
                    length - 1
                } else {
                    0
                }
            }
        })
    }

    /// Запрашивает фоновую предзагрузку следующего трека в кэш (на 1 трек).
    fn request_prefetch(&mut self, track: Track) {
        // Локальные треки не требуют сетевой предзагрузки.
        if track.provider == "local" && track.url.is_none() {
            return;
        }
        // Трек уже лежит в дисковом кэше — сеть для него не нужна.
        if self.cache_enabled && cache::has_audio_cache(&track) {
            return;
        }
        // Этот трек уже в кэше или уже загружается в фоне.
        if let Some(cache) = &self.prefetch_cache {
            if cache.track.same_as(&track) {
                return;
            }
        }
        if let Some(active) = &self.active_prefetch {
            if active.track.same_as(&track) {
                return;
            }
        }

        // Храним кэш только для одного трека — заменяем предыдущий.
        self.cancel_prefetch();
        self.prefetch_cache = None;

        self.prefetch_seq = self.prefetch_seq.wrapping_add(1);
        let request_id = self.prefetch_seq;
        let token: CancelToken = Arc::new(AtomicBool::new(false));
        self.active_prefetch = Some(ActivePrefetch {
            request_id,
            track: track.clone(),
            token: Arc::clone(&token),
        });

        let tx = self.internal_tx.clone();
        let spawn_result = thread::Builder::new()
            .name("rust-music-player-prefetch".to_string())
            .spawn(move || {
                let result = prefetch_track(track, token);
                let _ = tx.send(LoopEvent::PrefetchReady { request_id, result });
            });
        if let Err(error) = spawn_result {
            self.active_prefetch = None;
            eprintln!("Не удалось запустить фоновую предзагрузку: {error}");
        }
    }

    /// Сохраняет результат фоновой предзагрузки в кэш (только один трек).
    fn handle_prefetch_ready(&mut self, request_id: u64, result: Result<PrefetchedTrack, String>) {
        let matches = self
            .active_prefetch
            .as_ref()
            .is_some_and(|active| active.request_id == request_id);
        if !matches {
            return;
        }
        let active = match self.active_prefetch.take() {
            Some(active) => active,
            None => return,
        };
        if cancelled(&active.token) {
            return;
        }
        match result {
            Ok(prefetched) => {
                self.prefetch_cache = Some(PrefetchCacheEntry {
                    track: active.track,
                    resolved_url: prefetched.resolved_url,
                    payload: prefetched.payload,
                });
            }
            Err(error) => {
                // Предзагрузка необязательна: ошибку не показываем пользователю.
                eprintln!("Фоновая предзагрузка трека не удалась: {error}");
            }
        }
    }

    /// Переключает паузу только для реально звучащего трека.
    fn toggle_pause(&mut self) {
        if self.current_track.is_some() && self.playback_started && !self.sink.empty() {
            if self.sink.is_paused() {
                self.sink.play();
            } else {
                self.sink.pause();
            }
        }
    }

    /// Перематывает текущий трек; позиция ограничивается длительностью.
    fn seek(&mut self, position: f32) -> Result<(), String> {
        if !position.is_finite() {
            return Ok(());
        }

        let Some(track) = &self.current_track else {
            return Ok(());
        };

        let position = if track.duration_secs > 0 {
            position.clamp(0.0, track.duration_secs as f32)
        } else {
            // Длительность неизвестна — не позволяем создать чрезмерно большое значение.
            position.clamp(0.0, 86_400.0)
        };

        if !self.playback_started || self.sink.empty() {
            return Ok(());
        }

        self.sink
            .try_seek(Duration::from_secs_f32(position))
            .map_err(|error| format!("Не удалось выполнить перемотку: {error}"))
    }

    /// Меняет громкость в допустимых пределах.
    fn set_volume(&mut self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        self.volume = volume.clamp(0.0, 1.0);
        self.sink.set_volume(self.volume);
    }

    /// Проверяет естественное окончание трека (переход без дебаунса).
    fn check_track_end(&mut self, events: &Sender<AudioEvent>) {
        if !self.playback_started || self.pending_play.is_some() || self.active_load.is_some() {
            return;
        }
        if self.current_track.is_none() || !self.sink.empty() {
            return;
        }

        self.playback_started = false;

        // При естественном окончании используем upcoming_index и его кэш.
        let next_track = match self.repeat_mode {
            // Повтор текущего трека: запускаем его заново.
            RepeatMode::One => self.current_track.clone(),
            // Без повтора и повтор всего списка: берём следующий трек.
            RepeatMode::Off | RepeatMode::All => {
                let next_index = self.upcoming_index.or_else(|| self.next_auto_index());
                next_index.and_then(|index| self.playlist.get(index).cloned())
            }
        };

        match next_track {
            Some(track) => {
                let index = self
                    .playlist
                    .iter()
                    .position(|item| item.same_as(&track));
                if let Err(message) = self.select_track(track, index, false) {
                    self.reset_playback();
                    let _ = events.send(AudioEvent::Error(message));
                    let _ = events.send(AudioEvent::Upcoming(None));
                } else {
                    let _ = events.send(AudioEvent::Upcoming(self.upcoming_index));
                }
            }
            None => {
                // Плейлист закончился — останавливаемся после последнего трека.
                self.reset_playback();
                let _ = events.send(AudioEvent::Upcoming(None));
            }
        }
    }

    /// Играет ли сейчас звук (трек реально запущен, очередь не пуста и нет паузы).
    fn is_playing(&self) -> bool {
        self.playback_started
            && self.current_track.is_some()
            && !self.sink.empty()
            && !self.sink.is_paused()
    }

    /// Формирует снимок состояния для интерфейса.
    fn build_status(&self) -> PlayerStatus {
        let position = match &self.current_track {
            Some(track) if self.playback_started => {
                let position = self.sink.get_pos().as_secs_f32();
                if track.duration_secs > 0 {
                    position.min(track.duration_secs as f32)
                } else {
                    position
                }
            }
            _ => 0.0,
        };

        PlayerStatus {
            current_track: self.current_track.clone(),
            position,
            volume: self.volume,
            is_playing: self.is_playing(),
        }
    }

    /// Отправляет текущее состояние в UI, игнорируя закрытый канал.
    fn emit_status(&self, events: &Sender<AudioEvent>) {
        let _ = events.send(AudioEvent::Status(self.build_status()));
    }
}
