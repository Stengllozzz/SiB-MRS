//! Пользовательский интерфейс музыкального плеера `SiB-MRS` на базе `iced`.
//! Оформление в стиле iOS Dark / Apple Music.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use iced::alignment::Horizontal;
use iced::border::Radius;
use iced::event;
use iced::futures::SinkExt;
use iced::gradient::{ColorStop, Linear};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse;
use iced::widget::canvas::{
    self, Canvas, Event as CanvasEvent, Frame, Geometry, Path, Stroke, event::Status as CanvasStatus,
};
use iced::widget::{
    MouseArea, Stack, button, column, container, horizontal_space, image, row, scrollable, slider,
    text, text::Wrapping, text_input, tooltip, vertical_space,
};
use iced::window;
use iced::{
    Alignment, Background, Border, Color, ContentFit, Element, Gradient, Length, Padding, Point,
    Rectangle, Shadow, Size, Subscription, Task,
};
use notify::{RecursiveMode, Watcher};
use souvlaki::MediaControlEvent;

use crate::audio::{spawn_audio, AudioCommand, AudioEvent, AudioHandle};
use crate::cache;
use crate::config::{
    custom_web_css_path, ensure_custom_web_css, load_themes, normalize_hex_color, parse_hex,
    parse_hex_or, themes_dir, AppConfig, ThemeConfig, CUSTOM_WEB_CSS_FILE,
    WINDOW_EFFECT_GLASS, WINDOW_EFFECT_NONE, WINDOW_HEIGHT_MAX, WINDOW_HEIGHT_MIN, WINDOW_OPACITY_DEFAULT,
    WINDOW_OPACITY_MAX, WINDOW_OPACITY_MIN, WINDOW_WIDTH_MAX, WINDOW_WIDTH_MIN,
};
use crate::discord::DiscordManager;
use crate::media::MediaManager;
use crate::models::{Playlist, PlayerStatus, RepeatMode, Track};
use crate::providers::{self, LocalProvider, MusicProvider};
use crate::tray::{self, TrayAction};
use crate::web_player::{
    WebBounds, WebCommandSender, WebPlayerEvent, WebPlayerProcess, WebService,
};

mod icons;
mod smooth_scroll;

use smooth_scroll::{SmoothScrollState, WheelCapture};

async fn run_blocking<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(task).await {
        Ok(result) => result,
        Err(error) => Err(format!("Фоновая задача прервана: {error}")),
    }
}

/// Читает обложку из дискового кэша или скачивает её по `cover_url`.
fn load_cover_bytes(track: Track) -> Result<Vec<u8>, String> {
    if let Some(bytes) = cache::load_cover_cache(&track) {
        if !bytes.is_empty() {
            return Ok(bytes);
        }
    }
    let url = track
        .cover_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .ok_or_else(|| "У трека нет ссылки на обложку.".to_string())?;
    let bytes = providers::fetch_bytes(url)?;
    if bytes.is_empty() || !cache::looks_like_image(&bytes) {
        return Err("Загруженный файл не является изображением обложки.".to_string());
    }
    cache::save_cover_cache(&track, &bytes);
    Ok(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Local,
    Yandex,
    Vk,
    Spotify,
}

impl SourceKind {
    const ALL: [SourceKind; 4] = [
        SourceKind::Local,
        SourceKind::Yandex,
        SourceKind::Vk,
        SourceKind::Spotify,
    ];

    fn title(self) -> &'static str {
        match self {
            SourceKind::Local => "Локально",
            SourceKind::Yandex => "Яндекс Музыка",
            SourceKind::Vk => "VK Музыка",
            SourceKind::Spotify => "Spotify",
        }
    }

    fn key(self) -> &'static str {
        match self {
            SourceKind::Local => "local",
            SourceKind::Yandex => "yandex",
            SourceKind::Vk => "vk",
            SourceKind::Spotify => "spotify",
        }
    }

    fn from_key(key: &str) -> Self {
        match key.trim().to_lowercase().as_str() {
            "yandex" => SourceKind::Yandex,
            "vk" => SourceKind::Vk,
            "spotify" => SourceKind::Spotify,
            _ => SourceKind::Local,
        }
    }

    /// Работает ли источник через встроенный веб-плеер.
    fn is_web(self) -> bool {
        self.web_service().is_some()
    }

    /// Возвращает онлайн-сервис для веб-вкладки.
    fn web_service(self) -> Option<WebService> {
        match self {
            SourceKind::Local => None,
            SourceKind::Yandex => Some(WebService::Yandex),
            SourceKind::Vk => Some(WebService::Vk),
            SourceKind::Spotify => Some(WebService::Spotify),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Palette {
    bg: Color,
    surface: Color,
    text: Color,
    muted: Color,
    accent: Color,
    border: Color,
    border_color: Color,
    border_width: f32,
    radius: f32,
    font_size: f32,
    /// Коэффициент плотности интерфейса (0.85 — компактный, 1.0 — обычный, 1.15 — крупный).
    density: f32,
    /// Включён ли встроенный эффект «Стекло»: градиентный фон и полупрозрачные панели.
    glass: bool,
}

impl Palette {
    fn from_theme(theme: &ThemeConfig, custom_accent: Option<Color>, density: f32) -> Self {
        let d = ThemeConfig::default();
        let density = if density.is_finite() {
            density.clamp(0.7, 1.3)
        } else {
            1.0
        };
        let pick = |v: &str, f: &str| parse_hex_or(v, parse_hex_or(f, Color::WHITE));
        let accent = custom_accent.unwrap_or_else(|| pick(&theme.accent, &d.accent));
        // Если в старой теме нет отдельного цвета границ, используем её `border`.
        let border_color = if parse_hex(&theme.border_color).is_some() {
            pick(&theme.border_color, &d.border_color)
        } else {
            pick(&theme.border, &d.border)
        };
        let border_width = if theme.border_width.is_finite() {
            theme.border_width.clamp(0.0, 8.0)
        } else {
            d.border_width
        };
        Self {
            bg: pick(&theme.background, &d.background),
            surface: pick(&theme.surface, &d.surface),
            text: pick(&theme.text, &d.text),
            muted: pick(&theme.text_muted, &d.text_muted),
            accent,
            border: pick(&theme.border, &d.border),
            border_color,
            border_width,
            radius: theme.border_radius,
            // Размер шрифта масштабируется выбранной плотностью интерфейса.
            font_size: (theme.font_size * density).clamp(9.0, 36.0),
            density,
            glass: false,
        }
    }

    /// Интерполирует цвета палитры между `self` и `other`; геометрия и
    /// типографика (отступы, радиусы, размер шрифта, плотность) применяются сразу.
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            bg: mix(self.bg, other.bg, t),
            surface: mix(self.surface, other.surface, t),
            text: mix(self.text, other.text, t),
            muted: mix(self.muted, other.muted, t),
            accent: mix(self.accent, other.accent, t),
            border: mix(self.border, other.border, t),
            border_color: mix(self.border_color, other.border_color, t),
            border_width: other.border_width,
            radius: other.radius,
            font_size: other.font_size,
            density: other.density,
            glass: other.glass,
        }
    }

    /// Совпадают ли все цвета палитры (без учёта геометрии и флага `glass`).
    fn colors_eq(&self, other: &Self) -> bool {
        self.bg == other.bg
            && self.surface == other.surface
            && self.text == other.text
            && self.muted == other.muted
            && self.accent == other.accent
            && self.border == other.border
            && self.border_color == other.border_color
    }

    /// Масштабирует вертикальный и горизонтальный отступы с учётом плотности интерфейса.
    fn pad(&self, y: f32, x: f32) -> [f32; 2] {
        [y * self.density, x * self.density]
    }

    fn input(&self) -> Color {
        self.surface
    }
    fn elevated(&self) -> Color {
        mix(self.surface, self.text, 0.07)
    }
    fn hover(&self) -> Color {
        mix(self.surface, self.text, 0.11)
    }
    fn selected(&self) -> Color {
        mix(self.surface, self.accent, 0.22)
    }
    fn selected_hover(&self) -> Color {
        mix(self.surface, self.accent, 0.32)
    }
    fn selected_pressed(&self) -> Color {
        mix(self.surface, self.accent, 0.16)
    }
    /// Светлая ли тема (нужно для контрастных состояний акцента).
    fn is_light(&self) -> bool {
        relative_luminance(self.bg) > 0.5
    }
    fn accent_hover(&self) -> Color {
        if self.is_light() {
            mix(self.accent, Color::BLACK, 0.08)
        } else {
            mix(self.accent, Color::WHITE, 0.14)
        }
    }
    fn accent_pressed(&self) -> Color {
        if self.is_light() {
            mix(self.accent, Color::BLACK, 0.22)
        } else {
            mix(self.accent, Color::BLACK, 0.14)
        }
    }
    fn accent_soft(&self) -> Color {
        // На светлых темах затемняем акцент, чтобы текст оставался читаемым.
        if self.is_light() {
            mix(self.accent, Color::BLACK, 0.22)
        } else {
            mix(self.accent, Color::WHITE, 0.28)
        }
    }
    fn success(&self) -> Color {
        Color::from_rgb(0.30, 0.82, 0.46)
    }
    fn on_accent(&self) -> Color {
        // Для ярких акцентов (золото, оранжевый, зелёный) выбираем тёмный текст.
        if relative_luminance(self.accent) > 0.36 {
            if self.is_light() { self.text } else { self.bg }
        } else {
            Color::WHITE
        }
    }
    fn error_bg(&self) -> Color {
        mix(self.surface, Color::from_rgb(0.85, 0.25, 0.3), 0.3)
    }
    fn error_text(&self) -> Color {
        mix(self.text, Color::from_rgb(1.0, 0.78, 0.78), 0.6)
    }
    fn small(&self) -> f32 {
        (self.font_size - 3.0).max(9.0)
    }
    fn control_radius(&self) -> f32 {
        (self.radius * 0.75).clamp(10.0, 16.0)
    }
    /// Панели и карточки без видимой обводки: объём задают фон и тень.
    fn glass_border(&self, radius: f32) -> Border {
        Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: radius.into(),
        }
    }
    /// Рамка карточек и панелей без видимой обводки — только скругление углов.
    fn content_border(&self, radius: f32) -> Border {
        Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: radius.into(),
        }
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

/// Возвращает тот же цвет, но полностью непрозрачным (альфа-канал = 1.0).
fn opaque(color: Color) -> Color {
    Color { a: 1.0, ..color }
}

/// Относительная яркость цвета по WCAG (0.0 — чёрный, 1.0 — белый).
fn relative_luminance(color: Color) -> f32 {
    fn linear(value: f32) -> f32 {
        let value = value.clamp(0.0, 1.0);
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

const PROGRESS_MIN_DISPLAY: Duration = Duration::from_secs(1);
const ERROR_BANNER_DURATION: Duration = Duration::from_secs(10);
const PROGRESS_DOTS_INTERVAL: Duration = Duration::from_millis(350);
/// Период полного цикла анимации градиента на кнопках.
const BUTTON_GRADIENT_PERIOD: Duration = Duration::from_secs(5);
/// Частота перерисовки кадров анимации кнопок (~30 FPS).
const BUTTON_ANIM_INTERVAL: Duration = Duration::from_millis(33);
/// Момент первого запуска анимации кнопок, общий для всех стилей.
static BUTTON_ANIM_START: OnceLock<Instant> = OnceLock::new();
/// Форма кнопок и значков: 0 — капля, 1 — скруглённая, 2 — круглая.
const BUTTON_SHAPE_DROP: u8 = 0;
const BUTTON_SHAPE_ROUNDED: u8 = 1;
const BUTTON_SHAPE_ROUND: u8 = 2;
/// Текущая выбранная форма кнопок; обновляется из настроек и при запуске.
static BUTTON_SHAPE: AtomicU8 = AtomicU8::new(BUTTON_SHAPE_ROUNDED);
/// Пауза после последнего изменения размера окна перед записью в config.toml.
const WINDOW_SIZE_SAVE_DELAY: Duration = Duration::from_millis(400);
/// Частота кадров пружинной анимации баннера (~60 FPS).
const BANNER_ANIM_INTERVAL: Duration = Duration::from_millis(16);
/// Длительность пружинного выезда баннера сверху.
const BANNER_ENTER_DURATION: Duration = Duration::from_millis(380);
/// Длительность «вдоха» и схлопывания баннера при убирании.
const BANNER_EXIT_DURATION: Duration = Duration::from_millis(320);
/// Начальное смещение баннера за верхней границей области.
const BANNER_HIDDEN_OFFSET: f32 = -48.0;
/// Смещение вниз в фазе лёгкого растягивания перед закрытием.
const BANNER_BREATH_OFFSET: f32 = 3.0;
/// Добавочный вертикальный отступ в фазе растягивания перед закрытием.
const BANNER_BREATH_PADDING: f32 = 5.0;
/// Базовый вертикальный внутренний отступ контейнера баннера.
const BANNER_BASE_VERTICAL_PADDING: f32 = 10.0;
/// Окно склейки серии событий файловой системы перед перечитыванием тем.
const THEMES_DEBOUNCE: Duration = Duration::from_millis(80);
/// Быстрые пресеты акцентного цвета в настройках: название и HEX.
const ACCENT_PRESETS: [(&str, &str); 6] = [
    ("Apple Pink", "#FA2D48"),
    ("iOS Blue", "#0A84FF"),
    ("Emerald", "#30D158"),
    ("Purple", "#BF5AF2"),
    ("Orange", "#FF9F0A"),
    ("Gold", "#FFD60A"),
];
/// Длительность плавного появления и скрытия карточки подробностей трека.
const TRACK_DETAILS_ANIM_DURATION: Duration = Duration::from_millis(240);
/// Короткая пауза перед стартом анимации, пока WebView2 скрывается под карточкой.
const TRACK_DETAILS_WEB_HIDE_DELAY: Duration = Duration::from_millis(90);
/// Длительность плавного раскрытия и сворачивания карточки шестиугольной палитры.
const HEX_PALETTE_ANIM_DURATION: Duration = Duration::from_millis(260);
/// Длительность полёта логотипа к центру и появления окна «О программе».
const ABOUT_ANIM_DURATION: Duration = Duration::from_millis(380);
/// Длительность «примагничивания» капли активного источника к новой кнопке.
const SOURCE_SWITCH_ANIM_DURATION: Duration = Duration::from_millis(460);
/// Длительность плавного переключения iOS-тумблеров с отскоком.
const SWITCH_ANIM_DURATION: Duration = Duration::from_millis(360);
/// Длительность поворота шестерёнки кнопки настроек с отскоком.
const SETTINGS_SPIN_DURATION: Duration = Duration::from_millis(520);
/// Итоговый угол поворота шестерёнки при открытых настройках (180°).
const SETTINGS_SPIN_ANGLE: f32 = std::f32::consts::PI;
/// Длительность плавного раскрытия перемотки при наведении или перетаскивании.
const SEEK_EXPAND_DURATION: Duration = Duration::from_millis(190);
/// Длительность плавного появления и скрытия панели управления музыкой.
const PLAYER_VISIBILITY_DURATION: Duration = Duration::from_millis(280);
/// Пауза перед стартом анимации, пока нативное окно WebView2 скрывается.
const ABOUT_WEB_HIDE_DELAY: Duration = Duration::from_millis(120);
/// Высота интерактивного холста шестиугольной палитры в настройках.
const HEX_PALETTE_HEIGHT: f32 = 500.0;
/// Радиус сот в кольцах вокруг центрального шестиугольника (6 колец = 127 сот).
const HEX_RING_RADIUS: i32 = 6;
/// Внутренний отступ сетки шестиугольников от краёв холста.
const HEX_GRID_PADDING: f32 = 12.0;
/// Квадратный корень из трёх — геометрическая константа правильного шестиугольника.
const SQRT_3: f32 = 1.732_050_8;

/// Состояние анимации плавного раскрытия карточки шестиугольной палитры.
#[derive(Debug, Clone, Copy)]
struct HexPaletteAnim {
    started_at: Instant,
    opening: bool,
}

impl HexPaletteAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = HEX_PALETTE_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Состояние анимации появления или скрытия окна «О программе».
#[derive(Debug, Clone, Copy)]
struct AboutAnim {
    started_at: Instant,
    opening: bool,
}

impl AboutAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = ABOUT_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Состояние анимации появления или скрытия карточки подробностей трека.
#[derive(Debug, Clone, Copy)]
struct TrackDetailsAnim {
    started_at: Instant,
    opening: bool,
}

impl TrackDetailsAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = TRACK_DETAILS_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Состояние анимации переключения активного источника в сайдбаре.
#[derive(Debug, Clone, Copy)]
struct SourceSwitchAnim {
    from: SourceKind,
    to: SourceKind,
    started_at: Instant,
}

impl SourceSwitchAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = SOURCE_SWITCH_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Подготовленные данные для отрисовки перетекающей капли между кнопками.
#[derive(Debug, Clone, Copy)]
struct SourceSwitchVisual {
    from_idx: usize,
    to_idx: usize,
    raw: f32,
    eased: f32,
}

impl SourceSwitchVisual {
    /// Вес активной подсветки кнопки с данным индексом (0.0–1.0).
    fn highlight(&self, idx: usize) -> f32 {
        if idx == self.from_idx {
            (1.0 - self.eased).clamp(0.0, 1.0)
        } else if idx == self.to_idx {
            self.eased.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Идентификатор переключателя в настройках для анимации его бегунка.
/// Основные прокручиваемые области с плавным инерционным скроллом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SmoothScrollArea {
    /// Список треков локальной библиотеки.
    Library,
    /// Экран настроек.
    Settings,
    /// Список плейлистов.
    Playlists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SwitchKey {
    MinimizeToTray,
    DiscordRpc,
    Adguard,
    VkStyles,
    Source(&'static str),
}

/// Состояние плавного переключения тумблера с отскоком бегунка.
#[derive(Debug, Clone, Copy)]
struct SwitchAnim {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl SwitchAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = SWITCH_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Состояние анимации поворота шестерёнки кнопки настроек.
#[derive(Debug, Clone, Copy)]
struct SettingsSpinAnim {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl SettingsSpinAnim {
    /// Прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = SETTINGS_SPIN_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Состояние плавного раскрытия перемотки под капсулами плеера.
#[derive(Debug, Clone, Copy)]
struct SeekExpandAnim {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl SeekExpandAnim {
    /// Текущая степень раскрытия: 0.0 — компактная полоса, 1.0 — полный вид.
    fn value(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = SEEK_EXPAND_DURATION.as_secs_f32().max(f32::EPSILON);
        let raw = (elapsed.as_secs_f32() / total).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease_out_cubic(raw)
    }

    /// Завершилась ли анимация раскрытия.
    fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= SEEK_EXPAND_DURATION
    }
}

/// Состояние плавного появления или скрытия панели управления музыкой.
#[derive(Debug, Clone, Copy)]
struct PlayerVisibilityAnim {
    from: f32,
    to: f32,
    started_at: Instant,
}

impl PlayerVisibilityAnim {
    /// Текущая видимость панели: 0.0 — скрыта, 1.0 — показана полностью.
    fn value(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = PLAYER_VISIBILITY_DURATION.as_secs_f32().max(f32::EPSILON);
        let raw = (elapsed.as_secs_f32() / total).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * smoothstep(raw)
    }

    /// Завершилась ли анимация видимости панели.
    fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= PLAYER_VISIBILITY_DURATION
    }
}

/// Длительность плавной смены палитры (фон, панели, текст, акцент, границы)
/// и цветов градиента при выборе темы, акцента или переключении эффекта окна.
const THEME_ANIM_DURATION: Duration = Duration::from_millis(420);

/// Три опорных цвета фонового градиента (свечение, середина и глубина)
/// и дополнительное свечение в правом верхнем углу.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GradientColors {
    /// Верхний левый угол: мягкое свечение акцентного цвета.
    glow: Color,
    /// Правый верхний угол: дополнительное мягкое свечение акцента.
    top_right: Color,
    /// Середина: плавный переход к поверхности темы.
    middle: Color,
    /// Нижний правый угол: глубокий тон фона.
    deep: Color,
}

impl GradientColors {
    /// Выводит опорные цвета из палитры активной темы: свечение акцента
    /// в одном углу и плавный переход к глубокому тону темы.
    fn from_palette(p: Palette) -> Self {
        let bg = opaque(p.bg);
        let surface = opaque(p.surface);
        let accent = opaque(p.accent);
        Self {
            glow: mix(bg, accent, if p.is_light() { 0.30 } else { 0.34 }),
            top_right: mix(bg, accent, if p.is_light() { 0.26 } else { 0.32 }),
            middle: mix(bg, surface, if p.is_light() { 0.85 } else { 0.70 }),
            deep: if p.is_light() {
                mix(surface, accent, 0.08)
            } else {
                mix(bg, Color::BLACK, 0.38)
            },
        }
    }

    /// Линейно интерполирует каждый опорный цвет между `self` и `other`.
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            glow: mix(self.glow, other.glow, t),
            top_right: mix(self.top_right, other.top_right, t),
            middle: mix(self.middle, other.middle, t),
            deep: mix(self.deep, other.deep, t),
        }
    }
}

/// Кадр слоя градиента: цвета и общая непрозрачность слоя.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GradientFrame {
    colors: GradientColors,
    /// 0.0 — слой растворён в фоне темы, 1.0 — градиент показан полностью.
    opacity: f32,
}

impl GradientFrame {
    /// Начальный кадр до первой синхронизации с настройками.
    fn hidden() -> Self {
        Self {
            colors: GradientColors {
                glow: Color::BLACK,
                top_right: Color::BLACK,
                middle: Color::BLACK,
                deep: Color::BLACK,
            },
            opacity: 0.0,
        }
    }

    /// Линейно интерполирует цвета и непрозрачность кадра.
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            colors: self.colors.lerp(other.colors, t),
            opacity: self.opacity + (other.opacity - self.opacity) * t,
        }
    }

    /// Преобразует кадр в `iced::Gradient`: диагональный линейный градиент
    /// из трёх стопов (свечение → середина → глубина).
    fn to_gradient(self) -> Gradient {
        let opacity = self.opacity.clamp(0.0, 1.0);
        let stop = |color: Color| Color {
            a: color.a * opacity,
            ..color
        };
        Gradient::Linear(Linear {
            // CSS-угол 45°: свечение в нижнем левом углу переходит к глубине в верхнем правом.
            angle: std::f32::consts::FRAC_PI_4.into(),
            stops: [
                Some(ColorStop { offset: 0.0, color: stop(self.colors.glow) }),
                Some(ColorStop { offset: 0.42, color: stop(self.colors.middle) }),
                Some(ColorStop { offset: 1.0, color: stop(self.colors.deep) }),
                None,
                None,
                None,
                None,
                None,
            ],
        })
    }

    /// Дополнительное мягкое свечение в правом верхнем углу поверх основного
    /// градиента: прозрачно в остальной части окна и растворяется вместе с ним.
    fn to_corner_gradient(self) -> Gradient {
        let opacity = self.opacity.clamp(0.0, 1.0);
        let corner = self.colors.top_right;
        let stop = |color: Color| Color {
            a: color.a * opacity,
            ..color
        };
        // Прозрачный стоп того же оттенка, чтобы не было тёмной каймы при смешении.
        let clear = Color { a: 0.0, ..corner };
        Gradient::Linear(Linear {
            // CSS-угол 45°: от нижнего левого угла к правому верхнему.
            angle: std::f32::consts::FRAC_PI_4.into(),
            stops: [
                Some(ColorStop { offset: 0.0, color: clear }),
                Some(ColorStop { offset: 0.58, color: clear }),
                Some(ColorStop { offset: 1.0, color: stop(corner) }),
                None,
                None,
                None,
                None,
                None,
            ],
        })
    }
}

/// Активная анимация смены оформления: цвета всей палитры (включая текст,
/// панели, границы и акцент) и кадр градиента перетекают одновременно.
#[derive(Debug, Clone, Copy)]
struct ThemeAnim {
    /// Стартовая палитра. При прерывании анимации — её текущий промежуточный
    /// кадр, поэтому быстрые клики подряд не дают визуального рывка.
    from_palette: Palette,
    /// Целевая палитра: цвета выбранной темы и акцента.
    to_palette: Palette,
    /// Стартовый кадр градиента.
    from_gradient: GradientFrame,
    /// Целевой кадр градиента: цвета темы/акцента и видимость слоя.
    to_gradient: GradientFrame,
    /// Момент старта перехода; прогресс = (now - started_at) / THEME_ANIM_DURATION.
    started_at: Instant,
}

impl ThemeAnim {
    /// Линейный прогресс анимации от 0.0 до 1.0.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let total = THEME_ANIM_DURATION.as_secs_f32().max(f32::EPSILON);
        (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
    }

    /// Сглаженный прогресс (ease-in-out): медленный старт, разгон и мягкое торможение.
    fn eased_progress(&self, now: Instant) -> f32 {
        smoothstep(self.progress(now))
    }

    /// Промежуточная палитра в момент `now`.
    fn palette_at(&self, now: Instant) -> Palette {
        self.from_palette
            .lerp(self.to_palette, self.eased_progress(now))
    }

    /// Промежуточный кадр градиента в момент `now`.
    fn gradient_at(&self, now: Instant) -> GradientFrame {
        self.from_gradient
            .lerp(self.to_gradient, self.eased_progress(now))
    }

    /// Завершена ли анимация.
    fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= THEME_ANIM_DURATION
    }
}

/// Вид верхнего баннера состояния.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerKind {
    /// Информация или выполняющийся процесс: спокойный графитовый фон и бегущие точки.
    Progress,
    /// Ошибка: мягкий тёмно-красный фон, обратный отсчёт и скрытие через 10 секунд.
    Error,
}

/// Фаза пружинной анимации появления и исчезновения баннера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerAnimPhase {
    /// Выезд сверху с пружинным отскоком.
    Entering,
    /// Баннер стоит ровно, работают точки прогресса или обратный отсчёт.
    Visible,
    /// Растягивание, сжатие и уход вверх.
    Exiting,
}

/// Вычисленные параметры отрисовки баннера для текущего кадра анимации.
#[derive(Debug, Clone, Copy)]
struct BannerAnimMetrics {
    /// Вертикальное смещение содержимого относительно верхней границы области.
    offset_y: f32,
    /// Вертикальный внутренний отступ контейнера баннера.
    vertical_padding: f32,
    /// Доля видимой высоты баннера (0.0 — полностью скрыт, 1.0 — полная высота).
    reveal: f32,
}

/// Умный баннер состояния с минимальным временем показа и обратным отсчётом ошибок.
#[derive(Debug, Clone)]
struct StatusBanner {
    kind: BannerKind,
    text: String,
    shown_at: Instant,
    expires_at: Option<Instant>,
    finish_at: Option<Instant>,
    dots: u8,
    phase: BannerAnimPhase,
    phase_started_at: Instant,
}

/// Пружинная кривая ease-out-back: быстрый выезд с небольшим перелётом и мягким возвратом.
fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.94;
    const C3: f32 = C1 + 1.0;
    let x = t.clamp(0.0, 1.0) - 1.0;
    1.0 + C3 * x * x * x + C1 * x * x
}

/// Плавное замедление в конце движения.
fn ease_out_cubic(t: f32) -> f32 {
    let x = 1.0 - t.clamp(0.0, 1.0);
    1.0 - x * x * x
}

/// Гладкая S-образная интерполяция от 0 до 1.
fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Магнитная кривая переключения источников: плавный разгон, лёгкий
/// перелёт к цели и мягкое «прилипание» обратно.
fn magnetic_ease(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let base = smoothstep(x);
    let pull = (std::f32::consts::PI * x).sin();
    base + 0.42 * pull * x * x
}

/// Плавно смешивает радиусы углов кнопки с радиусом капсулы.
fn morph_radius(base: Radius, pill: f32, t: f32) -> Radius {
    let k = t.clamp(0.0, 1.0);
    let blend = |value: f32| value + (pill - value) * k;
    Radius {
        top_left: blend(base.top_left),
        top_right: blend(base.top_right),
        bottom_right: blend(base.bottom_right),
        bottom_left: blend(base.bottom_left),
    }
}

impl StatusBanner {
    /// Создаёт баннер процесса; текст очищается от завершающих точек и многоточий,
    /// чтобы анимация добавляла их динамически.
    fn progress(text: &str) -> Self {
        let now = Instant::now();
        let normalized = normalize_progress_text(text);
        Self {
            kind: BannerKind::Progress,
            text: if normalized.is_empty() {
                "Загрузка".to_string()
            } else {
                normalized
            },
            shown_at: now,
            expires_at: None,
            finish_at: None,
            dots: 1,
            phase: BannerAnimPhase::Entering,
            phase_started_at: now,
        }
    }

    /// Создаёт баннер ошибки с временем жизни ровно 10 секунд.
    fn error(text: impl Into<String>) -> Self {
        let now = Instant::now();
        Self {
            kind: BannerKind::Error,
            text: text.into(),
            shown_at: now,
            expires_at: Some(now + ERROR_BANNER_DURATION),
            finish_at: None,
            dots: 0,
            phase: BannerAnimPhase::Entering,
            phase_started_at: now,
        }
    }

    /// Переводит баннер в фазу плавного убирания (повторный вызов безопасен).
    fn begin_exit(&mut self, now: Instant) {
        if self.phase != BannerAnimPhase::Exiting {
            self.phase = BannerAnimPhase::Exiting;
            self.phase_started_at = now;
        }
    }

    /// Вычисляет смещение, вертикальный отступ и видимую высоту для текущего кадра.
    fn animation_metrics(&self, now: Instant) -> BannerAnimMetrics {
        let elapsed = now.saturating_duration_since(self.phase_started_at);
        match self.phase {
            BannerAnimPhase::Entering => {
                let t = (elapsed.as_secs_f32() / BANNER_ENTER_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                // ease_out_back с коэффициентом 1.94 даёт перелёт примерно 12.5%:
                // -48 * (1 - 1.125) ≈ +6 px вниз, затем мягкое приземление в 0.
                let spring = ease_out_back(t);
                let expand = ease_out_cubic(t);
                BannerAnimMetrics {
                    offset_y: BANNER_HIDDEN_OFFSET * (1.0 - spring),
                    vertical_padding: BANNER_BASE_VERTICAL_PADDING * expand,
                    reveal: expand,
                }
            }
            BannerAnimPhase::Visible => BannerAnimMetrics {
                offset_y: 0.0,
                vertical_padding: BANNER_BASE_VERTICAL_PADDING,
                reveal: 1.0,
            },
            BannerAnimPhase::Exiting => {
                let t = (elapsed.as_secs_f32() / BANNER_EXIT_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                if t < 0.3 {
                    // Первые 30%: лёгкий «вдох» — баннер чуть растягивается и подаётся вниз.
                    let u = smoothstep(t / 0.3);
                    BannerAnimMetrics {
                        offset_y: BANNER_BREATH_OFFSET * u,
                        vertical_padding: BANNER_BASE_VERTICAL_PADDING
                            + BANNER_BREATH_PADDING * u,
                        reveal: 1.0,
                    }
                } else {
                    // Оставшиеся 70%: сжатие высоты и отступов до нуля с уходом вверх.
                    let w = smoothstep((t - 0.3) / 0.7);
                    BannerAnimMetrics {
                        offset_y: BANNER_BREATH_OFFSET
                            + (BANNER_HIDDEN_OFFSET - BANNER_BREATH_OFFSET) * w,
                        vertical_padding: (BANNER_BASE_VERTICAL_PADDING
                            + BANNER_BREATH_PADDING)
                            * (1.0 - w),
                        reveal: 1.0 - w,
                    }
                }
            }
        }
    }

    /// Текст, отображаемый в баннере в текущий момент (с анимированными точками).
    fn animated_text(&self) -> String {
        match self.kind {
            BannerKind::Progress => {
                let dots = self.dots.clamp(1, 3) as usize;
                format!("{}{}", self.text, ".".repeat(dots))
            }
            BannerKind::Error => self.text.clone(),
        }
    }

    /// Оставшееся время показа ошибки в секундах для бейджа обратного отсчёта.
    fn remaining_seconds(&self, now: Instant) -> u64 {
        let Some(expires_at) = self.expires_at else {
            return 0;
        };
        if now >= expires_at {
            // Пока баннер ещё виден до ближайшего тика, не показываем «0с».
            return 1;
        }
        let remaining = expires_at.duration_since(now);
        let rounded_up = remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() > 0));
        rounded_up.clamp(1, ERROR_BANNER_DURATION.as_secs())
    }
}

/// Убирает завершающие точки, многоточия и пробелы из базового текста процесса.
fn normalize_progress_text(text: &str) -> String {
    text.trim_end_matches(|c: char| c == '.' || c == '…' || c.is_whitespace())
        .to_string()
}

/// Направление изменения размера окна за край или угол.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDirection {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone)]
pub enum Message {
    ChooseFolder,
    /// Принудительное пересканирование локальной библиотеки кнопкой «Обновить».
    RefreshLocalLibrary,
    /// Остановка текущего фонового сканирования локальной библиотеки.
    CancelLocalScan,
    /// Результат сканирования: поколение запуска и список треков или ошибка.
    FolderScanned(u64, Result<Vec<Track>, String>),
    SearchChanged(String),
    SearchSubmit,
    SelectSource(SourceKind),
    SelectPlaylist(Playlist),
    PlaylistTracksLoaded(SourceKind, Result<Vec<Track>, String>),
    PlayTrack(Track),
    TogglePause,
    ToggleShuffle,
    CycleRepeat,
    Next,
    Prev,
    SeekChanged(f32),
    SeekReleased,
    VolumeChanged(f32),
    SelectTheme(String),
    /// Выбор быстрого акцента: `None` — акцент из темы, `Some("#HEX")` — свой цвет.
    SelectAccent(Option<String>),
    /// Изменение текста в компактном поле ввода `#HEX`-цвета в карточке палитры.
    AccentInputChanged(String),
    /// Применение цвета из поля ввода HEX в карточке палитры.
    ApplyCustomAccent,
    /// Открыть папку `themes/` в системном файловом менеджере.
    OpenThemesFolder,
    /// Открыть `themes/custom_web.css` в системном текстовом редакторе.
    OpenWebCssEditor,
    /// Файлы тем изменились на диске — перечитать список и активную тему.
    ThemesChanged,
    /// Изменился `themes/custom_web.css` — отправить CSS в работающий веб-плеер.
    WebCssChanged,
    SelectPlayerPosition(String),
    /// Выбор режима боковой панели: \"full\" — полная, \"compact\" — только иконки, \"hidden\" — скрыта.
    SelectSidebarMode(String),
    /// Выбор плотности интерфейса: \"compact\", \"normal\" или \"spacious\".
    SelectUiDensity(String),
    /// Выбор формы кнопок и значков: \"drop\", \"rounded\" или \"round\".
    SelectButtonShape(String),
    /// Выбор эффекта окна: "none" (обычный фон) или "glass" (стекло с градиентом).
    SelectWindowEffect(String),
    /// Изменение прозрачности подложки окна в режиме «Стекло».
    WindowOpacityChanged(f32),
    /// Включение или отключение источника в меню сайдбара.
    ToggleSource(SourceKind),
    /// Открыть или свернуть шестиугольную палитру цветов в настройках.
    ToggleHexPalette,
    /// Плавно свернуть раскрытую шестиугольную палитру (кнопка «Готово»).
    CloseHexPalette,
    /// Кадр анимации плавного раскрытия или сворачивания палитры цветов.
    HexPaletteAnimTick,
    /// Кадр анимации смены оформления: цвета палитры и градиент (запрашивается у окна).
    ThemeAnimTick,
    OpenSettings,
    CloseSettings,
    WindowCloseRequested(window::Id),
    /// Получен идентификатор главного окна iced.
    WindowAttached(Option<window::Id>),
    /// Нажатие на зону перетаскивания верхней полосы окна.
    TitleBarPressed,
    /// Кнопка сворачивания окна в верхней полосе.
    TitleBarMinimize,
    /// Кнопка разворачивания или восстановления окна.
    TitleBarToggleMaximize,
    /// Кнопка закрытия окна в верхней полосе.
    TitleBarClose,
    /// Актуальное состояние разворота окна.
    WindowMaximizedChanged(bool),
    /// Начало изменения размера окна за указанный край или угол.
    WindowResizeStart(ResizeDirection),
    MediaWindowHandle(Option<isize>),
    MediaControl(MediaControlEvent),
    ToggleMinimizeToTray,
    ToggleDiscordRpc,
    HotkeyPlayPause,
    HotkeySeek(f32),
    HotkeyFocusSearch,
    /// Включение или отключение расширения AdGuard во встроенном веб-плеере.
    ToggleAdguard,
    /// Включение или отключение расширения VK Styles во встроенном веб-плеере.
    ToggleVkStyles,
    /// Смена кадров анимации точек в баннере процесса.
    BannerDotsTick,
    /// Кадр пружинной анимации выезда или убирания баннера.
    BannerAnimTick,
    /// Кадр анимации градиентов на кнопках.
    ButtonAnimTick,
    /// Кадр анимации перетекания активной подсветки между источниками.
    SourceSwitchAnimTick,
    /// Кадр анимации переключения тумблеров в настройках.
    SwitchAnimTick,
    /// Кадр анимации поворота шестерёнки кнопки настроек.
    SettingsAnimTick,
    /// Курсор вошёл в область перемотки или покинул её.
    SeekHover(bool),
    /// Кадр плавного раскрытия или сворачивания перемотки.
    SeekExpandTick,
    /// Кадр плавного появления или скрытия панели управления музыкой.
    PlayerAnimTick,
    /// Прокрутка колесом мыши в области с инерционным скроллом.
    SmoothScrollWheel {
        area: SmoothScrollArea,
        delta_y: f32,
    },
    /// Остановка инерции при нажатии внутри области прокрутки.
    SmoothScrollStop { area: SmoothScrollArea },
    /// Обновление положения вьюпорта области прокрутки.
    SmoothScrollViewport {
        area: SmoothScrollArea,
        y: f32,
        max_scroll_y: f32,
    },
    /// Кадр анимации плавного скролла.
    SmoothScrollTick,
    /// Открыть встроенное окно «О программе».
    OpenAbout,
    /// Закрыть встроенное окно «О программе».
    CloseAbout,
    /// Кадр анимации появления или скрытия окна «О программе».
    AboutAnimTick,
    /// Нажатие внутри карточки «О программе» (гасит закрытие по фону).
    AboutNoop,
    /// Открыть подробную информацию о текущем треке.
    OpenTrackDetails,
    /// Закрыть подробную информацию о текущем треке.
    CloseTrackDetails,
    /// Кадр анимации появления или скрытия карточки подробностей трека.
    TrackDetailsAnimTick,
    /// Нажатие внутри карточки трека (гасит закрытие по фону).
    TrackDetailsNoop,
    /// Клавиша Esc: закрывает верхний открытый оверлей.
    HotkeyEscape,
    /// Очистка дискового кэша обложек.
    ClearCoverCache,
    /// Сброс сохранённой сессии онлайн-сервиса (удаление папки профиля WebView2).
    ResetWebSession(WebService),
    CoverLoaded {
        key: String,
        result: Result<Vec<u8>, String>,
    },
    /// Изменение текста в адресной строке встроенного веб-плеера.
    WebUrlChanged(String),
    /// Переход по адресу из адресной строки (Enter).
    WebUrlSubmit,
    /// Кнопка «Назад» в панели веб-плеера.
    WebBack,
    /// Кнопка «Вперёд» в панели веб-плеера.
    WebForward,
    /// Кнопка «Обновить» в панели веб-плеера.
    WebReload,
    /// Сработал одноразовый таймер автообновления страницы веб-плеера.
    WebAutoReload(u64),
    /// Открыть или перезапустить встроенный веб-плеер.
    WebOpen,
    /// Свернуть или развернуть верхнюю панель навигации встроенного веб-плеера.
    ToggleWebBar,
    /// Изменился размер главного окна (для синхронизации границ WebView2).
    WindowResized(Size),
    /// Частая синхронизация координат области веб-плеера при изменении вёрстки.
    WebBoundsTick,
    /// Главное окно переместилось (нужно пересчитать экранные координаты).
    WindowMoved,
    /// Главное окно получило или потеряло фокус.
    WindowFocusChanged(bool),
    Tick,
}

pub struct App {
    audio: AudioHandle,
    source: SourceKind,
    tracks: Vec<Track>,
    local_tracks: Vec<Track>,
    visible: Vec<Track>,
    search_query: String,
    selected_folder: Option<PathBuf>,
    local_playlists: Vec<Playlist>,
    local_scanned: bool,
    is_scanning: bool,
    scan_switches_to_local: bool,
    /// Флаг отмены активного фонового сканирования локальной папки.
    scan_cancel: Option<Arc<AtomicBool>>,
    /// Поколение сканирования: устаревшие результаты отменённых задач игнорируются.
    scan_serial: u64,
    playlists: Vec<Playlist>,
    active_playlist: Option<String>,
    loading_playlists: bool,
    loading_tracks: bool,
    startup_local_pending: bool,
    status: PlayerStatus,
    seek_preview: Option<f32>,
    /// Индекс следующего трека (с учётом Shuffle и RepeatMode).
    upcoming_track_index: Option<usize>,
    /// Уже ли отправлена команда предзагрузки для следующего трека.
    prefetch_requested: bool,
    shuffle: bool,
    repeat_mode: RepeatMode,
    /// Верхний баннер состояния: процесс, информация или ошибка.
    banner: Option<StatusBanner>,
    config: AppConfig,
    /// Текст поля ручного ввода акцентного цвета в настройках.
    accent_input: String,
    /// Раскрыта ли карточка шестиугольной палитры цветов в настройках.
    show_hex_palette: bool,
    /// Активная анимация раскрытия или сворачивания палитры цветов.
    hex_palette_anim: Option<HexPaletteAnim>,
    /// Активная анимация смены оформления: палитра и градиент (`None` в покое).
    theme_anim: Option<ThemeAnim>,
    /// Последняя показанная палитра — стартовая точка для следующего перехода.
    palette_shown: Palette,
    /// Последний показанный кадр градиента — стартовая точка для следующего перехода.
    gradient_shown: GradientFrame,
    themes: BTreeMap<String, ThemeConfig>,
    show_settings: bool,
    media: MediaManager,
    discord: DiscordManager,
    media_ready: bool,
    media_window_requested: bool,
    synced_track: Option<Track>,
    synced_playing: bool,
    synced_discord_enabled: bool,
    system_sync_dirty: bool,
    cache_size_bytes: u64,
    last_cache_refresh: Instant,
    cover_key: Option<String>,
    cover_handle: Option<image::Handle>,
    /// Постоянный дескриптор встроенного логотипа для шапки сайдбара.
    logo_handle: image::Handle,
    /// Фотография автора Stengllozzz для окна «О программе».
    avatar_stengllozzz: image::Handle,
    /// Фотография автора Akinozuru999 для окна «О программе».
    avatar_akinozuru: image::Handle,
    /// Открыто ли окно «О программе».
    about_open: bool,
    /// Активная анимация появления или скрытия окна «О программе».
    about_anim: Option<AboutAnim>,
    /// Открыта ли карточка с подробной информацией о треке.
    track_details_open: bool,
    /// Активная анимация появления или скрытия карточки подробностей трека.
    track_details_anim: Option<TrackDetailsAnim>,
    /// Активная анимация переключения источника в сайдбаре.
    source_switch_anim: Option<SourceSwitchAnim>,
    /// Активные анимации тумблеров настроек по их идентификаторам.
    switch_anims: BTreeMap<SwitchKey, SwitchAnim>,
    /// Активная анимация поворота шестерёнки кнопки настроек.
    settings_spin: Option<SettingsSpinAnim>,
    /// Курсор находится над областью перемотки.
    seek_hovered: bool,
    /// Пользователь перетаскивает ползунок перемотки.
    seek_dragging: bool,
    /// Активная анимация раскрытия или сворачивания перемотки.
    seek_expand: Option<SeekExpandAnim>,
    /// Активная анимация появления или скрытия панели управления музыкой.
    player_anim: Option<PlayerVisibilityAnim>,
    /// Состояние плавного скролла списка локальной библиотеки.
    scroll_library: SmoothScrollState,
    /// Состояние плавного скролла экрана настроек.
    scroll_settings: SmoothScrollState,
    /// Состояние плавного скролла списка плейлистов.
    scroll_playlists: SmoothScrollState,
    /// Дочерний процесс встроенного веб-плеера (WebView2) активного онлайн-сервиса.
    web_player: Option<WebPlayerProcess>,
    /// Содержимое адресной строки веб-плеера.
    web_url_input: String,
    /// Пользователь редактирует адресную строку (не перезаписывать текущим URL).
    web_url_dirty: bool,
    /// Последний известный адрес открытой страницы веб-плеера.
    web_current_url: String,
    /// Человекочитаемый статус работы веб-плеера.
    web_status: String,
    /// Нативный HWND главного окна (нужен для встраивания WebView2).
    main_hwnd: Option<isize>,
    /// Логические координаты области-плейсхолдера веб-плеера в окне.
    web_slot_bounds: Arc<Mutex<Option<Rectangle>>>,
    /// Сигнал немедленного обновления границ из `WebSlot::draw` во время ресайза.
    web_bounds_changed: tokio::sync::broadcast::Sender<()>,
    /// Канал команд активного веб-плеера для прямой отправки BOUNDS из WebSlot::draw.
    web_command_sender: Option<WebCommandSender>,
    /// Последние физические границы, отправленные напрямую из WebSlot::draw.
    web_draw_sent_bounds: Arc<Mutex<Option<WebBounds>>>,
    /// Последние отправленные WebView2 границы области просмотра.
    web_sent_bounds: Option<WebBounds>,
    /// Последняя отправленная WebView2 видимость встроенного браузера.
    web_sent_visible: Option<bool>,
    /// Нужно ли автоматически запустить веб-плеер, когда появятся окно и область.
    web_autostart: bool,
    /// Адрес, с которого нужно запустить веб-плеер при следующем старте.
    web_pending_url: String,
    /// Отложенный перезапуск веб-плеера после смены расширений в «Настройках».
    web_restart_pending: bool,
    /// Токен активного одноразового таймера автообновления страницы (0 — не запущен).
    web_auto_reload_token: u64,
    /// Монотонно растущий счётчик для уникальных идентификаторов таймеров автообновления.
    web_auto_reload_serial: u64,
    /// Главное окно сейчас скрыто в трее.
    window_hidden: bool,
    /// Главное окно (или его дочерний веб-плеер) сейчас в фокусе.
    window_focused: bool,
    /// Последний известный логический размер клиентской области главного окна.
    window_size: Size,
    /// Размер окна изменён и ещё не записан в config.toml.
    window_size_dirty: bool,
    /// Момент последнего изменения размера окна для отложенного сохранения.
    window_resized_at: Option<Instant>,
    /// Идентификатор главного окна iced.
    window_id: Option<window::Id>,
    /// Главное окно сейчас развёрнуто на весь экран.
    maximized: bool,
    /// Момент первого нажатия на полосу окна для определения двойного клика.
    title_bar_last_press: Option<Instant>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        let audio = spawn_audio();
        let mut config = AppConfig::load_or_create(crate::config::config_path());
        // Применяем сохранённую форму кнопок и значков до первой отрисовки.
        set_button_shape(&config.button_shape);
        // Создаём `themes/custom_web.css` с шаблонным комментарием, если файла ещё нет.
        ensure_custom_web_css(themes_dir());
        // `load_themes` также создаёт в `themes/` все пять встроенных тем, если их нет.
        let themes = load_themes(themes_dir());
        if !themes.contains_key(&config.theme) {
            config.theme = fallback_theme_name(&themes);
        }
        let accent_input = config.custom_accent.clone().unwrap_or_default();
        let selected_folder = config.local_music_dir.clone().map(PathBuf::from);
        let source = SourceKind::from_key(&config.last_source);
        let startup_local_pending = selected_folder.is_some();
        let initial_web_url = source
            .web_service()
            .map(WebService::default_url)
            .unwrap_or_default()
            .to_string();
        tray::init();
        let mut media = MediaManager::new();
        let media_ready = if cfg!(target_os = "windows") {
            false
        } else {
            media.init(None)
        };
        let synced_discord_enabled = config.discord_rpc;
        let discord = DiscordManager::new(config.discord_rpc);
        // Начальный размер окна соответствует сохранённому в конфигурации.
        let initial_window_size = Size::new(config.window_width, config.window_height);
        let mut app = Self {
            audio,
            source,
            tracks: Vec::new(),
            local_tracks: Vec::new(),
            visible: Vec::new(),
            search_query: String::new(),
            selected_folder,
            local_playlists: Vec::new(),
            local_scanned: false,
            is_scanning: false,
            scan_switches_to_local: false,
            scan_cancel: None,
            scan_serial: 0,
            playlists: Vec::new(),
            active_playlist: None,
            loading_playlists: false,
            loading_tracks: false,
            startup_local_pending,
            status: PlayerStatus::default(),
            seek_preview: None,
            upcoming_track_index: None,
            prefetch_requested: false,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            banner: None,
            config,
            accent_input,
            show_hex_palette: false,
            hex_palette_anim: None,
            theme_anim: None,
            // Временные значения: сразу после сборки заменяются палитрой из конфига.
            palette_shown: Palette::from_theme(&ThemeConfig::default(), None, 1.0),
            gradient_shown: GradientFrame::hidden(),
            themes,
            show_settings: false,
            media,
            discord,
            media_ready,
            media_window_requested: false,
            synced_track: None,
            synced_playing: false,
            synced_discord_enabled,
            system_sync_dirty: false,
            cache_size_bytes: cache::cache_size_bytes(),
            last_cache_refresh: Instant::now(),
            cover_key: None,
            cover_handle: None,
            logo_handle: image::Handle::from_bytes(
                include_bytes!("../../assets/logo.png").as_slice(),
            ),
            avatar_stengllozzz: image::Handle::from_bytes(
                include_bytes!("../../assets/avatar_stengllozzz.png").as_slice(),
            ),
            avatar_akinozuru: image::Handle::from_bytes(
                include_bytes!("../../assets/avatar_akinozuru999.png").as_slice(),
            ),
            about_open: false,
            about_anim: None,
            track_details_open: false,
            track_details_anim: None,
            source_switch_anim: None,
            switch_anims: BTreeMap::new(),
            settings_spin: None,
            seek_hovered: false,
            seek_dragging: false,
            seek_expand: None,
            player_anim: None,
            scroll_library: SmoothScrollState::new("library-scroll"),
            scroll_settings: SmoothScrollState::new("settings-scroll"),
            scroll_playlists: SmoothScrollState::new("playlists-scroll"),
            web_player: None,
            web_url_input: initial_web_url.clone(),
            web_url_dirty: false,
            web_current_url: initial_web_url.clone(),
            web_status: "Веб-плеер не запущен".to_string(),
            main_hwnd: None,
            web_slot_bounds: Arc::new(Mutex::new(None)),
            web_bounds_changed: tokio::sync::broadcast::channel(16).0,
            web_command_sender: None,
            web_draw_sent_bounds: Arc::new(Mutex::new(None)),
            web_sent_bounds: None,
            web_sent_visible: None,
            web_autostart: false,
            web_pending_url: initial_web_url.clone(),
            web_restart_pending: false,
            web_auto_reload_token: 0,
            web_auto_reload_serial: 0,
            window_hidden: false,
            window_focused: true,
            window_size: initial_window_size,
            window_size_dirty: false,
            window_resized_at: None,
            window_id: None,
            maximized: false,
            title_bar_last_press: None,
        };
        // Начальные палитра и градиент сразу соответствуют теме из конфига (без анимации).
        app.palette_shown = app.target_palette();
        app.gradient_shown = app.target_gradient_frame();
        app.poll_audio();
        // Восстанавливаем сохранённую громкость локального плеера.
        let saved_volume = app.config.volume.clamp(0.0, 1.0);
        app.status.volume = saved_volume;
        app.send_command(AudioCommand::SetVolume(saved_volume));
        // Если последним источником был онлайн-сервис, планируем запуск встроенного
        // веб-плеера: он стартует, как только iced отрисует область под панелью.
        if app.source.is_web() {
            app.schedule_web_player(&initial_web_url);
            // Таймер автообновления запускаем только при старте сразу на веб-источнике.
            app.arm_web_auto_reload();
        }
        app
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions: Vec<Subscription<Message>> = vec![
            iced::time::every(Duration::from_millis(250)).map(|_| Message::Tick),
            // Отбираем только Moved/Resized/Focused/Unfocused: в window::events()
            // входит RedrawRequested, который иначе вызывал бы цикл перерисовок.
            event::listen_with(Self::window_event),
            window::close_requests().map(Message::WindowCloseRequested),
            event::listen_with(Self::hotkey_event),
            self.media_subscription(),
            // Событийный наблюдатель за `themes/*.toml` для живого hot-reload.
            Self::themes_subscription(),
        ];
        // Пока открыт онлайн-раздел, чаще сверяем границы WebView2
        // с областью-плейсхолдером, чтобы встроенный браузер плавно следовал за вёрсткой.
        if self.source.is_web() && !self.show_settings && !self.window_hidden {
            subscriptions.push(
                iced::time::every(Duration::from_millis(50)).map(|_| Message::WebBoundsTick),
            );
            // Немедленная реакция на изменение области из WebSlot::draw без ожидания таймера.
            subscriptions.push(self.web_bounds_subscription());
        }
        // Одноразовый таймер через 1 секунду после запуска веб-плеера или возврата
        // на веб-вкладку: обновляет страницу вместе с BOUNDS и VISIBLE:true.
        if self.web_auto_reload_token != 0 {
            let token = self.web_auto_reload_token;
            subscriptions.push(Subscription::run_with_id(
                token,
                iced::stream::channel(1, move |mut output| async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let _ = output.send(Message::WebAutoReload(token)).await;
                }),
            ));
        }
        // Анимация точек в баннере процесса: переключение каждые 350 мс.
        if self
            .banner
            .as_ref()
            .is_some_and(|banner| banner.kind == BannerKind::Progress)
        {
            subscriptions.push(
                iced::time::every(PROGRESS_DOTS_INTERVAL).map(|_| Message::BannerDotsTick),
            );
        }
        // Пружинная анимация ~60 FPS работает только в фазах выезда и убирания,
        // чтобы в состоянии покоя не нагружать процессор и видеокарту.
        if self.banner.as_ref().is_some_and(|banner| {
            matches!(
                banner.phase,
                BannerAnimPhase::Entering | BannerAnimPhase::Exiting
            )
        }) {
            subscriptions.push(
                iced::time::every(BANNER_ANIM_INTERVAL).map(|_| Message::BannerAnimTick),
            );
        }
        // Плавное раскрытие/сворачивание карточки шестиугольной палитры цветов.
        if self.hex_palette_anim.is_some() {
            subscriptions.push(
                iced::time::every(BANNER_ANIM_INTERVAL).map(|_| Message::HexPaletteAnimTick),
            );
        }
        // Плавная смена оформления (палитра и градиент): кадры берём у окна
        // (частота обновления экрана) только пока идёт анимация — в покое
        // подписка не создаётся и процессор не нагружается.
        if self.theme_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::ThemeAnimTick));
        }
        // Кадры анимации окна «О программе» берём у окна (по факту перерисовки),
        // только пока идёт полёт логотипа: так движение синхронно с экраном и не
        // зависит от точности системного таймера.
        if self.about_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::AboutAnimTick));
        }
        // Кадры анимации карточки подробностей трека.
        if self.track_details_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::TrackDetailsAnimTick));
        }
        // Кадры перетекания капли между кнопками источников.
        if self.source_switch_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::SourceSwitchAnimTick));
        }
        // Кадры переключения тумблеров в настройках нужны только пока идёт анимация.
        if !self.switch_anims.is_empty() {
            subscriptions.push(window::frames().map(|_| Message::SwitchAnimTick));
        }
        // Кадры поворота шестерёнки кнопки настроек.
        if self.settings_spin.is_some() {
            subscriptions.push(window::frames().map(|_| Message::SettingsAnimTick));
        }
        // Кадры плавного раскрытия перемотки только во время анимации.
        if self.seek_expand.is_some() {
            subscriptions.push(window::frames().map(|_| Message::SeekExpandTick));
        }
        // Кадры выезда и убирания панели управления музыкой.
        if self.player_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::PlayerAnimTick));
        }
        // Кадры инерционного скролла нужны только пока идёт анимация;
        // в покое подписка отсутствует и ресурсы не расходуются.
        if self.has_active_scroll() {
            subscriptions.push(window::frames().map(|_| Message::SmoothScrollTick));
        }
        // Непрерывная лёгкая анимация градиентов на кнопках; когда окно скрыто
        // в трее, подписка не создаётся и ресурсы не расходуются.
        if !self.window_hidden {
            subscriptions.push(
                iced::time::every(BUTTON_ANIM_INTERVAL).map(|_| Message::ButtonAnimTick),
            );
        }
        Subscription::batch(subscriptions)
    }

    /// Подписка на мгновенные уведомления WebSlot об изменении геометрии области.
    fn web_bounds_subscription(&self) -> Subscription<Message> {
        let mut events = self.web_bounds_changed.subscribe();
        Subscription::run_with_id(
            "sib-mrs-web-bounds",
            iced::stream::channel(32, move |mut output| async move {
                loop {
                    match events.recv().await {
                        Ok(()) => {
                            if output.send(Message::WebBoundsTick).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }),
        )
    }

    /// Подписка на системные медиа-кнопки (наушники, клавиатура, оверлей ОС).
    fn media_subscription(&self) -> Subscription<Message> {
        let mut events = self.media.subscribe();
        Subscription::run_with_id(
            "sib-mrs-media-controls",
            iced::stream::channel(32, move |mut output| async move {
                loop {
                    match events.recv().await {
                        Ok(media_event) => {
                            if output.send(Message::MediaControl(media_event)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }),
        )
    }

    /// Подписка на изменения `.toml`-файлов тем и `custom_web.css` в папке `themes/`.
    ///
    /// Использует событийный `notify::recommended_watcher` без периодического
    /// опроса диска. Серия событий от одного сохранения склеивается короткой
    /// паузой, после чего в приложение отправляются `Message::ThemesChanged`
    /// и/или `Message::WebCssChanged` (живое обновление CSS веб-плеера).
    fn themes_subscription() -> Subscription<Message> {
        /// Тип изменения в папке тем.
        #[derive(Debug, Clone, Copy)]
        enum ThemeWatchKind {
            Theme,
            WebCss,
        }

        Subscription::run_with_id(
            "sib-mrs-themes-watcher",
            iced::stream::channel(16, |mut output| async move {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ThemeWatchKind>();
                let watch_dir = themes_dir();
                if let Err(error) = std::fs::create_dir_all(&watch_dir) {
                    eprintln!("Не удалось создать папку тем для наблюдения: {error}");
                    return;
                }
                let mut watcher = match notify::recommended_watcher(
                    move |result: notify::Result<notify::Event>| {
                        let Ok(event) = result else {
                            return;
                        };
                        let kind = if theme_event_is_relevant(&event) {
                            ThemeWatchKind::Theme
                        } else if web_css_event_is_relevant(&event) {
                            ThemeWatchKind::WebCss
                        } else {
                            return;
                        };
                        let _ = tx.send(kind);
                    },
                ) {
                    Ok(watcher) => watcher,
                    Err(error) => {
                        eprintln!("Не удалось создать наблюдатель за темами: {error}");
                        return;
                    }
                };
                if let Err(error) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
                    eprintln!("Не удалось отслеживать папку тем: {error}");
                    return;
                }
                // Наблюдатель должен оставаться живым до завершения потока подписки.
                let _watcher = watcher;
                while rx.recv().await.is_some() {
                    tokio::time::sleep(THEMES_DEBOUNCE).await;
                    // Забираем накопившиеся за паузу события, чтобы обработать их один раз.
                    let mut themes_changed = false;
                    let mut css_changed = false;
                    while let Ok(kind) = rx.try_recv() {
                        match kind {
                            ThemeWatchKind::Theme => themes_changed = true,
                            ThemeWatchKind::WebCss => css_changed = true,
                        }
                    }
                    if themes_changed && output.send(Message::ThemesChanged).await.is_err() {
                        break;
                    }
                    if css_changed && output.send(Message::WebCssChanged).await.is_err() {
                        break;
                    }
                }
            }),
        )
    }

    /// Отбирает только события геометрии и фокуса главного окна.
    fn window_event(
        event: event::Event,
        _status: event::Status,
        window_id: window::Id,
    ) -> Option<Message> {
        let event::Event::Window(window_event) = event else {
            return None;
        };
        match window_event {
            window::Event::Opened { .. } => Some(Message::WindowAttached(Some(window_id))),
            window::Event::Moved(_) => Some(Message::WindowMoved),
            window::Event::Resized(size) => Some(Message::WindowResized(size)),
            window::Event::Focused => Some(Message::WindowFocusChanged(true)),
            window::Event::Unfocused => Some(Message::WindowFocusChanged(false)),
            _ => None,
        }
    }

    /// Обрабатывает только клавиши, не захваченные сфокусированным полем ввода.
    fn hotkey_event(
        event: event::Event,
        status: event::Status,
        _window: window::Id,
    ) -> Option<Message> {
        if status != event::Status::Ignored {
            return None;
        }
        let event::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event
        else {
            return None;
        };
        if modifiers.control() {
            if matches!(key.as_ref(), Key::Character("f") | Key::Character("F")) {
                return Some(Message::HotkeyFocusSearch);
            }
            return None;
        }
        match key.as_ref() {
            Key::Named(Named::Escape) => Some(Message::HotkeyEscape),
            Key::Named(Named::Space) => Some(Message::HotkeyPlayPause),
            Key::Named(Named::ArrowRight) => Some(Message::HotkeySeek(5.0)),
            Key::Named(Named::ArrowLeft) => Some(Message::HotkeySeek(-5.0)),
            _ => None,
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        // Кадр анимации панели управления музыкой обрабатываем отдельно:
        // по завершении просто снимаем активную анимацию.
        if matches!(&message, Message::PlayerAnimTick) {
            let now = Instant::now();
            if self
                .player_anim
                .is_some_and(|anim| anim.is_finished(now))
            {
                self.player_anim = None;
            }
            return Task::none();
        }
        // Запоминаем видимость панели до обработки сообщения, чтобы затем
        // плавно анимировать любое переключение между вкладками и настройками.
        let before_visible = self.player_should_show();
        let before_value = self.player_visibility_value(Instant::now());
        let task = self.update_inner(message);
        let after_visible = self.player_should_show();
        if before_visible != after_visible {
            self.start_player_anim(before_value, after_visible, Instant::now());
        }
        task
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ChooseFolder => {
                if self.is_scanning {
                    return Task::none();
                }
                if let Some(folder) = rfd::FileDialog::new()
                    .set_title("Выберите папку с музыкой")
                    .pick_folder()
                {
                    self.selected_folder = Some(folder.clone());
                    self.config.local_music_dir = Some(folder.display().to_string());
                    self.config.last_source = "local".into();
                    self.save_config();
                    self.local_scanned = false;
                    self.local_playlists.clear();
                    return self.start_local_scan(folder, true, "Сканирование песен");
                }
            }
            Message::RefreshLocalLibrary => {
                // Кнопка «Обновить» закрывает настройки и переключает на «Локально».
                self.start_settings_spin(0.0);
                self.show_settings = false;
                if self.source != SourceKind::Local {
                    self.clear_web_slot_bounds();
                    self.stop_web_player();
                }
                self.source = SourceKind::Local;
                self.config.last_source = "local".into();
                self.save_config();
                self.active_playlist = None;
                self.dismiss_banner();
                self.playlists = self.local_playlists.clone();
                self.loading_playlists = false;
                self.loading_tracks = false;
                self.tracks = self.local_tracks.clone();
                self.search_query.clear();
                self.rebuild_visible();
                self.send_command(AudioCommand::SetPlaylist(self.tracks.clone()));
                if !self.local_tracks.is_empty() {
                    self.active_playlist = Some("all".into());
                }
                if let Some(folder) = self.selected_folder.clone() {
                    return self.start_local_scan(folder, true, "Сканирование песен");
                }
                self.show_error("Выберите папку с музыкой, чтобы обновить локальную библиотеку.");
            }
            Message::CancelLocalScan => {
                if self.is_scanning {
                    if let Some(cancel) = self.scan_cancel.take() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    self.is_scanning = false;
                    self.scan_switches_to_local = false;
                    // Сдвигаем поколение, чтобы завершившийся позже результат
                    // отменённой задачи не изменил состояние библиотеки.
                    self.scan_serial = self.scan_serial.wrapping_add(1);
                    if self.scan_serial == 0 {
                        self.scan_serial = 1;
                    }
                    self.show_info(providers::LOCAL_SCAN_CANCELLED);
                }
            }
            Message::FolderScanned(scan_id, result) => {
                // Результат отменённой или заменённой новой задачей не применяем.
                if scan_id != self.scan_serial || !self.is_scanning {
                    return Task::none();
                }
                self.is_scanning = false;
                self.scan_cancel = None;
                let switch = std::mem::take(&mut self.scan_switches_to_local);
                match result {
                    Ok(tracks) => {
                        self.local_scanned = true;
                        let count = tracks.len();
                        self.local_tracks = tracks.clone();
                        self.local_playlists = match &self.selected_folder {
                            Some(root) => LocalProvider::playlists_from_tracks(root, &tracks),
                            None => Vec::new(),
                        };
                        let switched_to_local = switch || self.source == SourceKind::Local;
                        if switched_to_local {
                            // Уходя с онлайн-вкладки, сразу выгружаем WebView2 из памяти.
                            if self.source.is_web() {
                                self.clear_web_slot_bounds();
                                self.stop_web_player();
                            }
                            self.source = SourceKind::Local;
                            self.config.last_source = "local".into();
                            self.save_config();
                            self.tracks = tracks;
                            self.playlists = self.local_playlists.clone();
                            self.active_playlist = Some("all".into());
                            self.search_query.clear();
                            self.rebuild_visible();
                            if count == 0 {
                                self.show_error(
                                    "В выбранной папке не найдено аудиофайлов MP3, FLAC, OGG или WAV.",
                                );
                            } else {
                                self.finish_progress();
                            }
                            self.send_command(AudioCommand::SetPlaylist(self.tracks.clone()));
                        } else {
                            // Фоновое сканирование завершилось, не меняя активную веб-вкладку.
                            self.finish_progress();
                        }
                    }
                    Err(error) => {
                        self.local_scanned = false;
                        if error == providers::LOCAL_SCAN_CANCELLED {
                            self.show_info(providers::LOCAL_SCAN_CANCELLED);
                        } else {
                            self.show_error(error);
                        }
                    }
                }
            }
            Message::SearchChanged(query) => {
                self.search_query = query;
                self.rebuild_visible();
            }
            Message::SearchSubmit => {
                if let Some(service) = self.source.web_service() {
                    self.show_error(format!(
                        "Поиск доступен в окне встроенного веб-плеера «{}».",
                        service.title()
                    ));
                    return Task::none();
                }
                self.rebuild_visible();
                if !self.search_query.trim().is_empty() {
                    // Локальный поиск мгновенный, но баннер процесса держим минимум секунду.
                    self.show_progress("Поиск треков");
                    self.finish_progress();
                }
                return Task::none();
            }
            Message::SelectSource(source) => {
                // Выбор вкладки/иконки в сайдбаре всегда закрывает настройки,
                // если они были открыты, и сразу применяет выбранный источник.
                self.dismiss_track_details();
                self.start_settings_spin(0.0);
                self.show_settings = false;
                self.reset_seek_expand();
                // Скрытые в настройках источники нельзя выбрать даже программно.
                if !self.config.source_enabled(source.key()) {
                    return Task::none();
                }
                let previous_source = self.source;
                // При переключении любой вкладки старый процесс WebView2 полностью
                // закрывается; для новой веб-вкладки позже запускается свой процесс.
                if source != previous_source {
                    self.clear_web_slot_bounds();
                    self.stop_web_player();
                    // В сайдбаре запускаем перетекание активной подсветки
                    // от старой кнопки к новой; в скрытом сайдбаре оно не нужно.
                    self.source_switch_anim = if self.config.sidebar_mode == "hidden" {
                        None
                    } else {
                        Some(SourceSwitchAnim {
                            from: previous_source,
                            to: source,
                            started_at: Instant::now(),
                        })
                    };
                }
                self.source = source;
                self.config.last_source = source.key().into();
                self.save_config();
                self.active_playlist = None;
                self.dismiss_banner();
                if self.is_scanning {
                    // Сканирование продолжается в фоне — сохраняем индикатор процесса.
                    self.show_scan_progress();
                }
                self.playlists.clear();
                self.loading_playlists = false;
                self.loading_tracks = false;
                match source {
                    SourceKind::Local => {
                        self.tracks = self.local_tracks.clone();
                        self.playlists = self.local_playlists.clone();
                        self.search_query.clear();
                        self.rebuild_visible();
                        self.send_command(AudioCommand::SetPlaylist(self.tracks.clone()));
                        if !self.local_tracks.is_empty() {
                            self.active_playlist = Some("all".into());
                        }
                        if self.selected_folder.is_none() {
                            self.show_error(
                                "Выберите папку с музыкой, чтобы увидеть локальные плейлисты.",
                            );
                        } else if !self.local_scanned && !self.is_scanning {
                            if let Some(folder) = self.selected_folder.clone() {
                                return self.start_local_scan(folder, true, "Сканирование песен");
                            }
                        } else if self.local_scanned && self.local_tracks.is_empty() {
                            self.show_error("В локальной папке не найдено аудиофайлов.");
                        }
                    }
                    _ => {
                        let Some(service) = source.web_service() else {
                            return Task::none();
                        };
                        // Веб-плеер сам отображает библиотеку, поиск и плейлисты.
                        self.tracks.clear();
                        self.visible.clear();
                        self.search_query.clear();
                        // Локальный аудиопоток не должен звучать одновременно с веб-плеером.
                        if self.status.current_track.is_some() && self.status.is_playing {
                            self.status.is_playing = false;
                            self.send_command(AudioCommand::TogglePause);
                            self.system_sync_dirty = true;
                            self.sync_system_status();
                        }
                        if previous_source != source
                            || self
                                .web_player
                                .as_ref()
                                .is_some_and(|process| process.service() != service)
                        {
                            // При входе в раздел открываем стартовую страницу выбранного сервиса.
                            let url = service.default_url().to_string();
                            self.reset_web_url(&url);
                            self.schedule_web_player(&url);
                        } else if self.web_player.is_none() && !self.web_autostart {
                            // Повторный выбор раздела перезапускает закрытый веб-плеер.
                            if let Some(url) = self.web_resume_url() {
                                self.schedule_web_player(&url);
                            }
                        } else {
                            self.sync_web_player();
                        }
                        // Автообновление страницы через 1 секунду нужно только при
                        // переключении на другую веб-вкладку, а не при каждом показе.
                        if previous_source != source {
                            self.arm_web_auto_reload();
                        }
                        return Task::none();
                    }
                }
            }
            Message::SelectPlaylist(playlist) => {
                self.start_settings_spin(0.0);
                self.show_settings = false;
                return self.load_playlist_tracks(playlist);
            }
            Message::PlaylistTracksLoaded(source, result) => {
                if self.source != source {
                    return Task::none();
                }
                self.loading_tracks = false;
                match result {
                    Ok(tracks) => {
                        let count = tracks.len();
                        self.tracks = tracks;
                        self.rebuild_visible();
                        self.send_command(AudioCommand::SetPlaylist(self.tracks.clone()));
                        if count == 0 {
                            self.show_error("В плейлисте нет треков.");
                        } else {
                            self.finish_progress();
                        }
                    }
                    Err(error) => self.show_error(error),
                }
            }
            Message::PlayTrack(track) => {
                self.dismiss_track_details();
                self.seek_preview = None;
                self.prefetch_requested = false;
                self.upcoming_track_index = None;
                self.status.current_track = Some(track.clone());
                self.status.position = 0.0;
                self.status.is_playing = true;
                self.system_sync_dirty = true;
                self.dismiss_banner();
                self.send_command(AudioCommand::Play(track));
                self.sync_system_status();
            }
            Message::TogglePause => {
                if self.status.current_track.is_some() {
                    self.status.is_playing = !self.status.is_playing;
                    self.system_sync_dirty = true;
                    self.send_command(AudioCommand::TogglePause);
                    self.sync_system_status();
                }
            }
            Message::ToggleShuffle => {
                self.shuffle = !self.shuffle;
                self.send_command(AudioCommand::SetShuffle(self.shuffle));
            }
            Message::CycleRepeat => {
                self.repeat_mode = match self.repeat_mode {
                    RepeatMode::Off => RepeatMode::All,
                    RepeatMode::All => RepeatMode::One,
                    RepeatMode::One => RepeatMode::Off,
                };
                self.send_command(AudioCommand::SetRepeatMode(self.repeat_mode));
            }
            Message::Next => {
                self.dismiss_track_details();
                self.seek_preview = None;
                self.prefetch_requested = false;
                // Мгновенно показываем следующий трек, не дожидаясь дебаунса.
                if let Some(index) = self.upcoming_track_index.take() {
                    if let Some(track) = self.tracks.get(index).cloned() {
                        self.status.current_track = Some(track);
                        self.status.position = 0.0;
                        self.status.is_playing = true;
                    }
                }
                self.system_sync_dirty = true;
                self.send_command(AudioCommand::Next);
                self.sync_system_status();
            }
            Message::Prev => {
                self.dismiss_track_details();
                self.seek_preview = None;
                self.prefetch_requested = false;
                // В обычном порядке сразу показываем предыдущий трек.
                if !self.shuffle {
                    let previous = self.status.current_track.as_ref().and_then(|current| {
                        let index = self.tracks.iter().position(|t| t.same_as(current))?;
                        let length = self.tracks.len();
                        (length > 0).then(|| (index + length - 1) % length)
                    });
                    if let Some(track) = previous.and_then(|index| self.tracks.get(index).cloned()) {
                        self.status.current_track = Some(track);
                        self.status.position = 0.0;
                        self.status.is_playing = true;
                    }
                }
                self.upcoming_track_index = None;
                self.system_sync_dirty = true;
                self.send_command(AudioCommand::Prev);
                self.sync_system_status();
            }
            Message::SeekChanged(position) => {
                // Нажатие или перетаскивание ползунка сразу раскрывает перемотку.
                // Флаг перетаскивания нужен только для нажатия без предварительного
                // наведения (например, касанием), чтобы не «залипать» после клавиш.
                let now = Instant::now();
                let from = self.seek_expand_value(now);
                if !self.seek_hovered {
                    self.seek_dragging = true;
                }
                self.start_seek_expand_anim(from, true, now);
                if self.status.current_track.is_some() {
                    let duration = self.current_duration();
                    let position = if duration > 0.0 {
                        position.clamp(0.0, duration)
                    } else {
                        position.max(0.0)
                    };
                    self.seek_preview = Some(position);
                }
            }
            Message::SeekReleased => {
                if let Some(position) = self.seek_preview.take() {
                    if self.status.current_track.is_some() {
                        self.status.position = position;
                        self.system_sync_dirty = true;
                        self.send_command(AudioCommand::Seek(position));
                        self.sync_system_status();
                    }
                }
                // После отпускания ползунок остаётся раскрытым, пока курсор над зоной.
                let now = Instant::now();
                let from = self.seek_expand_value(now);
                self.seek_dragging = false;
                let expanded = self.seek_hovered;
                self.start_seek_expand_anim(from, expanded, now);
            }
            Message::SeekHover(hovered) => {
                let now = Instant::now();
                let from = self.seek_expand_value(now);
                self.seek_hovered = hovered;
                let expanded = self.seek_hovered || self.seek_dragging;
                self.start_seek_expand_anim(from, expanded, now);
            }
            Message::SeekExpandTick => {
                let now = Instant::now();
                if self
                    .seek_expand
                    .is_some_and(|anim| anim.is_finished(now))
                {
                    self.seek_expand = None;
                }
            }
            Message::VolumeChanged(volume) => {
                let volume = if volume.is_finite() {
                    volume.clamp(0.0, 1.0)
                } else {
                    self.status.volume
                };
                self.status.volume = volume;
                self.config.volume = volume;
                self.save_config();
                self.send_command(AudioCommand::SetVolume(volume));
            }
            Message::SelectTheme(name) => {
                if self.themes.contains_key(&name) {
                    self.config.theme = name;
                    self.save_config();
                    self.sync_theme_transition();
                    self.dismiss_banner();
                }
            }
            Message::SelectAccent(accent) => {
                self.config.custom_accent = accent.as_deref().and_then(normalize_hex_color);
                self.accent_input = self.config.custom_accent.clone().unwrap_or_default();
                self.save_config();
                self.sync_theme_transition();
                self.dismiss_banner();
            }
            Message::AccentInputChanged(value) => {
                // Автоматически подставляем «#», если пользователь ввёл HEX без решётки.
                let trimmed = value.trim();
                self.accent_input = if trimmed.is_empty() || trimmed.starts_with('#') {
                    trimmed.to_string()
                } else {
                    format!("#{trimmed}")
                };
            }
            Message::ApplyCustomAccent => {
                let value = self.accent_input.trim();
                if value.is_empty() {
                    // Пустое поле возвращает акцент из файла активной темы.
                    self.config.custom_accent = None;
                    self.accent_input.clear();
                    self.save_config();
                    self.sync_theme_transition();
                    self.dismiss_banner();
                } else if let Some(color) = normalize_hex_color(value) {
                    self.accent_input = color.clone();
                    self.config.custom_accent = Some(color);
                    self.save_config();
                    self.sync_theme_transition();
                    self.dismiss_banner();
                } else {
                    self.show_error(
                        "Неверный формат цвета. Введите HEX-цвет, например #30D158 или #FA2D48.",
                    );
                }
            }
            Message::OpenThemesFolder => match open_themes_folder() {
                Ok(()) => self.dismiss_banner(),
                Err(error) => {
                    self.show_error(format!("Не удалось открыть папку тем: {error}"));
                }
            },
            Message::OpenWebCssEditor => match open_web_css_editor() {
                Ok(()) => self.dismiss_banner(),
                Err(error) => {
                    self.show_error(format!(
                        "Не удалось открыть файл CSS веб-плееров: {error}"
                    ));
                }
            },
            Message::ThemesChanged => {
                self.reload_themes();
            }
            Message::WebCssChanged => {
                self.push_custom_css_to_web_player();
            }
            Message::SelectPlayerPosition(position) => {
                self.config.player_position = if position == "top" { "top" } else { "bottom" }.into();
                self.save_config();
                self.dismiss_banner();
            }
            Message::SelectSidebarMode(mode) => {
                self.config.sidebar_mode = match mode.trim().to_lowercase().as_str() {
                    "compact" => "compact".to_string(),
                    "hidden" => "hidden".to_string(),
                    _ => "full".to_string(),
                };
                // Поддерживаем устаревший флаг синхронизированным с новым режимом.
                self.config.show_sidebar = self.config.sidebar_mode != "hidden";
                // При смене режима сайдбара геометрия кнопок меняется,
                // поэтому незавершённую анимацию переключения сбрасываем.
                self.source_switch_anim = None;
                self.save_config();
                self.dismiss_banner();
                // Ширина области под веб-плеер изменилась — пересчитываем BOUNDS.
                self.refresh_web_slot_geometry();
            }
            Message::SelectUiDensity(density) => {
                self.config.ui_density = match density.trim().to_lowercase().as_str() {
                    "compact" => "compact".to_string(),
                    "spacious" => "spacious".to_string(),
                    _ => "normal".to_string(),
                };
                self.save_config();
                self.sync_theme_transition();
                self.dismiss_banner();
                // Размеры элементов изменились — пересчитываем область WebSlot.
                self.refresh_web_slot_geometry();
            }
            Message::SelectButtonShape(shape) => {
                self.config.button_shape = match shape.trim().to_lowercase().as_str() {
                    "rounded" => "rounded".to_string(),
                    "round" => "round".to_string(),
                    _ => "drop".to_string(),
                };
                set_button_shape(&self.config.button_shape);
                self.save_config();
                self.dismiss_banner();
            }
            Message::SelectWindowEffect(effect) => {
                self.config.window_effect = match effect.trim().to_lowercase().as_str() {
                    "glass" | "acrylic" | "mica" => WINDOW_EFFECT_GLASS.to_string(),
                    _ => WINDOW_EFFECT_NONE.to_string(),
                };
                self.save_config();
                self.sync_theme_transition();
                self.dismiss_banner();
            }
            Message::WindowOpacityChanged(opacity) => {
                // Ползунок прозрачности активен только при выбранном режиме «Стекло».
                if self.config.window_effect == WINDOW_EFFECT_GLASS && opacity.is_finite() {
                    self.config.window_opacity = opacity.clamp(WINDOW_OPACITY_MIN, WINDOW_OPACITY_MAX);
                    self.save_config();
                    // Прозрачность подложки меняется мгновенно вслед за ползунком.
                    self.apply_theme_immediately();
                    self.dismiss_banner();
                }
            }
            Message::ToggleSource(source) => {
                let key = source.key();
                let currently_enabled = self.config.source_enabled(key);
                // Минимум один источник должен всегда оставаться включённым.
                if currently_enabled && self.config.enabled_sources.len() <= 1 {
                    self.show_info("Должен остаться хотя бы один источник в меню.");
                    return Task::none();
                }
                // Запускаем анимацию бегунка до изменения состояния в конфиге.
                self.start_switch_anim(
                    SwitchKey::Source(key),
                    currently_enabled,
                    !currently_enabled,
                );
                if currently_enabled {
                    self.config.enabled_sources.retain(|item| item != key);
                } else {
                    // Собираем список в каноническом порядке, чтобы меню не «прыгало».
                    let mut next_enabled = Vec::new();
                    for candidate in SourceKind::ALL {
                        let candidate_key = candidate.key();
                        if self.config.source_enabled(candidate_key) || candidate_key == key {
                            next_enabled.push(candidate_key.to_string());
                        }
                    }
                    self.config.enabled_sources = next_enabled;
                }
                let need_switch = !self.config.source_enabled(self.source.key());
                self.save_config();
                self.dismiss_banner();
                // Если отключён текущий активный источник, переключаемся на первый доступный.
                let mut task = Task::none();
                if need_switch {
                    if let Some(next_key) = self.config.enabled_sources.first().cloned() {
                        task = self.update(Message::SelectSource(SourceKind::from_key(&next_key)));
                    }
                }
                self.refresh_web_slot_geometry();
                return task;
            }
            Message::ToggleHexPalette => {
                let now = Instant::now();
                if self.show_hex_palette {
                    self.show_hex_palette = false;
                    self.hex_palette_anim = Some(HexPaletteAnim {
                        started_at: now,
                        opening: false,
                    });
                } else {
                    self.show_hex_palette = true;
                    self.hex_palette_anim = Some(HexPaletteAnim {
                        started_at: now,
                        opening: true,
                    });
                }
                self.dismiss_banner();
            }
            Message::CloseHexPalette => {
                // Кнопка «Готово» только сворачивает уже открытую карточку с анимацией.
                if self.show_hex_palette {
                    self.show_hex_palette = false;
                    self.hex_palette_anim = Some(HexPaletteAnim {
                        started_at: Instant::now(),
                        opening: false,
                    });
                }
                self.dismiss_banner();
            }
            Message::HexPaletteAnimTick => {
                if let Some(anim) = self.hex_palette_anim {
                    if anim.started_at.elapsed() >= HEX_PALETTE_ANIM_DURATION {
                        self.hex_palette_anim = None;
                    }
                }
            }
            Message::ThemeAnimTick => {
                let now = Instant::now();
                if let Some(anim) = self.theme_anim {
                    if anim.is_finished(now) {
                        // Анимация завершена: фиксируем конечные палитру и градиент,
                        // после чего подписка на кадры окна автоматически снимается.
                        self.palette_shown = anim.to_palette;
                        self.gradient_shown = anim.to_gradient;
                        self.theme_anim = None;
                    } else {
                        self.palette_shown = self.palette_at(now);
                        self.gradient_shown = self.gradient_frame_at(now);
                    }
                }
            }
            Message::OpenSettings => {
                // Повторный клик по шестерёнке закрывает настройки и возвращает
                // на предыдущую вкладку (источник).
                if self.show_settings {
                    return self.update(Message::CloseSettings);
                }
                self.dismiss_track_details();
                // Процесс веб-плеера не завершаем: музыка из онлайн-сервиса
                // продолжает играть в фоне, а окно WebView2 временно скрывается.
                self.cancel_web_auto_reload();
                self.start_settings_spin(SETTINGS_SPIN_ANGLE);
                self.show_settings = true;
                self.reset_seek_expand();
                if self.web_player.is_some() {
                    self.set_web_visible(false);
                }
                self.cache_size_bytes = cache::cache_size_bytes();
                self.last_cache_refresh = Instant::now();
                self.dismiss_banner();
            }
            Message::CloseSettings => {
                self.start_settings_spin(0.0);
                self.show_settings = false;
                self.dismiss_banner();
                if self.window_hidden {
                    return Task::none();
                }
                let Some(service) = self.source.web_service() else {
                    self.web_restart_pending = false;
                    return Task::none();
                };
                let player_matches = self
                    .web_player
                    .as_ref()
                    .is_some_and(|process| process.service() == service);
                if self.web_restart_pending && player_matches {
                    // В настройках менялись расширения: перезапускаем процесс
                    // с текущим адресом, чтобы применить новые параметры.
                    self.web_restart_pending = false;
                    let url = self.current_web_url_or_default(service);
                    self.schedule_web_player(&url);
                    return Task::none();
                }
                self.web_restart_pending = false;
                if player_matches {
                    // Процесс не перезапускаем: сразу показываем его и отправляем
                    // актуальные физические BOUNDS вместе с VISIBLE:true.
                    self.web_sent_bounds = None;
                    self.web_sent_visible = None;
                    self.reset_web_draw_bounds();
                    self.sync_web_player();
                    if self.web_player.is_some() {
                        // При выходе из настроек не перезагружаем страницу:
                        // только показываем её и отправляем актуальные BOUNDS.
                        self.set_web_visible(true);
                    }
                } else if let Some(url) = self.web_resume_url() {
                    // Процесса нет (например, он был закрыт) — запускаем заново.
                    self.schedule_web_player(&url);
                }
            }
            Message::WindowCloseRequested(id) => {
                // Не оставляем открытую карточку трека при закрытии окна.
                self.track_details_open = false;
                self.track_details_anim = None;
                // Не теряем изменённый размер окна при быстром закрытии после ресайза.
                if self.window_size_dirty {
                    self.save_config();
                }
                // При сворачивании в трей или закрытии окна выгружаем WebView2 из памяти.
                if self.config.minimize_to_tray {
                    self.window_hidden = true;
                    self.stop_web_player();
                    return window::change_mode(id, window::Mode::Hidden);
                }
                self.shutdown_integrations();
                return window::close(id);
            }
            Message::WindowAttached(id) => {
                if let Some(id) = id {
                    self.window_id = Some(id);
                    if let Some(hwnd) = self.main_hwnd {
                        self.maximized = main_window_is_maximized(hwnd);
                    } else {
                        return window::get_maximized(id).map(Message::WindowMaximizedChanged);
                    }
                }
            }
            Message::TitleBarPressed => {
                let now = Instant::now();
                let is_double_click = self.title_bar_last_press.is_some_and(|at| {
                    now.saturating_duration_since(at) <= Duration::from_millis(450)
                });
                if is_double_click {
                    self.title_bar_last_press = None;
                    return self.toggle_maximize_window();
                }
                self.title_bar_last_press = Some(now);
                if let Some(id) = self.window_id {
                    return window::drag(id);
                }
            }
            Message::TitleBarMinimize => {
                if let Some(id) = self.window_id {
                    return window::minimize(id, true);
                }
            }
            Message::TitleBarToggleMaximize => {
                return self.toggle_maximize_window();
            }
            Message::TitleBarClose => {
                if let Some(id) = self.window_id {
                    return self.update(Message::WindowCloseRequested(id));
                }
            }
            Message::WindowMaximizedChanged(maximized) => {
                self.maximized = maximized;
                self.update_window_rounding();
            }
            Message::WindowResizeStart(direction) => {
                // Изменение размера за край ведёт сама Windows; в развёрнутом окне оно не нужно.
                if !self.maximized {
                    if let Some(hwnd) = self.main_hwnd {
                        start_native_window_resize(hwnd, direction);
                    }
                }
            }
            Message::MediaWindowHandle(hwnd) => {
                self.media_window_requested = false;
                if let Some(hwnd) = hwnd {
                    self.main_hwnd = Some(hwnd);
                    self.maximized = main_window_is_maximized(hwnd);
                    // Сразу применяем скругление внешних углов окна.
                    self.update_window_rounding();
                }
                if cfg!(target_os = "windows") && hwnd.is_none() {
                    return Task::none();
                }
                let initialized = self.media.init(hwnd);
                self.media_ready = true;
                if initialized {
                    self.system_sync_dirty = true;
                    self.sync_system_status();
                }
                // HWND получен — встраиваем WebView2 в отрисованную область.
                self.sync_web_player();
            }
            Message::MediaControl(event) => {
                return self.handle_media_control(event);
            }
            Message::ToggleMinimizeToTray => {
                let current = self.config.minimize_to_tray;
                self.start_switch_anim(SwitchKey::MinimizeToTray, current, !current);
                self.config.minimize_to_tray = !current;
                self.save_config();
                self.dismiss_banner();
            }
            Message::ToggleDiscordRpc => {
                let current = self.config.discord_rpc;
                self.start_switch_anim(SwitchKey::DiscordRpc, current, !current);
                self.config.discord_rpc = !current;
                self.save_config();
                self.dismiss_banner();
                self.sync_system_status();
            }
            Message::HotkeyPlayPause => {
                return self.update(Message::TogglePause);
            }
            Message::HotkeySeek(delta) => {
                self.seek_relative(delta);
            }
            Message::HotkeyFocusSearch => {
                return text_input::focus(text_input::Id::new("library-search"));
            }
            Message::ToggleAdguard => {
                self.dismiss_banner();
                let current = self.config.enable_adguard;
                self.start_switch_anim(SwitchKey::Adguard, current, !current);
                self.config.enable_adguard = !current;
                self.save_config();
                // Если веб-плеер открыт, перезапускаем его для немедленного применения.
                self.restart_web_player_if_active();
            }
            Message::ToggleVkStyles => {
                self.dismiss_banner();
                let current = self.config.enable_vkstyles;
                self.start_switch_anim(SwitchKey::VkStyles, current, !current);
                self.config.enable_vkstyles = !current;
                self.save_config();
                // Если веб-плеер открыт, перезапускаем его для немедленного применения.
                self.restart_web_player_if_active();
            }
            Message::BannerDotsTick => {
                self.advance_banner_dots();
            }
            Message::BannerAnimTick => {
                self.advance_banner_animation();
            }
            Message::ButtonAnimTick => {}
            Message::SourceSwitchAnimTick => {
                if let Some(anim) = self.source_switch_anim {
                    if Instant::now().saturating_duration_since(anim.started_at)
                        >= SOURCE_SWITCH_ANIM_DURATION
                    {
                        self.source_switch_anim = None;
                    }
                }
            }
            Message::SwitchAnimTick => {
                let now = Instant::now();
                self.switch_anims.retain(|_, anim| {
                    now.saturating_duration_since(anim.started_at) < SWITCH_ANIM_DURATION
                });
            }
            Message::SettingsAnimTick => {
                if let Some(anim) = self.settings_spin {
                    if Instant::now().saturating_duration_since(anim.started_at)
                        >= SETTINGS_SPIN_DURATION
                    {
                        self.settings_spin = None;
                    }
                }
            }
            Message::SmoothScrollWheel { area, delta_y } => {
                let now = Instant::now();
                self.scroll_state_mut(area).scroll_by_wheel(delta_y, now);
            }
            Message::SmoothScrollStop { area } => {
                self.scroll_state_mut(area).stop();
            }
            Message::SmoothScrollViewport {
                area,
                y,
                max_scroll_y,
            } => {
                self.scroll_state_mut(area)
                    .sync_from_viewport(y, max_scroll_y);
            }
            Message::SmoothScrollTick => {
                let now = Instant::now();
                let mut tasks = Vec::new();
                for area in [
                    SmoothScrollArea::Library,
                    SmoothScrollArea::Settings,
                    SmoothScrollArea::Playlists,
                ] {
                    let state = self.scroll_state_mut(area);
                    if state.tick(now).is_some() {
                        tasks.push(state.scroll_task());
                    }
                }
                return Task::batch(tasks);
            }
            Message::OpenAbout => {
                if !self.about_overlay_visible() && !self.track_details_overlay_visible() {
                    self.about_open = true;
                    // Встроенный браузер — отдельное нативное окно, поэтому на
                    // время показа оверлея его прячем. Пока оно скрывается,
                    // выдерживаем короткую паузу, чтобы анимация не прошла
                    // под перекрывающим её окном браузера.
                    let delay = if self.web_player.is_some() && self.web_sent_visible == Some(true)
                    {
                        ABOUT_WEB_HIDE_DELAY
                    } else {
                        Duration::ZERO
                    };
                    self.about_anim = Some(AboutAnim {
                        started_at: Instant::now() + delay,
                        opening: true,
                    });
                    self.dismiss_banner();
                    if self.web_player.is_some() {
                        self.set_web_visible(false);
                    }
                }
            }
            Message::CloseAbout => {
                if self.about_open || self.about_anim.is_some_and(|anim| anim.opening) {
                    self.about_open = false;
                    self.about_anim = Some(AboutAnim {
                        started_at: Instant::now(),
                        opening: false,
                    });
                    self.dismiss_banner();
                }
            }
            Message::AboutAnimTick => {
                if let Some(anim) = self.about_anim {
                    if Instant::now().saturating_duration_since(anim.started_at)
                        >= ABOUT_ANIM_DURATION
                    {
                        self.about_anim = None;
                        if !anim.opening {
                            // Возвращаем веб-плеер после завершения анимации закрытия.
                            self.sync_web_player();
                            if self.web_player.is_some() {
                                self.set_web_visible(true);
                            }
                        }
                    }
                }
            }
            Message::AboutNoop => {}
            Message::OpenTrackDetails => {
                if !self.track_details_overlay_visible()
                    && !self.about_overlay_visible()
                    && !self.show_settings
                    && self.status.current_track.is_some()
                {
                    // Как и у окна «О программе», WebView2 — отдельное нативное окно:
                    // на время показа карточки прячем его и даём короткую паузу.
                    let delay = if self.web_player.is_some() && self.web_sent_visible == Some(true)
                    {
                        TRACK_DETAILS_WEB_HIDE_DELAY
                    } else {
                        Duration::ZERO
                    };
                    self.track_details_open = true;
                    self.track_details_anim = Some(TrackDetailsAnim {
                        started_at: Instant::now() + delay,
                        opening: true,
                    });
                    self.dismiss_banner();
                    if self.web_player.is_some() {
                        self.set_web_visible(false);
                    }
                }
            }
            Message::CloseTrackDetails => {
                if self.track_details_open
                    || self.track_details_anim.is_some_and(|anim| anim.opening)
                {
                    self.track_details_open = false;
                    self.track_details_anim = Some(TrackDetailsAnim {
                        started_at: Instant::now(),
                        opening: false,
                    });
                    self.dismiss_banner();
                }
            }
            Message::TrackDetailsAnimTick => {
                if let Some(anim) = self.track_details_anim {
                    if Instant::now().saturating_duration_since(anim.started_at)
                        >= TRACK_DETAILS_ANIM_DURATION
                    {
                        self.track_details_anim = None;
                        if !anim.opening {
                            // Возвращаем веб-плеер только если ему можно быть видимым.
                            self.sync_web_player();
                            if self.web_player.is_some() {
                                let visible = self.web_should_be_visible();
                                self.set_web_visible(visible);
                            }
                        }
                    }
                }
            }
            Message::TrackDetailsNoop => {}
            Message::HotkeyEscape => {
                if self.track_details_overlay_visible() {
                    if self.track_details_open
                        || self.track_details_anim.is_some_and(|anim| anim.opening)
                    {
                        return self.update(Message::CloseTrackDetails);
                    }
                } else if self.about_overlay_visible() {
                    return self.update(Message::CloseAbout);
                }
            }
            Message::ClearCoverCache => {
                match cache::clear_cache() {
                    Ok(()) => self.show_info("Кэш обложек очищен."),
                    Err(error) => self.show_error(format!("Не удалось очистить кэш: {error}")),
                }
                self.cache_size_bytes = cache::cache_size_bytes();
                self.last_cache_refresh = Instant::now();
            }
            Message::ResetWebSession(service) => {
                // Активный веб-плеер держит файлы профиля, поэтому сначала закрываем его.
                if self.source.web_service() == Some(service) {
                    self.clear_web_slot_bounds();
                    self.stop_web_player();
                }
                let profile_dir = std::env::temp_dir().join(service.profile_dir_name());
                match std::fs::remove_dir_all(&profile_dir) {
                    Ok(()) => {
                        self.show_info(&format!("Сессия «{}» сброшена.", service.title()));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        self.show_info(&format!(
                            "Сессия «{}» уже сброшена — профиль отсутствует.",
                            service.title()
                        ));
                    }
                    Err(error) => {
                        self.show_error(format!(
                            "Не удалось сбросить сессию «{}»: {error}",
                            service.title()
                        ));
                    }
                }
            }
            Message::CoverLoaded { key, result } => {
                if self.cover_key.as_deref() == Some(key.as_str()) {
                    self.cover_handle = match result {
                        Ok(bytes) if !bytes.is_empty() => Some(image::Handle::from_bytes(bytes)),
                        _ => None,
                    };
                }
            }
            Message::WebUrlChanged(value) => {
                self.web_url_input = value;
                self.web_url_dirty = true;
            }
            Message::WebUrlSubmit => {
                let Some(service) = self.source.web_service() else {
                    return Task::none();
                };
                // Пустая адресная строка открывает стартовую страницу активного сервиса.
                let input = self.web_url_input.trim().to_string();
                let normalized = if input.is_empty() {
                    Ok(service.default_url().to_string())
                } else {
                    service.normalize_url(&input)
                };
                match normalized {
                    Ok(url) => {
                        self.web_url_input = url.clone();
                        self.web_url_dirty = false;
                        self.dismiss_banner();
                        if self
                            .web_player
                            .as_ref()
                            .is_some_and(|process| process.service() == service)
                        {
                            self.send_web_command(&format!("GOTO:{url}"));
                        } else {
                            self.schedule_web_player(&url);
                        }
                    }
                    Err(error) => self.show_error(error),
                }
            }
            Message::WebBack => self.send_web_command("NAV_BACK"),
            Message::WebForward => self.send_web_command("NAV_FORWARD"),
            Message::WebReload => self.send_web_command("RELOAD"),
            Message::WebAutoReload(token) => {
                // Срабатывает только актуальный таймер: устаревшие токены
                // после переключения вкладок или остановки плеера игнорируются.
                if token != 0 && token == self.web_auto_reload_token {
                    self.web_auto_reload_token = 0;
                    self.reload_web_player_with_bounds();
                }
            }
            Message::WebOpen => {
                let Some(service) = self.source.web_service() else {
                    return Task::none();
                };
                // Пустая адресная строка открывает стартовую страницу активного сервиса.
                let input = self.web_url_input.trim().to_string();
                let normalized = if input.is_empty() {
                    Ok(service.default_url().to_string())
                } else {
                    service.normalize_url(&input)
                };
                match normalized {
                    Ok(url) => {
                        self.web_url_input = url.clone();
                        self.web_url_dirty = false;
                        // Перезапускаем встроенный веб-плеер с выбранного адреса.
                        self.schedule_web_player(&url);
                    }
                    Err(error) => self.show_error(error),
                }
            }
            Message::ToggleWebBar => {
                self.config.web_bar_collapsed = !self.config.web_bar_collapsed;
                self.save_config();
                self.dismiss_banner();
                // Панель меняет высоту, поэтому WebView2 должен немедленно
                // получить новые границы освободившегося пространства.
                self.refresh_web_slot_geometry();
            }
            Message::WindowMoved => {
                // Перетаскивание окна завершено — сбрасываем ожидание двойного клика.
                self.title_bar_last_press = None;
                if let Some(hwnd) = self.main_hwnd {
                    self.maximized = main_window_is_maximized(hwnd);
                }
                self.update_window_rounding();
                // Достраиваем экранные координаты WebSlot с учётом нового положения окна.
                self.sync_web_player();
            }
            Message::WindowFocusChanged(focused) => {
                if let Some(hwnd) = self.main_hwnd {
                    self.maximized = main_window_is_maximized(hwnd);
                }
                // Клик по дочернему окну WebView2 тоже снимает фокус с главного окна,
                // поэтому считаем окно активным, если фокус у нашего же владельца.
                let effectively_focused = focused
                    || self
                        .main_hwnd
                        .is_some_and(main_window_has_foreground);
                self.window_focused = effectively_focused;
                if self.source.is_web() && !self.show_settings && !self.window_hidden {
                    let visible = self.web_should_be_visible();
                    self.set_web_visible(visible);
                    if visible {
                        self.sync_web_player();
                    }
                }
            }
            Message::WindowResized(size) => {
                self.window_size = size;
                if let Some(hwnd) = self.main_hwnd {
                    self.maximized = main_window_is_maximized(hwnd);
                }
                // После изменения размеров пересчитываем скругление окна.
                self.update_window_rounding();
                // При сворачивании Windows может прислать нулевой или слишком
                // маленький размер — его не сохраняем, чтобы не затереть нормальный.
                if size.width >= WINDOW_WIDTH_MIN
                    && size.height >= WINDOW_HEIGHT_MIN
                    && size.width <= WINDOW_WIDTH_MAX
                    && size.height <= WINDOW_HEIGHT_MAX
                {
                    self.config.window_width = size.width.round();
                    self.config.window_height = size.height.round();
                    self.window_size_dirty = true;
                    self.window_resized_at = Some(Instant::now());
                }
                if self.source.is_web() && !self.show_settings && !self.window_hidden {
                    let visible = self.web_should_be_visible();
                    self.set_web_visible(visible);
                    if visible {
                        self.sync_web_player();
                    }
                }
            }
            Message::WebBoundsTick => {
                self.poll_web_player();
                self.sync_web_player();
            }
            Message::Tick => {
                self.tick_banner();
                self.poll_audio();
                self.poll_web_player();
                self.sync_web_player();
                for action in tray::poll_actions() {
                    match action {
                        TrayAction::Open => return self.show_main_window(),
                        TrayAction::TogglePause => return self.update(Message::TogglePause),
                        TrayAction::Next => return self.update(Message::Next),
                        TrayAction::Quit => {
                            if self.window_size_dirty {
                                self.save_config();
                            }
                            self.shutdown_integrations();
                            return iced::exit();
                        }
                    }
                }
                if self.show_settings && self.last_cache_refresh.elapsed() >= Duration::from_secs(1) {
                    self.cache_size_bytes = cache::cache_size_bytes();
                    self.last_cache_refresh = Instant::now();
                }
                // Отложенно сохраняем размер окна, когда пользователь закончил
                // изменять его перетаскиванием.
                if self.window_size_dirty
                    && self
                        .window_resized_at
                        .is_some_and(|at| at.elapsed() >= WINDOW_SIZE_SAVE_DELAY)
                {
                    self.save_config();
                }
                let mut tasks: Vec<Task<Message>> = Vec::new();
                self.sync_cover(&mut tasks);
                if self.window_id.is_none() {
                    tasks.push(window::get_latest().map(Message::WindowAttached));
                }
                if let Some(hwnd) = self.main_hwnd {
                    self.maximized = main_window_is_maximized(hwnd);
                }
                if !self.media_ready && !self.media_window_requested {
                    self.media_window_requested = true;
                    tasks.push(window::get_latest().then(|id| match id {
                        Some(id) => {
                            window::run_with_handle(id, extract_window_handle).map(Message::MediaWindowHandle)
                        }
                        None => Task::none(),
                    }));
                }
                if self.startup_local_pending {
                    self.startup_local_pending = false;
                    if let Some(folder) = self.selected_folder.clone() {
                        if !self.is_scanning {
                            let scan_task =
                                self.start_local_scan(folder, false, "Сканирование песен");
                            tasks.push(scan_task);
                        }
                    }
                }
                if !tasks.is_empty() {
                    return Task::batch(tasks);
                }
            }
            // Кадры анимации панели управления обрабатываются в публичном `update`.
            Message::PlayerAnimTick => {}
        }
        Task::none()
    }

    fn load_playlist_tracks(&mut self, playlist: Playlist) -> Task<Message> {
        if self.source != SourceKind::Local {
            return Task::none();
        }
        self.active_playlist = Some(playlist.id.clone());
        self.show_progress("Загрузка треков");
        self.search_query.clear();
        self.loading_tracks = true;
        let source = self.source;
        let provider = LocalProvider::new(self.selected_folder.clone());
        let playlist_id = playlist.id.clone();
        Task::perform(
            run_blocking(move || provider.get_playlist_tracks(&playlist_id)),
            move |result| Message::PlaylistTracksLoaded(source, result),
        )
    }

    fn save_config(&mut self) {
        match self.config.save(crate::config::config_path()) {
            Ok(()) => {
                // Успешная запись фиксирует и текущий размер окна.
                self.window_size_dirty = false;
                self.window_resized_at = None;
            }
            Err(error) => {
                self.show_error(format!("Не удалось сохранить config.toml: {error}"));
            }
        }
    }

    /// Перечитывает темы из `themes/` без перезапуска плеера.
    ///
    /// Если файл активной темы ещё существует, но временно не парсится
    /// (например, редактор сохраняет его не атомарно), оставляем её прежнюю
    /// версию до следующего события сохранения. Удалённую тему заменяем
    /// ближайшей доступной (приоритет — `dark`).
    fn reload_themes(&mut self) {
        let mut themes = load_themes(themes_dir());
        let active = self.config.theme.clone();
        let active_exists = themes_dir()
            .join(format!("{active}.toml"))
            .exists();
        if !themes.contains_key(&active) && active_exists {
            if let Some(previous) = self.themes.get(&active) {
                themes.insert(active, previous.clone());
            }
        }
        self.themes = themes;
        if !self.themes.contains_key(&self.config.theme) {
            self.config.theme = fallback_theme_name(&self.themes);
            self.save_config();
        }
        // После hot-reload/смены fallback-темы цвета плавно перетекают к новым.
        self.sync_theme_transition();
    }

    /// Целевая палитра для текущих настроек (без учёта промежуточных кадров анимации).
    ///
    /// В режиме «Стекло» подложки панелей полупрозрачны: сквозь них просвечивает
    /// встроенный градиент, нарисованный на корне окна.
    fn target_palette(&self) -> Palette {
        let fallback = ThemeConfig::default();
        let theme = self.themes.get(&self.config.theme).unwrap_or(&fallback);
        let custom_accent = self.config.custom_accent.as_deref().and_then(parse_hex);
        let mut palette =
            Palette::from_theme(theme, custom_accent, self.config.density_scale());
        if self.glass_target() {
            let opacity = self.window_opacity();
            palette.glass = true;
            palette.bg.a = opacity;
            palette.surface.a = opacity;
        }
        palette
    }

    /// Включён ли в настройках режим градиента (целевое состояние).
    fn glass_target(&self) -> bool {
        self.config.window_effect == WINDOW_EFFECT_GLASS
    }

    /// Целевой кадр градиента для текущих настроек: цвета активной темы и акцента,
    /// а также видимость слоя (1.0 в режиме «Градиент», 0.0 в обычном режиме).
    fn target_gradient_frame(&self) -> GradientFrame {
        GradientFrame {
            colors: GradientColors::from_palette(self.target_palette()),
            opacity: if self.glass_target() { 1.0 } else { 0.0 },
        }
    }

    /// Текущий кадр градиента в момент `now`: промежуточный при активной
    /// анимации или последний показанный в состоянии покоя.
    fn gradient_frame_at(&self, now: Instant) -> GradientFrame {
        match self.theme_anim {
            Some(anim) => anim.gradient_at(now),
            None => self.gradient_shown,
        }
    }

    /// Нужно ли в момент `now` рисовать слой «Стекло»: градиент и полупрозрачные панели.
    ///
    /// Помимо включённого в настройках режима слой остаётся видимым, пока
    /// доигрывается плавное растворение градиента после переключения на «Обычный».
    fn glass_layer_visible_at(&self, now: Instant) -> bool {
        self.glass_target() || self.gradient_frame_at(now).opacity > 0.0
    }

    /// Текущая палитра в момент `now`: промежуточная при активной анимации
    /// или последняя показанная в состоянии покоя.
    ///
    /// Именно её использует `view`, поэтому при смене темы плавно перетекают
    /// не только цвета градиента, но и фон, панели, текст, акцент и границы.
    fn palette_at(&self, now: Instant) -> Palette {
        match self.theme_anim {
            Some(anim) => {
                let mut palette = anim.palette_at(now);
                palette.glass = self.glass_layer_visible_at(now);
                palette
            }
            None => self.palette_shown,
        }
    }

    fn palette(&self) -> Palette {
        self.palette_at(Instant::now())
    }

    /// Мгновенно применяет целевую палитру без анимации (например, при
    /// перетаскивании ползунка прозрачности, чтобы интерфейс не отставал).
    fn apply_theme_immediately(&mut self) {
        self.palette_shown = self.target_palette();
        self.gradient_shown = self.target_gradient_frame();
        self.theme_anim = None;
    }

    /// Плавно переводит палитру и градиент к цветам актуальной темы и акцента.
    ///
    /// Вызывается после любого изменения темы, акцентного цвета или эффекта окна.
    /// Если анимация уже идёт, стартовой точкой становится её текущий промежуточный
    /// кадр — поэтому быстрые клики подряд не дают визуального рывка.
    fn sync_theme_transition(&mut self) {
        let now = Instant::now();
        let target_palette = self.target_palette();
        let target_gradient = GradientFrame {
            colors: GradientColors::from_palette(target_palette),
            opacity: if self.glass_target() { 1.0 } else { 0.0 },
        };
        if let Some(anim) = self.theme_anim {
            if anim.to_palette == target_palette && anim.to_gradient == target_gradient {
                // Анимация уже ведёт к этой цели (например, повторный выбор той же темы).
                if anim.is_finished(now) {
                    self.palette_shown = anim.to_palette;
                    self.gradient_shown = anim.to_gradient;
                    self.theme_anim = None;
                }
                return;
            }
        }
        let from_palette = self.palette_at(now);
        let from_gradient = self.gradient_frame_at(now);
        // Цвета и градиент уже совпадают с целью (например, изменилась только
        // плотность интерфейса) — просто фиксируем новую палитру без анимации.
        if from_palette.colors_eq(&target_palette) && from_gradient == target_gradient {
            self.palette_shown = target_palette;
            self.gradient_shown = target_gradient;
            self.theme_anim = None;
            return;
        }
        self.palette_shown = from_palette;
        self.gradient_shown = from_gradient;
        self.theme_anim = Some(ThemeAnim {
            from_palette,
            to_palette: target_palette,
            from_gradient,
            to_gradient: target_gradient,
            started_at: now,
        });
    }

    /// Возвращает безопасную прозрачность подложки окна в диапазоне 0.45–0.95.
    fn window_opacity(&self) -> f32 {
        if self.config.window_opacity.is_finite() {
            self.config
                .window_opacity
                .clamp(WINDOW_OPACITY_MIN, WINDOW_OPACITY_MAX)
        } else {
            WINDOW_OPACITY_DEFAULT
        }
    }

    /// Базовый фон приложения для `iced::application(...).style(App::style)`.
    ///
    /// Окно всегда непрозрачное (без слоя DirectComposition), поэтому под
    /// интерфейсом рисуется обычный фон темы. В режиме «Стекло» градиент
    /// рисуется нативно внутри iced на корневом контейнере.
    pub fn style(&self, _theme: &iced::Theme) -> iced::application::Appearance {
        let p = self.palette();
        iced::application::Appearance {
            background_color: opaque(p.bg),
            text_color: p.text,
        }
    }

    /// Читает `themes/custom_web.css` и отправляет его в работающий веб-плеер
    /// командой `CSS:<base64>` для обновления без перезагрузки страницы.
    fn push_custom_css_to_web_player(&mut self) {
        if self.web_player.is_none() {
            return;
        }
        // Если файл удалён, отправляем пустой CSS — стили страницы очищаются.
        let css = std::fs::read_to_string(custom_web_css_path(themes_dir())).unwrap_or_default();
        let command = format!("CSS:{}", BASE64.encode(css.as_bytes()));
        // Ошибку доставки CSS не показываем баннером, чтобы не мешать плееру.
        let _ = self.try_web_command(&command);
    }

    /// Переключает развёрнутое состояние окна и сразу обновляет иконку кнопки.
    fn toggle_maximize_window(&mut self) -> Task<Message> {
        let Some(id) = self.window_id else {
            return Task::none();
        };
        self.maximized = !self.maximized;
        self.title_bar_last_press = None;
        window::toggle_maximize(id)
    }

    /// Кнопки окна поверх правого верхнего угла рабочей области без отдельной
    /// полосы: небольшая зона перетаскивания и три компактные кнопки.
    fn view_window_controls<'a>(&self, p: Palette) -> Element<'a, Message> {
        let (button_height, button_width, icon_size, _) = window_controls_metrics(p);
        let top = (3.0 * p.density).clamp(2.0, 4.0);

        let drag_area: Element<'a, Message> = MouseArea::new(
            container(horizontal_space())
                .width(Length::Fixed(WINDOW_DRAG_HANDLE_WIDTH))
                .height(Length::Fixed(button_height)),
        )
        .on_press(Message::TitleBarPressed)
        .interaction(mouse::Interaction::None)
        .into();

        let maximize_icon = if self.maximized {
            icons::restore_icon(p.text, icon_size)
        } else {
            icons::maximize_icon(p.text, icon_size)
        };
        let controls = row![
            drag_area,
            title_bar_button(
                p,
                icons::minimize_icon(p.text, icon_size),
                Message::TitleBarMinimize,
                button_width,
                button_height,
            ),
            title_bar_button(
                p,
                maximize_icon,
                Message::TitleBarToggleMaximize,
                button_width,
                button_height,
            ),
            title_bar_button(
                p,
                icons::close_icon(p.text, icon_size),
                Message::TitleBarClose,
                button_width,
                button_height,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        container(controls)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Right)
            .align_y(Alignment::Start)
            .padding(Padding {
                top,
                right: WINDOW_CONTROLS_RIGHT_PADDING,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    /// Добавляет невидимые краевые зоны изменения размера: при `decorations: false`
    /// Windows не даёт нативной рамки, поэтому ресайз запускается через Win32.
    fn view_window_resize_edges<'a>(
        &self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        if self.maximized || !cfg!(target_os = "windows") {
            return base;
        }
        let edge = 5.0;
        let corner = 10.0;
        Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(base)
            .push(window_resize_zone(
                ResizeDirection::Left,
                mouse::Interaction::ResizingHorizontally,
                Length::Fixed(edge),
                Length::Fill,
                Horizontal::Left,
                Alignment::Center,
            ))
            .push(window_resize_zone(
                ResizeDirection::Right,
                mouse::Interaction::ResizingHorizontally,
                Length::Fixed(edge),
                Length::Fill,
                Horizontal::Right,
                Alignment::Center,
            ))
            .push(window_resize_zone(
                ResizeDirection::Top,
                mouse::Interaction::ResizingVertically,
                Length::Fill,
                Length::Fixed(edge),
                Horizontal::Center,
                Alignment::Start,
            ))
            .push(window_resize_zone(
                ResizeDirection::Bottom,
                mouse::Interaction::ResizingVertically,
                Length::Fill,
                Length::Fixed(edge),
                Horizontal::Center,
                Alignment::End,
            ))
            .push(window_resize_zone(
                ResizeDirection::TopLeft,
                mouse::Interaction::ResizingDiagonallyDown,
                Length::Fixed(corner),
                Length::Fixed(corner),
                Horizontal::Left,
                Alignment::Start,
            ))
            .push(window_resize_zone(
                ResizeDirection::TopRight,
                mouse::Interaction::ResizingDiagonallyUp,
                Length::Fixed(corner),
                Length::Fixed(corner),
                Horizontal::Right,
                Alignment::Start,
            ))
            .push(window_resize_zone(
                ResizeDirection::BottomLeft,
                mouse::Interaction::ResizingDiagonallyUp,
                Length::Fixed(corner),
                Length::Fixed(corner),
                Horizontal::Left,
                Alignment::End,
            ))
            .push(window_resize_zone(
                ResizeDirection::BottomRight,
                mouse::Interaction::ResizingDiagonallyDown,
                Length::Fixed(corner),
                Length::Fixed(corner),
                Horizontal::Right,
                Alignment::End,
            ))
            .into()
    }

    pub fn view(&self) -> Element<'_, Message> {
        // Единая точка отсчёта для палитры и градиента на этот кадр: во время
        // анимации смены оформления обе величины берутся из промежуточного кадра.
        let now = Instant::now();
        let p = self.palette_at(now);
        let central = if self.show_settings {
            self.view_settings(p)
        } else if self.source.is_web() {
            self.view_web_player(p)
        } else {
            self.view_library(p)
        };
        let main = match self.config.sidebar_mode.as_str() {
            "hidden" => row![central],
            "compact" => row![self.view_sidebar_compact(p), central],
            _ => row![self.view_sidebar(p), central],
        }
        .width(Length::Fill)
        .height(Length::Fill);
        // В настройках и на онлайн-вкладках панель плеера плавно уезжает за край
        // окна: при положении сверху — вверх, при положении снизу — вниз.
        let player_visible = self.player_should_show();
        let player_visibility = self.player_visibility_value(now).clamp(0.0, 1.0);
        let content: Element<'_, Message> = if !player_visible && player_visibility <= 0.001 {
            column![main]
        } else {
            let player_top = self.config.player_position == "top";
            // Для верхней панели содержимое прижимается к нижней границе слота
            // (уезжает вверх), для нижней — к верхней (уезжает вниз).
            let player: Element<'_, Message> =
                Element::new(PlayerSlot::new(self.view_player(p), player_visibility, player_top));
            if player_top {
                column![player, main]
            } else {
                column![main, player]
            }
        }
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
        // Оверлеи перекрывают рабочую область, а кнопки окна всегда остаются
        // поверх неё в правом верхнем углу — без отдельной полосы.
        let workspace = self.view_about_overlay(p, now, content);
        let workspace = self.view_track_details_overlay(p, now, workspace);
        let body = Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(workspace)
            .push(self.view_window_controls(p));
        // В обычном режиме корень заливается цветом темы, а в режиме «Стекло» —
        // плавным градиентом из цветов темы с акцентным свечением в углах.
        // Во время анимации и палитра, и кадр градиента интерполируются между
        // старым и новым состоянием (цвета текста, панелей и фона — тоже).
        let (root_style, corner_style) = if self.glass_layer_visible_at(now) {
            let frame = self.gradient_frame_at(now);
            (
                container::Style {
                    background: Some(Background::Gradient(frame.to_gradient())),
                    text_color: Some(p.text),
                    ..Default::default()
                },
                container::Style {
                    background: Some(Background::Gradient(frame.to_corner_gradient())),
                    text_color: Some(p.text),
                    ..Default::default()
                },
            )
        } else {
            (
                container::Style {
                    background: Some(Background::Color(opaque(p.bg))),
                    text_color: Some(p.text),
                    ..Default::default()
                },
                container::Style::default(),
            )
        };
        // Вложенный контейнер рисует дополнительное свечение поверх основного
        // градиента, но под содержимым окна.
        let base: Element<'_, Message> = container(
            container(body)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| corner_style.clone()),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| root_style.clone())
        .into();
        self.view_window_resize_edges(base)
    }

    /// Накладывает поверх интерфейса окно «О программе» с плавным полётом
    /// логотипа из сайдбара в центр. Пока окно открыто, фон затемняется
    /// и перехватывает клики, чтобы не взаимодействовать с интерфейсом под ним.
    fn view_about_overlay<'a>(
        &self,
        p: Palette,
        now: Instant,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        if !self.about_overlay_visible() {
            return base;
        }
        // Прогресс с ease-in-out: 0 — логотип в сайдбаре, 1 — в центре карточки.
        let q = if self.about_open {
            match self.about_anim {
                Some(anim) if anim.opening => smoothstep(anim.progress(now)),
                _ => 1.0,
            }
        } else if let Some(anim) = self.about_anim {
            if anim.opening {
                smoothstep(anim.progress(now))
            } else {
                1.0 - smoothstep(anim.progress(now))
            }
        } else {
            0.0
        };
        // Карточка начинает проявляться сразу с первым движением логотипа,
        // чтобы не было ощущения задержки перед появлением окна.
        let fade = smoothstep((q * 1.25).clamp(0.0, 1.0));
        let window_size = self.window_size;
        let win_w = window_size.width.max(320.0);
        let win_h = window_size.height.max(240.0);
        let card_w = (win_w - 72.0).clamp(300.0, 460.0);
        let card_h = (win_h - 48.0).clamp(280.0, 540.0);
        let card_left = (win_w - card_w) / 2.0;
        let card_top = (win_h - card_h) / 2.0;
        let logo_size = 112.0;
        let final_logo_x = card_left + (card_w - logo_size) / 2.0;
        let final_logo_y = card_top + 26.0;
        // Стартовая точка совпадает с логотипом в текущем режиме сайдбара.
        let (start_size, start_logo_x, start_logo_y) = match self.config.sidebar_mode.as_str() {
            "compact" => (28.0, 18.0, 12.0),
            "hidden" => (26.0, (win_w - 26.0) / 2.0, 20.0),
            _ => (26.0, 20.0, 25.0),
        };
        let flying_size = start_size + (logo_size - start_size) * q;
        let flying_x = start_logo_x + (final_logo_x - start_logo_x) * q;
        let flying_y = start_logo_y + (final_logo_y - start_logo_y) * q;

        // Подложка лишь слегка затемняет интерфейс (15–20%), чтобы было видно
        // приложение под окном «О программе».
        let scrim_alpha = 0.18 * smoothstep(q);
        let scrim = MouseArea::new(
            container(horizontal_space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: scrim_alpha,
                    })),
                    ..Default::default()
                }),
        )
        .on_press(Message::CloseAbout)
        .interaction(mouse::Interaction::Pointer);

        let text_color = p.text.scale_alpha(fade);
        let muted_color = p.muted.scale_alpha(fade);
        let accent_color = p.accent_soft().scale_alpha(fade);
        let author_tile_style = p.content_border(18.0);
        let author_tile_border = Border {
            color: author_tile_style.color.scale_alpha(fade),
            width: author_tile_style.width,
            radius: 18.0.into(),
        };
        let author_bg = p.elevated().scale_alpha(0.55 * fade);

        let author_tile = |avatar: image::Handle, name: &'static str, link: &'static str| {
            container(
                column![
                    image(avatar)
                        .width(Length::Fixed(58.0))
                        .height(Length::Fixed(58.0))
                        .content_fit(ContentFit::Cover)
                        .opacity(fade),
                    text(name).size(14.0).color(text_color),
                    text(link).size(11.5).color(muted_color),
                ]
                .spacing(4)
                .align_x(Horizontal::Center)
                .width(Length::Fill),
            )
            .padding([12, 10])
            .width(Length::FillPortion(1))
            .align_x(Horizontal::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(author_bg)),
                text_color: Some(text_color),
                border: author_tile_border,
                ..Default::default()
            })
        };

        // Надпись на кнопке тоже затухает вместе с карточкой, чтобы не
        // оставаться на экране, когда фон кнопки уже растворился.
        let close_button = button(
            container(
                text("Закрыть")
                    .size(14.0)
                    .color(p.on_accent().scale_alpha(fade)),
            )
            .width(Length::Fill)
            .align_x(Horizontal::Center),
        )
        .padding([10, 24])
        .width(Length::Fixed(150.0))
        .style(move |_, status| {
            let mut style = primary_button_style(p, status);
            style.background = style.background.map(|bg| bg.scale_alpha(fade));
            style.text_color = style.text_color.scale_alpha(fade);
            style.border.color = style.border.color.scale_alpha(fade);
            style.shadow.color = style.shadow.color.scale_alpha(fade);
            style
        })
        .on_press(Message::CloseAbout);

        let card_content = column![
            // Место под логотип: поверх него рисуется летящий значок.
            container(horizontal_space())
                .width(Length::Fixed(logo_size))
                .height(Length::Fixed(logo_size)),
            text("SiB-MRS").size(30.0).color(text_color),
            text("Музыкальный плеер").size(15.0).color(accent_color),
            container(
                text(
                    "Лёгкий нативный музыкальный плеер на Rust: локальная библиотека \
                     и веб-плееры Яндекс Музыки, VK Музыки и Spotify. Темы оформления, \
                     встроенный браузер, системный трей и Discord Rich Presence."
                )
                .size(13.5)
                .color(muted_color)
                .width(Length::Fill)
                .align_x(Horizontal::Center),
            )
            .width(Length::Fill)
            .align_x(Horizontal::Center),
            text("АВТОРЫ").size(11.0).color(muted_color),
            row![
                author_tile(
                    image::Handle::clone(&self.avatar_stengllozzz),
                    "Stengllozzz",
                    "github.com/Stengllozzz",
                ),
                author_tile(
                    image::Handle::clone(&self.avatar_akinozuru),
                    "Akinozuru",
                    "github.com/Akinozuru999",
                ),
            ]
            .spacing(10)
            .width(Length::Fill),
            close_button,
        ]
        .spacing(10)
        .align_x(Horizontal::Center)
        .width(Length::Fill);

        let card_border = p.content_border(26.0);
        let card = container(card_content)
            .width(Length::Fixed(card_w))
            .height(Length::Fixed(card_h))
            .padding(Padding {
                top: 26.0,
                right: 28.0,
                bottom: 18.0,
                left: 28.0,
            })
            .align_x(Horizontal::Center)
            .style(move |_| container::Style {
                // Фон самой карточки непрозрачный, чтобы текст и авторы
                // читались независимо от содержимого под затемнением.
                background: Some(Background::Color(
                    opaque(p.elevated()).scale_alpha(fade),
                )),
                text_color: Some(text_color),
                border: Border {
                    color: card_border.color.scale_alpha(fade),
                    width: card_border.width.max(1.0),
                    radius: 26.0.into(),
                },
                shadow: Shadow {
                    color: Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.35 * fade,
                    },
                    offset: iced::Vector::new(0.0, 12.0),
                    blur_radius: 36.0,
                },
                ..Default::default()
            });

        let card_layer = container(MouseArea::new(card).on_press(Message::AboutNoop))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center);

        let flying_logo = container(
            image(image::Handle::clone(&self.logo_handle))
                .width(Length::Fixed(flying_size))
                .height(Length::Fixed(flying_size))
                .content_fit(ContentFit::Contain),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Left)
        .align_y(Alignment::Start)
        .padding(Padding {
            top: flying_y.max(0.0),
            right: 0.0,
            bottom: 0.0,
            left: flying_x.max(0.0),
        });

        Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(base)
            .push(scrim)
            .push(card_layer)
            .push(flying_logo)
            .into()
    }

    /// Показывает поверх интерфейса карточку с подробной информацией о текущем
    /// треке: плавное появление с лёгким масштабом, закрытие по кнопке, фону и Esc.
    fn view_track_details_overlay<'a>(
        &self,
        p: Palette,
        now: Instant,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        if !self.track_details_overlay_visible() {
            return base;
        }
        let Some(track) = self.status.current_track.as_ref() else {
            return base;
        };
        // Прогресс анимации: 0 — карточка скрыта, 1 — полностью раскрыта.
        let q = if self.track_details_open {
            match self.track_details_anim {
                Some(anim) if anim.opening => smoothstep(anim.progress(now)),
                _ => 1.0,
            }
        } else if let Some(anim) = self.track_details_anim {
            if anim.opening {
                smoothstep(anim.progress(now))
            } else {
                1.0 - smoothstep(anim.progress(now))
            }
        } else {
            0.0
        };
        let fade = smoothstep((q * 1.25).clamp(0.0, 1.0));

        // Адаптивные размеры под текущее окно; внутренний скролл спасает
        // компактные окна и очень длинные пути/ссылки от обрезания.
        let window_size = self.window_size;
        let win_w = window_size.width.max(320.0);
        let win_h = window_size.height.max(240.0);
        let base_card_w = (win_w - 48.0).clamp(288.0, 480.0);
        let base_card_h = (win_h - 48.0).clamp(216.0, 520.0);
        let card_scale = 0.95 + 0.05 * q;
        let card_w = base_card_w * card_scale;
        let card_h = base_card_h * card_scale;
        let base_cover = (base_card_w * 0.36)
            .clamp(92.0, 172.0)
            .min(base_card_h * 0.42);
        let cover_size = base_cover * (0.92 + 0.08 * q);

        // Затемнение фона: клик по нему закрывает карточку.
        let scrim_alpha = 0.22 * smoothstep(q);
        let scrim = MouseArea::new(
            container(horizontal_space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: scrim_alpha,
                    })),
                    ..Default::default()
                }),
        )
        .on_press(Message::CloseTrackDetails)
        .interaction(mouse::Interaction::Pointer);

        let text_color = p.text.scale_alpha(fade);
        let muted_color = p.muted.scale_alpha(fade);
        let accent_color = p.accent_soft().scale_alpha(fade);
        let small = (p.font_size - 3.0).max(9.5);
        let body = (p.font_size - 1.0).max(11.0);

        let title = track.title.trim();
        let title = if title.is_empty() {
            "Без названия".to_string()
        } else {
            title.to_string()
        };
        let artist = track.artist.trim();
        let artist = if artist.is_empty() {
            "Неизвестный исполнитель".to_string()
        } else {
            artist.to_string()
        };
        let duration = if track.duration_secs > 0 {
            format_duration(track.duration_secs)
        } else {
            "—".to_string()
        };
        let format_label = track
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::trim)
            .filter(|ext| !ext.is_empty())
            .map(str::to_ascii_uppercase)
            .unwrap_or_else(|| "—".to_string());
        let provider = provider_label(&track.provider).to_string();

        let cover_border = p.content_border(18.0);
        let cover_content: Element<'a, Message> = if let Some(handle) = &self.cover_handle {
            image(image::Handle::clone(handle))
                .width(Length::Fixed(cover_size))
                .height(Length::Fixed(cover_size))
                .content_fit(ContentFit::Cover)
                .opacity(fade)
                .into()
        } else {
            icons::music_icon(
                p.accent_soft().scale_alpha(fade),
                (cover_size * 0.36).clamp(28.0, 58.0),
            )
        };
        let cover = container(cover_content)
            .width(Length::Fixed(cover_size))
            .height(Length::Fixed(cover_size))
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center)
            .clip(true)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated().scale_alpha(fade))),
                border: Border {
                    color: cover_border.color.scale_alpha(fade),
                    width: cover_border.width,
                    radius: 18.0.into(),
                },
                shadow: Shadow {
                    color: Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.24 * fade,
                    },
                    offset: iced::Vector::new(0.0, 8.0),
                    blur_radius: 20.0,
                },
                ..Default::default()
            });

        let close_button = button(
            container(icons::close_icon(p.text.scale_alpha(fade), 16.0))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(34.0))
        .height(Length::Fixed(34.0))
        .padding(0)
        .style(move |_, status| {
            let mut style = icon_button_style(p, status, false);
            style.background = style.background.map(|bg| bg.scale_alpha(fade));
            style.text_color = style.text_color.scale_alpha(fade);
            style.border.color = style.border.color.scale_alpha(fade);
            style.shadow.color = style.shadow.color.scale_alpha(fade);
            style
        })
        .on_press(Message::CloseTrackDetails);

        let header = row![
            text("О ТРЕКЕ").size((small - 0.5).max(9.5)).color(muted_color),
            horizontal_space(),
            close_button,
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let info_row = |label: &'static str, value: String| -> Element<'a, Message> {
            row![
                text(label).size(small).color(muted_color),
                horizontal_space(),
                text(value).size(body).color(text_color),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into()
        };
        let info_border = p.content_border(14.0);
        let info_block = container(
            column![
                info_row("Длительность", duration),
                info_row("Формат", format_label),
                info_row("Источник", provider),
            ]
            .spacing(8)
            .width(Length::Fill),
        )
        .padding(Padding {
            top: 12.0,
            right: 14.0,
            bottom: 12.0,
            left: 14.0,
        })
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(p.elevated().scale_alpha(0.55 * fade))),
            border: Border {
                color: info_border.color.scale_alpha(fade),
                width: info_border.width,
                radius: 14.0.into(),
            },
            ..Default::default()
        });

        let location = if !track.path.as_os_str().is_empty() {
            Some(("Путь к файлу", track.path.display().to_string()))
        } else {
            track
                .url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(|url| ("Ссылка", url.to_string()))
        };

        let mut children: Vec<Element<'a, Message>> = vec![
            header.into(),
            container(cover)
                .width(Length::Fill)
                .align_x(Horizontal::Center)
                .into(),
            column![
                text(title)
                    .size((p.font_size + 7.0).max(19.0))
                    .color(text_color)
                    .width(Length::Fill)
                    .align_x(Horizontal::Center)
                    .wrapping(Wrapping::WordOrGlyph),
                text(artist)
                    .size((p.font_size + 0.5).max(13.0))
                    .color(accent_color)
                    .width(Length::Fill)
                    .align_x(Horizontal::Center)
                    .wrapping(Wrapping::WordOrGlyph),
            ]
            .spacing(4)
            .width(Length::Fill)
            .into(),
            info_block.into(),
        ];
        if let Some((label, value)) = location {
            let location_border = p.content_border(14.0);
            let location_block = container(
                column![
                    text(label).size(small).color(muted_color),
                    text(value)
                        .size(body)
                        .color(text_color)
                        .width(Length::Fill)
                        .wrapping(Wrapping::WordOrGlyph),
                ]
                .spacing(4)
                .width(Length::Fill),
            )
            .padding(Padding {
                top: 10.0,
                right: 12.0,
                bottom: 10.0,
                left: 12.0,
            })
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated().scale_alpha(0.55 * fade))),
                border: Border {
                    color: location_border.color.scale_alpha(fade),
                    width: location_border.width,
                    radius: 14.0.into(),
                },
                ..Default::default()
            });
            children.push(location_block.into());
        }

        let card_content = column(children)
            .spacing(10)
            .align_x(Horizontal::Center)
            .width(Length::Fill);
        let card_border = p.content_border(24.0);
        let card = container(
            scrollable(card_content)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fixed(card_w))
        .height(Length::Fixed(card_h))
        .padding(Padding {
            top: 18.0,
            right: 22.0,
            bottom: 18.0,
            left: 22.0,
        })
        .style(move |_| container::Style {
            // В режиме «Стекло» сохраняем прозрачность палитры,
            // в обычной теме карточка остаётся непрозрачной.
            background: Some(Background::Color(p.elevated().scale_alpha(fade))),
            text_color: Some(text_color),
            border: Border {
                color: card_border.color.scale_alpha(fade),
                width: card_border.width.max(1.0),
                radius: 24.0.into(),
            },
            shadow: Shadow {
                color: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.38 * fade,
                },
                offset: iced::Vector::new(0.0, 12.0),
                blur_radius: 38.0,
            },
            ..Default::default()
        });

        let card_layer = container(MouseArea::new(card).on_press(Message::TrackDetailsNoop))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center);

        Stack::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(base)
            .push(scrim)
            .push(card_layer)
            .into()
    }

    /// Текущее положение бегунка тумблера с учётом анимации отскока.
    fn switch_value(&self, key: SwitchKey, target: bool, now: Instant) -> f32 {
        if let Some(anim) = self.switch_anims.get(&key) {
            let raw = anim.progress(now);
            if raw < 1.0 {
                // ease_out_back даёт лёгкий перелёт за край и мягкий возврат —
                // это и есть «отскок» бегунка тумблера.
                return anim.from + (anim.to - anim.from) * ease_out_back(raw);
            }
        }
        if target { 1.0 } else { 0.0 }
    }

    /// Запускает анимацию переключения тумблера от текущего положения к новому.
    fn start_switch_anim(&mut self, key: SwitchKey, current: bool, next: bool) {
        let now = Instant::now();
        let from = self.switch_value(key, current, now);
        let to = if next { 1.0 } else { 0.0 };
        if (from - to).abs() < 0.002 {
            return;
        }
        self.switch_anims.insert(
            key,
            SwitchAnim {
                from,
                to,
                started_at: now,
            },
        );
    }

    /// Текущий угол поворота шестерёнки с учётом анимации с отскоком.
    fn settings_spin_angle(&self, now: Instant) -> f32 {
        if let Some(anim) = self.settings_spin {
            let raw = anim.progress(now);
            if raw < 1.0 {
                return anim.from + (anim.to - anim.from) * ease_out_back(raw);
            }
        }
        if self.show_settings {
            SETTINGS_SPIN_ANGLE
        } else {
            0.0
        }
    }

    /// Запускает поворот шестерёнки от текущего визуального угла к новому.
    fn start_settings_spin(&mut self, to: f32) {
        let now = Instant::now();
        let from = self.settings_spin_angle(now);
        if (from - to).abs() < 0.002 {
            return;
        }
        self.settings_spin = Some(SettingsSpinAnim {
            from,
            to,
            started_at: now,
        });
    }

    /// Текущая степень раскрытия перемотки: 0.0 в компактном виде, 1.0 раскрыта.
    fn seek_expand_value(&self, now: Instant) -> f32 {
        match self.seek_expand {
            Some(anim) => anim.value(now).clamp(0.0, 1.0),
            None => {
                if self.seek_hovered || self.seek_dragging {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    /// Запускает плавный переход перемотки между компактным и раскрытым видом.
    fn start_seek_expand_anim(&mut self, from: f32, expanded: bool, now: Instant) {
        let to = if expanded { 1.0 } else { 0.0 };
        if (from - to).abs() < 0.001 {
            self.seek_expand = None;
            return;
        }
        self.seek_expand = Some(SeekExpandAnim {
            from,
            to,
            started_at: now,
        });
    }

    /// Сбрасывает состояние перемотки при скрытии нижней панели плеера.
    fn reset_seek_expand(&mut self) {
        self.seek_hovered = false;
        self.seek_dragging = false;
        self.seek_expand = None;
    }

    /// Должна ли панель управления музыкой быть видна в текущем состоянии.
    fn player_should_show(&self) -> bool {
        !self.show_settings && !self.source.is_web()
    }

    /// Текущая видимость панели управления музыкой с учётом анимации.
    fn player_visibility_value(&self, now: Instant) -> f32 {
        match self.player_anim {
            Some(anim) => anim.value(now).clamp(0.0, 1.0),
            None => {
                if self.player_should_show() {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    /// Запускает плавное появление или скрытие панели управления музыкой.
    fn start_player_anim(&mut self, from: f32, visible: bool, now: Instant) {
        let from = from.clamp(0.0, 1.0);
        let to = if visible { 1.0 } else { 0.0 };
        if (from - to).abs() < 0.001 {
            self.player_anim = None;
            return;
        }
        self.player_anim = Some(PlayerVisibilityAnim {
            from,
            to,
            started_at: now,
        });
    }

    /// Есть ли активная анимация плавного скролла хотя бы в одной области.
    fn has_active_scroll(&self) -> bool {
        self.scroll_library.active
            || self.scroll_settings.active
            || self.scroll_playlists.active
    }

    /// Возвращает изменяемое состояние плавного скролла указанной области.
    fn scroll_state_mut(&mut self, area: SmoothScrollArea) -> &mut SmoothScrollState {
        match area {
            SmoothScrollArea::Library => &mut self.scroll_library,
            SmoothScrollArea::Settings => &mut self.scroll_settings,
            SmoothScrollArea::Playlists => &mut self.scroll_playlists,
        }
    }

    /// Возвращает параметры анимации переключения источников, если она идёт
    /// и обе кнопки присутствуют в текущем списке включённых источников.
    fn source_switch_visual(
        &self,
        enabled: &[SourceKind],
        now: Instant,
    ) -> Option<SourceSwitchVisual> {
        if self.config.sidebar_mode == "hidden" {
            return None;
        }
        let anim = self.source_switch_anim?;
        let from_idx = enabled.iter().position(|&item| item == anim.from)?;
        let to_idx = enabled.iter().position(|&item| item == anim.to)?;
        let raw = anim.progress(now);
        Some(SourceSwitchVisual {
            from_idx,
            to_idx,
            raw,
            eased: magnetic_ease(raw),
        })
    }

    fn view_sidebar(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        let enabled: Vec<SourceKind> = SourceKind::ALL
            .iter()
            .copied()
            .filter(|source| self.config.source_enabled(source.key()))
            .collect();
        let switch = self.source_switch_visual(&enabled, Instant::now());
        let source_items: Vec<Element<'_, Message>> = enabled
            .iter()
            .enumerate()
            .map(|(idx, &source)| {
                let highlight = match switch {
                    Some(visual) => visual.highlight(idx),
                    None if self.source == source => 1.0,
                    None => 0.0,
                };
                source_item(
                    p,
                    source,
                    self.source == source,
                    highlight,
                    switch.is_some(),
                )
            })
            .collect();
        let source_column = column(source_items).spacing(6).width(Length::Fill);
        let source_column: Element<'_, Message> = match switch {
            Some(visual) => Element::new(SourceSwitchLayer {
                content: source_column.into(),
                palette: p,
                compact: false,
                from_idx: visual.from_idx,
                to_idx: visual.to_idx,
                raw: visual.raw,
                eased: visual.eased,
            }),
            None => source_column.into(),
        };

        let logo: Element<'_, Message> = if self.about_overlay_visible() {
            // Пока открыто окно «О программе», значок в сайдбаре скрыт:
            // в этот момент он летит в центр отдельным слоем.
            container(horizontal_space())
                .width(Length::Fixed(26.0))
                .height(Length::Fixed(36.0))
                .into()
        } else {
            let logo = image(image::Handle::clone(&self.logo_handle))
                .width(Length::Fixed(26.0))
                .height(Length::Fixed(26.0))
                .content_fit(ContentFit::Contain);
            // Клик по логотипу открывает встроенное окно «О программе».
            button(
                container(logo)
                    .width(Length::Fixed(26.0))
                    .height(Length::Fixed(36.0))
                    .align_x(Horizontal::Center)
                    .align_y(Alignment::Center),
            )
            .padding(0)
            .style(move |_, _| button::Style {
                background: None,
                text_color: p.text,
                border: Border::default(),
                shadow: Shadow::default(),
            })
            .on_press(Message::OpenAbout)
            .into()
        };

        let header = row![
            logo,
            text("SiB-MRS").size(fs + 9.0).color(p.text),
            horizontal_space(),
            settings_button(p, self.show_settings, self.settings_spin_angle(Instant::now())),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let footer = if let Some(service) = self.source.web_service() {
            format!("{} · встроенный веб-плеер", service.title())
        } else {
            format!("Треков в библиотеке: {}", self.tracks.len())
        };

        let mut sidebar = column![
            header,
            text("ИСТОЧНИКИ").size(p.small()).color(p.muted),
            source_column,
        ]
        .spacing(10)
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill);
        // У онлайн-сервисов плейлисты находятся внутри веб-плеера, поэтому
        // заголовок и блок «ПЛЕЙЛИСТЫ» показываем только для локальной музыки
        // и только вне раздела настроек.
        if self.source == SourceKind::Local && !self.show_settings {
            sidebar = sidebar
                .push(text("ПЛЕЙЛИСТЫ").size(p.small()).color(p.muted))
                .push(self.view_playlists_block(p));
        }
        sidebar = sidebar
            .push(vertical_space())
            .push(text(footer).size(fs - 1.0).color(p.muted));

        container(sidebar)
            .width(Length::Fixed(260.0))
            .height(Length::Fill)
            .style(move |_| sidebar_style(p))
            .into()
    }

    /// Узкая боковая панель «Только иконки» шириной 64 px: логотип, иконки
    /// включённых источников и нижняя кнопка «Настройки».
    fn view_sidebar_compact(&self, p: Palette) -> Element<'_, Message> {
        let logo: Element<'_, Message> = if self.about_overlay_visible() {
            // В компактной панели значок тоже скрыт, пока окно «О программе»
            // открыто: его заменяет летящий логотип.
            container(horizontal_space())
                .width(Length::Fixed(36.0))
                .height(Length::Fixed(28.0))
                .into()
        } else {
            let logo = image(image::Handle::clone(&self.logo_handle))
                .width(Length::Fixed(28.0))
                .height(Length::Fixed(28.0))
                .content_fit(ContentFit::Contain);
            // В компактной панели логотип тоже открывает окно «О программе».
            button(
                container(logo)
                    .width(Length::Fixed(36.0))
                    .height(Length::Fixed(28.0))
                    .align_x(Horizontal::Center)
                    .align_y(Alignment::Center),
            )
            .padding(0)
            .style(move |_, _| button::Style {
                background: None,
                text_color: p.text,
                border: Border::default(),
                shadow: Shadow::default(),
            })
            .on_press(Message::OpenAbout)
            .into()
        };

        let enabled: Vec<SourceKind> = SourceKind::ALL
            .iter()
            .copied()
            .filter(|source| self.config.source_enabled(source.key()))
            .collect();
        let switch = self.source_switch_visual(&enabled, Instant::now());
        let source_items: Vec<Element<'_, Message>> = enabled
            .iter()
            .enumerate()
            .map(|(idx, &source)| {
                let highlight = match switch {
                    Some(visual) => visual.highlight(idx),
                    None if self.source == source => 1.0,
                    None => 0.0,
                };
                compact_source_button(
                    p,
                    source,
                    self.source == source,
                    highlight,
                    switch.is_some(),
                )
            })
            .collect();
        let source_column = column(source_items)
            .spacing(8)
            .align_x(Horizontal::Center);
        let source_column: Element<'_, Message> = match switch {
            Some(visual) => Element::new(SourceSwitchLayer {
                content: source_column.into(),
                palette: p,
                compact: true,
                from_idx: visual.from_idx,
                to_idx: visual.to_idx,
                raw: visual.raw,
                eased: visual.eased,
            }),
            None => source_column.into(),
        };

        let sidebar = column![
            logo,
            source_column,
            vertical_space(),
            settings_button(p, self.show_settings, self.settings_spin_angle(Instant::now())),
        ]
        .spacing(10)
        .padding([12, 8])
        .align_x(Horizontal::Center)
        .width(Length::Fill)
        .height(Length::Fill);

        container(sidebar)
            .width(Length::Fixed(64.0))
            .height(Length::Fill)
            .style(move |_| sidebar_style(p))
            .into()
    }

    fn view_playlists_block(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        if self.loading_playlists {
            return container(text("Загрузка плейлистов…").size(fs - 1.0).color(p.muted))
                .width(Length::Fill)
                .padding(12)
                .style(move |_| panel_style(p))
                .into();
        }
        if self.playlists.is_empty() {
            let hint = if self.source == SourceKind::Local && self.selected_folder.is_none() {
                "Выберите папку с музыкой"
            } else {
                "Плейлисты не загружены"
            };
            return container(text(hint).size(fs - 1.0).color(p.muted))
                .width(Length::Fill)
                .padding(12)
                .style(move |_| panel_style(p))
                .into();
        }

        let rows: Vec<Element<'_, Message>> = self
            .playlists
            .iter()
            .map(|playlist| {
                let active = self.active_playlist.as_deref() == Some(playlist.id.as_str());
                button(
                    row![
                        icons::music_icon(
                            if active { p.accent_soft() } else { p.muted },
                            14.0
                        ),
                        text(playlist.title.clone())
                            .size(fs - 1.0)
                            .color(if active { p.accent_soft() } else { p.text })
                            .width(Length::Fill),
                        text(playlist.track_count.to_string())
                            .size(p.small())
                            .color(p.muted),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding(p.pad(8.0, 10.0))
                .style(move |_, status| option_button_style(p, status, active))
                .on_press(Message::SelectPlaylist(playlist.clone()))
                .into()
            })
            .collect();

        let playlists_scroll = scrollable(
            column(rows)
                .spacing(4)
                .width(Length::Fill)
                .padding(iced::Padding {
                    top: 0.0,
                    right: 14.0,
                    bottom: 0.0,
                    left: 0.0,
                }),
        )
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(4.0)
                .scroller_width(4.0)
                .margin(2.0),
        ))
        .id(self.scroll_playlists.id.clone())
        .on_scroll(scroll_viewport_message(SmoothScrollArea::Playlists))
        .height(Length::Fixed(180.0))
        .width(Length::Fill);

        container(WheelCapture::new(
            playlists_scroll.into(),
            SmoothScrollArea::Playlists,
        ))
        .width(Length::Fill)
        .padding(6)
        .style(move |_| panel_style(p))
        .into()
    }

    /// Центральная область онлайн-раздела: компактная панель навигации
    /// в тёмном iOS-стиле (или закладка-капсула в свёрнутом виде) и пустой
    /// плейсхолдер, поверх которого встраивается WebView2.
    fn view_web_player(&self, p: Palette) -> Element<'_, Message> {
        let header: Element<'_, Message> = if self.config.web_bar_collapsed {
            // В свёрнутом виде над слотом остаётся только компактная
            // закладка-капсула со стрелочкой вниз.
            web_bar_restore_tab(p)
        } else {
            let fs = p.font_size;
            let service = self.source.web_service().unwrap_or(WebService::Yandex);
            let running = self
                .web_player
                .as_ref()
                .is_some_and(|process| process.service() == service);

            let nav_color = if running { p.text } else { p.muted };
            let back_button = browser_nav_button(
                p,
                icons::arrow_back_icon(nav_color, 18.0),
                running.then_some(Message::WebBack),
            );
            let forward_button = browser_nav_button(
                p,
                icons::arrow_forward_icon(nav_color, 18.0),
                running.then_some(Message::WebForward),
            );
            let refresh_button = browser_nav_button(
                p,
                icons::refresh_icon(nav_color, 18.0),
                running.then_some(Message::WebReload),
            );

            let url_input = text_input(service.default_url(), &self.web_url_input)
                .id(text_input::Id::new(format!("web-url-{}", service.key())))
                .on_input(Message::WebUrlChanged)
                .on_submit(Message::WebUrlSubmit)
                .padding([10, 14])
                .size(fs)
                .width(Length::Fill)
                .style(move |_, status| text_input_style(p, status));

            let open_button = button(
                container(
                    row![
                        icons::refresh_icon(p.on_accent(), 16.0),
                        text("Открыть / Перезапустить веб-плеер")
                            .size(fs - 1.0)
                            .color(p.on_accent()),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .align_x(Horizontal::Center),
            )
            .padding([10, 16])
            .style(move |_, status| primary_button_style(p, status))
            .on_press(Message::WebOpen);

            // Компактная круглая кнопка со стрелочкой вверх: сворачивает
            // адресную строку и освобождает место для WebView2.
            let collapse_button = web_bar_collapse_button(p);

            let mut toolbar_row = row![
                back_button,
                forward_button,
                refresh_button,
                url_input,
                open_button,
                collapse_button
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill);
            if self.config.sidebar_mode == "hidden" {
                // При скрытом сайдбаре оставляем доступ к настройкам.
                toolbar_row = toolbar_row.push(settings_button(
                    p,
                    self.show_settings,
                    self.settings_spin_angle(Instant::now()),
                ));
            }

            // Верхняя панель навигации в тёмном iOS-стиле; справа оставляем
            // место под плавающие кнопки окна.
            container(toolbar_row)
                .width(Length::Fill)
                .padding(Padding {
                    top: 10.0,
                    right: 12.0 + window_controls_metrics(p).3,
                    bottom: 10.0,
                    left: 12.0,
                })
                .style(move |_| browser_toolbar_style(p))
                .into()
        };

        // Пустая область под панелью: поверх неё встраивается дочерний WebView2,
        // а виджет запоминает точные логические координаты для команды BOUNDS.
        let slot: Element<'_, Message> = Element::new(WebSlot {
            bounds: Arc::clone(&self.web_slot_bounds),
            bounds_changed: self.web_bounds_changed.clone(),
            hwnd: self.main_hwnd,
            sender: self.web_command_sender.clone(),
            last_sent_bounds: Arc::clone(&self.web_draw_sent_bounds),
        });

        let mut content = column![header]
            .spacing(10)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(banner) = &self.banner {
            content = content.push(notice_banner(p, banner));
        }
        content = content.push(slot);

        // Небольшой равномерный iOS-отступ вокруг WebSlot, чтобы страница
        // аккуратно сжималась внутри рамки окна при изменении размеров.
        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(10)
            .style(move |_| library_style(p))
            .into()
    }

    fn view_library(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        let heading = column![
            text("Библиотека").size(fs + 8.0).color(p.text),
            text(self.library_subtitle()).size(fs - 2.0).color(p.muted),
        ]
        .spacing(2)
        .width(Length::Fill);
        let controls_inset = window_controls_metrics(p).3;
        let mut heading_row = row![heading]
            .width(Length::Fill)
            .align_y(Alignment::Center)
            .padding(Padding {
                top: 0.0,
                right: controls_inset,
                bottom: 0.0,
                left: 0.0,
            });
        if self.config.sidebar_mode == "hidden" {
            heading_row = heading_row.push(settings_button(
                p,
                self.show_settings,
                self.settings_spin_angle(Instant::now()),
            ));
        }

        let search_input = text_input("Поиск по названию или исполнителю…", &self.search_query)
            .id(text_input::Id::new("library-search"))
            .on_input(Message::SearchChanged)
            .on_submit(Message::SearchSubmit)
            .padding([12, 16])
            .size(fs + 1.0)
            .width(Length::Fill)
            .style(move |_, status| text_input_style(p, status));

        let search_button = button(
            container(
                row![
                    icons::search_icon(p.on_accent(), 16.0),
                    text("Найти").size(fs).color(p.on_accent()),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .align_x(Horizontal::Center),
        )
        .width(Length::Fixed(112.0))
        .padding([12, 16])
        .style(move |_, status| primary_button_style(p, status))
        .on_press(Message::SearchSubmit);

        let search_row = row![search_input, search_button]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill);

        let table_header = container(
            row![
                text("№").size(p.small()).color(p.muted).width(Length::Fixed(44.0)),
                text("ТРЕК").size(p.small()).color(p.muted).width(Length::Fill),
                text("ДЛИТЕЛЬНОСТЬ")
                    .size(p.small())
                    .color(p.muted)
                    .width(Length::Fixed(95.0))
                    .align_x(Horizontal::Right),
            ]
            .spacing(12),
        )
        .width(Length::Fill)
        .padding([0, 16]);

        let list_body: Element<'_, Message> = if self.is_scanning {
            empty_state(p, "Сканирование папки…", "Читаем аудиофайлы и теги. Это может занять несколько секунд.")
        } else if self.loading_tracks {
            empty_state(p, "Загрузка треков…", "Получаем список композиций из выбранного источника.")
        } else if self.source != SourceKind::Local && self.tracks.is_empty() {
            empty_state(p, "Треки не загружены", "Выберите плейлист в левой панели или выполните поиск по сервису.")
        } else if self.selected_folder.is_none() && self.source == SourceKind::Local {
            empty_state(p, "Библиотека пуста", "Нажмите «Выбрать папку», чтобы загрузить музыку с компьютера.")
        } else if self.tracks.is_empty() {
            empty_state(p, "Аудиофайлы не найдены", "Поддерживаются MP3, FLAC, OGG и WAV. Попробуйте выбрать другую папку.")
        } else if self.visible.is_empty() {
            empty_state(p, "Ничего не найдено", "Попробуйте изменить поисковый запрос.")
        } else {
            let rows: Vec<Element<'_, Message>> = self
                .visible
                .iter()
                .enumerate()
                .map(|(index, track)| {
                    let current = self.is_current(track);
                    let duration = if track.duration_secs > 0 {
                        format_duration(track.duration_secs)
                    } else {
                        "--:--".into()
                    };
                    button(
                        row![
                            text((index + 1).to_string())
                                .size(fs - 1.0)
                                .color(p.muted)
                                .width(Length::Fixed(44.0)),
                            text(format_track(track, &self.config.track_format))
                                .size(fs)
                                .color(if current { p.accent_soft() } else { p.text })
                                .width(Length::Fill),
                            text(duration)
                                .size(fs - 1.0)
                                .color(p.muted)
                                .width(Length::Fixed(95.0))
                                .align_x(Horizontal::Right),
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding(p.pad(11.0, 16.0))
                    .style(move |_, status| track_row_style(p, status, current))
                    .on_press(Message::PlayTrack(track.clone()))
                    .into()
                })
                .collect();
            let library_scroll = scrollable(column(rows).spacing(4).width(Length::Fill))
                .id(self.scroll_library.id.clone())
                .on_scroll(scroll_viewport_message(SmoothScrollArea::Library))
                .width(Length::Fill)
                .height(Length::Fill);
            WheelCapture::new(library_scroll.into(), SmoothScrollArea::Library).into()
        };

        let mut content = column![heading_row];
        if self.source == SourceKind::Local {
            content = content.push(self.local_folder_bar(p));
        }
        content = content.push(search_row);
        if let Some(banner) = &self.banner {
            content = content.push(notice_banner(p, banner));
        }
        content = content.push(table_header).push(list_body);

        container(content.spacing(14).width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(24)
            .style(move |_| library_style(p))
            .into()
    }

    fn local_folder_bar(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        let (name, path) = match &self.selected_folder {
            Some(folder) => (
                folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| folder.display().to_string()),
                folder.display().to_string(),
            ),
            None => (
                "Папка не выбрана".into(),
                "Нажмите «Выбрать папку», чтобы загрузить музыку".into(),
            ),
        };
        let label = if self.is_scanning { "Сканирование…" } else { "Выбрать папку" };
        let button = button(
            container(
                row![
                    icons::folder_icon(p.on_accent(), 16.0),
                    text(label).size(fs - 1.0).color(p.on_accent()),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .align_x(Horizontal::Center),
        )
        .width(Length::Fixed(180.0))
        .padding([10, 14])
        .style(move |_, status| primary_button_style(p, status))
        .on_press_maybe((!self.is_scanning).then_some(Message::ChooseFolder));

        // Кнопки обновления и отмены сканирования находятся рядом с выбором папки.
        let mut actions = row![button, reload_button(p)]
            .spacing(8)
            .align_y(Alignment::Center);
        if self.is_scanning {
            actions = actions.push(round_icon_button(
                p,
                icons::close_icon(p.text, 18.0),
                Message::CancelLocalScan,
                false,
            ));
        }

        container(
            row![
                icons::folder_icon(p.text, 22.0),
                column![
                    text("ЛОКАЛЬНАЯ МУЗЫКА").size(p.small()).color(p.muted),
                    text(name).size(fs).color(p.text),
                    text(path).size(p.small()).color(p.muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                actions,
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding(14)
        .style(move |_| panel_style(p))
        .into()
    }

    fn view_settings(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        // Единая точка отсчёта для анимаций всех тумблеров на этот кадр.
        let now = Instant::now();
        let header = container(
            column![
                text("Настройки").size(fs + 8.0).color(p.text),
                text("Оформление, аккаунты и расположение элементов плеера")
                    .size(fs - 2.0)
                    .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: window_controls_metrics(p).3,
            bottom: 0.0,
            left: 0.0,
        });

        let mut theme_rows: Vec<Element<'_, Message>> = Vec::new();
        for (name, theme) in &self.themes {
            let active = *name == self.config.theme;
            let swatch = container(horizontal_space())
                .width(Length::Fixed(16.0))
                .height(Length::Fixed(16.0))
                .style(move |_| container::Style {
                    background: Some(Background::Color(parse_hex_or(&theme.accent, p.accent))),
                    border: Border { color: p.surface, width: 2.0, radius: 8.0.into() },
                    ..Default::default()
                });
            let dot = container(horizontal_space())
                .width(Length::Fixed(8.0))
                .height(Length::Fixed(8.0))
                .style(move |_| container::Style {
                    background: active.then_some(Background::Color(p.accent_soft())),
                    border: Border { radius: 4.0.into(), ..Default::default() },
                    ..Default::default()
                });
            let marker = container(dot)
                .width(Length::Fixed(18.0))
                .height(Length::Fixed(18.0))
                .align_x(Horizontal::Center)
                .align_y(Alignment::Center)
                .style(move |_| container::Style {
                    border: Border {
                        color: if active { p.accent } else { p.muted },
                        width: 1.5,
                        radius: 9.0.into(),
                    },
                    ..Default::default()
                });
            theme_rows.push(
                button(
                    row![
                        swatch,
                        text(prettify_theme(name))
                            .size(fs)
                            .color(if active { p.accent_soft() } else { p.text }),
                        horizontal_space(),
                        marker,
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                )
                .width(Length::Fill)
                .padding([11, 14])
                .style(move |_, status| option_button_style(p, status, active))
                .on_press(Message::SelectTheme(name.clone()))
                .into(),
            );
        }

        let open_themes_button = button(
            row![
                icons::folder_icon(p.text, 16.0),
                text("Открыть папку тем")
                    .size((fs - 1.0).max(10.0))
                    .color(p.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 14])
        .style(move |_, status| secondary_button_style(p, status))
        .on_press(Message::OpenThemesFolder);
        let edit_web_css_button = button(
            text("Редактировать CSS веб-плееров")
                .size((fs - 1.0).max(10.0))
                .color(p.text),
        )
        .padding([8, 14])
        .style(move |_, status| secondary_button_style(p, status))
        .on_press(Message::OpenWebCssEditor);
        let theme_buttons = row![open_themes_button, edit_web_css_button]
            .spacing(8)
            .align_y(Alignment::Center);
        let themes_actions = row![
            text("Файлы в themes/ применяются сразу после сохранения")
                .size(p.small())
                .color(p.muted),
            horizontal_space(),
            theme_buttons,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let follow_theme_active = self.config.custom_accent.is_none();
        let follow_theme_button = button(
            text("По теме")
                .size((fs - 1.0).max(10.0))
                .color(if follow_theme_active { p.accent_soft() } else { p.text }),
        )
        .padding([8, 12])
        .style(move |_, status| option_button_style(p, status, follow_theme_active))
        .on_press(Message::SelectAccent(None));

        let mut accent_items: Vec<Element<'_, Message>> = vec![follow_theme_button.into()];
        for &(label, hex) in &ACCENT_PRESETS {
            let selected = self
                .config
                .custom_accent
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case(hex));
            accent_items.push(accent_swatch_button(p, label, hex, selected));
        }

        // Вертикальная перегородка между пресетами и кнопкой «Свой цвет».
        let accent_divider = container(
            container(horizontal_space())
                .width(Length::Fixed(1.0))
                .height(Length::Fixed(24.0))
                .style(move |_| container::Style {
                    background: Some(Background::Color(Color {
                        a: 0.45,
                        ..p.border_color
                    })),
                    ..Default::default()
                }),
        )
        .padding([0, 4]);
        accent_items.push(accent_divider.into());
        let current_accent_hex = color_to_hex(p.accent);

        // Акцентная кнопка «Свой цвет» в стиле iOS: раскрывает и сворачивает палитру.
        let custom_color_button = button(
            text("Свой цвет")
                .size((fs - 1.0).max(10.0))
                .color(p.on_accent())
                .align_x(Horizontal::Center),
        )
        .padding([8, 14])
        .style(move |_, status| primary_button_style(p, status))
        .on_press(Message::ToggleHexPalette);
        let accent_row = row![
            row(accent_items).spacing(8).align_y(Alignment::Center),
            horizontal_space(),
            custom_color_button,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        // Карточка интерактивной шестиугольной палитры раскрывается под строкой акцента.
        let palette_section: Option<Element<'_, Message>> =
            if self.show_hex_palette || self.hex_palette_anim.is_some() {
                let reveal = match self.hex_palette_anim {
                    Some(anim) => {
                        let progress = ease_out_cubic(anim.progress(Instant::now()));
                        if anim.opening { progress } else { 1.0 - progress }
                    }
                    None => 1.0,
                };
                let canvas = Canvas::new(HexPaletteProgram {
                    selected_hex: self.config.custom_accent.clone(),
                })
                .width(Length::Fill)
                .height(Length::Fixed(HEX_PALETTE_HEIGHT));

                // Правый верхний угол карточки: компактный ввод HEX и кнопка «ОК».
                let palette_input = text_input("HEX", &self.accent_input)
                    .on_input(Message::AccentInputChanged)
                    .on_submit(Message::ApplyCustomAccent)
                    .padding([8, 10])
                    .size((fs - 1.0).max(10.0))
                    .width(Length::Fill)
                    .style(move |_, status| text_input_style(p, status));
                let ok_button = button(
                    text("ОК")
                        .size((fs - 1.0).max(10.0))
                        .color(p.text)
                        .align_x(Horizontal::Center),
                )
                .padding([8, 12])
                .style(move |_, status| secondary_button_style(p, status))
                .on_press(Message::ApplyCustomAccent);
                let hex_entry_row = row![palette_input, ok_button]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);

                // Правый нижний угол: акцентная iOS-кнопка «Готово» плавно сворачивает карточку.
                let palette_done_button = button(
                    text("Готово")
                        .size((fs - 1.0).max(10.0))
                        .color(p.on_accent())
                        .width(Length::Fill)
                        .align_x(Horizontal::Center),
                )
                .width(Length::Fill)
                .padding([9, 14])
                .style(move |_, status| primary_button_style(p, status))
                .on_press(Message::CloseHexPalette);
                let palette_side = column![hex_entry_row, vertical_space(), palette_done_button]
                    .spacing(10)
                    .width(Length::Fixed(180.0))
                    .height(Length::Fixed(HEX_PALETTE_HEIGHT));
                let palette_row = row![canvas, palette_side]
                    .spacing(12)
                    .align_y(Alignment::Start)
                    .width(Length::Fill);

                let info_row = row![
                    text("Нажмите или проведите по сотам, чтобы выбрать цвет")
                        .size(p.small())
                        .color(p.muted),
                    horizontal_space(),
                    text(format!("Текущий цвет {current_accent_hex}"))
                        .size(p.small())
                        .color(p.text),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .width(Length::Fill);
                let card = container(
                    column![palette_row, info_row]
                        .spacing(10)
                        .width(Length::Fill),
                )
                .width(Length::Fill)
                .padding(12)
                .style(move |_| panel_style(p));
                Some(Element::new(PaletteReveal {
                    content: card.into(),
                    reveal,
                }))
            } else {
                None
            };

        let accent_caption = match self.config.custom_accent.as_deref() {
            Some(hex) => match ACCENT_PRESETS
                .iter()
                .find(|(_, preset_hex)| hex.eq_ignore_ascii_case(preset_hex))
            {
                Some((label, _)) => format!("{label} {hex} · перекрывает акцент темы"),
                None => format!("Свой цвет {hex} перекрывает акцент темы"),
            },
            None => format!("Используется акцент темы «{}»", prettify_theme(&self.config.theme)),
        };
        let accent_heading = row![
            text("Акцентный цвет").size(fs).color(p.text),
            horizontal_space(),
            text(accent_caption).size(p.small()).color(p.muted),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let is_bottom = self.config.player_position != "top";
        let position_buttons = row![
            button(
                text("Снизу").size(fs).color(if is_bottom { p.accent_soft() } else { p.text })
                    .width(Length::Fill).align_x(Horizontal::Center),
            )
            .width(Length::Fill)
            .padding([11, 14])
            .style(move |_, status| option_button_style(p, status, is_bottom))
            .on_press(Message::SelectPlayerPosition("bottom".into())),
            button(
                text("Сверху").size(fs).color(if is_bottom { p.text } else { p.accent_soft() })
                    .width(Length::Fill).align_x(Horizontal::Center),
            )
            .width(Length::Fill)
            .padding([11, 14])
            .style(move |_, status| option_button_style(p, status, !is_bottom))
            .on_press(Message::SelectPlayerPosition("top".into())),
        ]
        .spacing(10)
        .width(Length::Fill);

        // iOS-сегментированный переключатель режима боковой панели.
        let sidebar_mode = self.config.sidebar_mode.as_str();
        let sidebar_segment = row![
            segmented_option(
                p,
                "Полная",
                sidebar_mode == "full",
                Message::SelectSidebarMode("full".into())
            ),
            segmented_option(
                p,
                "Только иконки",
                sidebar_mode == "compact",
                Message::SelectSidebarMode("compact".into())
            ),
            segmented_option(
                p,
                "Скрыта",
                sidebar_mode == "hidden",
                Message::SelectSidebarMode("hidden".into())
            ),
        ]
        .spacing(10)
        .width(Length::Fill);
        let sidebar_block = column![
            text("Боковая панель").size(fs).color(p.text),
            text("Полная — с подписями и плейлистами; «Только иконки» — узкая панель 64 px")
                .size(fs - 2.0)
                .color(p.muted),
            sidebar_segment,
        ]
        .spacing(6)
        .width(Length::Fill);

        // iOS-сегментированный переключатель плотности интерфейса.
        let density_mode = self.config.ui_density.as_str();
        let density_segment = row![
            segmented_option(
                p,
                "Компактный",
                density_mode == "compact",
                Message::SelectUiDensity("compact".into())
            ),
            segmented_option(
                p,
                "Обычный",
                density_mode == "normal",
                Message::SelectUiDensity("normal".into())
            ),
            segmented_option(
                p,
                "Крупный",
                density_mode == "spacious",
                Message::SelectUiDensity("spacious".into())
            ),
        ]
        .spacing(10)
        .width(Length::Fill);
        let density_block = column![
            text("Плотность интерфейса").size(fs).color(p.text),
            text("Масштабирует размер шрифта и отступы строк треков и плейлистов")
                .size(fs - 2.0)
                .color(p.muted),
            density_segment,
        ]
        .spacing(6)
        .width(Length::Fill);

        // Сегментированный переключатель формы кнопок и значков.
        let button_shape = self.config.button_shape.as_str();
        let shape_segment = row![
            segmented_option(
                p,
                "Капля",
                button_shape == "drop",
                Message::SelectButtonShape("drop".into())
            ),
            segmented_option(
                p,
                "Скруглённый",
                button_shape == "rounded",
                Message::SelectButtonShape("rounded".into())
            ),
            segmented_option(
                p,
                "Круглый",
                button_shape == "round",
                Message::SelectButtonShape("round".into())
            ),
        ]
        .spacing(10)
        .width(Length::Fill);
        let shape_block = column![
            text("Вид значков").size(fs).color(p.text),
            text("Форма кнопок и значков: капля, скруглённая или круглая")
                .size(fs - 2.0)
                .color(p.muted),
            shape_segment,
        ]
        .spacing(6)
        .width(Length::Fill);

        // Переключатель эффекта окна: обычный фон или встроенное «Стекло» с градиентом.
        let glass_enabled = self.config.window_effect == WINDOW_EFFECT_GLASS;
        let window_effect_segment = row![
            segmented_option(
                p,
                "Обычный",
                !glass_enabled,
                Message::SelectWindowEffect(WINDOW_EFFECT_NONE.into())
            ),
            segmented_option(
                p,
                "Градиент",
                glass_enabled,
                Message::SelectWindowEffect(WINDOW_EFFECT_GLASS.into())
            ),
        ]
        .spacing(10)
        .width(Length::Fill);
        let window_effect_block = column![
            text("Эффект окна").size(fs).color(p.text),
            text("Градиент плавно меняет цвета при смене темы или акцента")
                .size(fs - 2.0)
                .color(p.muted),
            window_effect_segment,
        ]
        .spacing(6)
        .width(Length::Fill);

        // Ползунок прозрачности подложки активен только при включённом «Стекле».
        let opacity_value = self.window_opacity();
        let opacity_percent = format!("{}%", (opacity_value * 100.0).round() as u32);
        let opacity_text_color = if glass_enabled { p.text } else { p.muted };
        let opacity_slider = slider(
            WINDOW_OPACITY_MIN..=WINDOW_OPACITY_MAX,
            opacity_value,
            Message::WindowOpacityChanged,
        )
        .step(0.01_f32)
        .width(Length::Fill)
        .height(22.0)
        .style(move |_, status| window_opacity_slider_style(p, status, glass_enabled));
        let opacity_block = column![
            row![
                text("Прозрачность подложки").size(fs).color(opacity_text_color),
                horizontal_space(),
                text(opacity_percent)
                    .size(fs - 1.0)
                    .color(opacity_text_color)
                    .width(Length::Fixed(48.0))
                    .align_x(Horizontal::Right),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            opacity_slider,
            text(if glass_enabled {
                "Чем меньше значение, тем сильнее сквозь панели виден градиент"
            } else {
                "Доступно при выборе эффекта «Градиент»"
            })
            .size(fs - 2.0)
            .color(p.muted),
        ]
        .spacing(6)
        .width(Length::Fill);

        let minimize_enabled = self.config.minimize_to_tray;
        let minimize_value =
            self.switch_value(SwitchKey::MinimizeToTray, minimize_enabled, now);
        let minimize_switch = settings_switch(
            p,
            minimize_enabled,
            minimize_value,
            Message::ToggleMinimizeToTray,
        );
        let minimize_row = row![
            column![
                text("Сворачивать в системный трей при закрытии").size(fs).color(p.text),
                text("Музыка продолжает играть без окна").size(fs - 2.0).color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            minimize_switch,
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let discord_enabled = self.config.discord_rpc;
        let discord_value = self.switch_value(SwitchKey::DiscordRpc, discord_enabled, now);
        let discord_switch = settings_switch(
            p,
            discord_enabled,
            discord_value,
            Message::ToggleDiscordRpc,
        );
        let discord_row = row![
            column![
                text("Показывать статус в Discord (Rich Presence)").size(fs).color(p.text),
                text("Название трека и исполнитель в профиле Discord (только для локальной музыки)").size(fs - 2.0).color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            discord_switch,
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let mut appearance = column![
            text("Тема оформления").size(fs).color(p.text),
            column(theme_rows).spacing(8).width(Length::Fill),
            themes_actions,
            accent_heading,
            accent_row,
        ]
        .spacing(12)
        .width(Length::Fill);
        if let Some(palette) = palette_section {
            appearance = appearance.push(palette);
        }
        let appearance = appearance
            .push(text("Позиция панели плеера").size(fs).color(p.text))
            .push(position_buttons)
            .push(sidebar_block)
            .push(density_block)
            .push(shape_block)
            .push(window_effect_block)
            .push(opacity_block)
            .push(minimize_row)
            .push(discord_row);
        let appearance_section = settings_section(p, "ОФОРМЛЕНИЕ И ИНТЕРФЕЙС", appearance.into());

        let cache_size_text = text(format!(
            "Занято в кэше обложек: {:.1} МБ",
            self.cache_size_bytes as f64 / 1_048_576.0
        ))
        .size(fs - 1.0)
        .color(p.muted);
        let clear_cache_button = button(
            text("Очистить кэш обложек")
                .size(fs - 1.0)
                .color(p.text)
                .align_x(Horizontal::Center),
        )
        .padding([9, 16])
        .style(move |_, status| secondary_button_style(p, status))
        .on_press(Message::ClearCoverCache);
        let cache_content = row![cache_size_text, horizontal_space(), clear_cache_button]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        let cache_section = settings_section(p, "КЭШ ОБЛОЖЕК", cache_content.into());

        let adguard_value = self.switch_value(
            SwitchKey::Adguard,
            self.config.enable_adguard,
            now,
        );
        let adguard_row = row![
            column![
                text("AdGuard (блокировка рекламы в веб-плеерах)").size(fs).color(p.text),
                text("Скрывает рекламные вставки во встроенных онлайн-плеерах")
                    .size(fs - 2.0)
                    .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            settings_switch(
                p,
                self.config.enable_adguard,
                adguard_value,
                Message::ToggleAdguard,
            ),
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let vkstyles_value = self.switch_value(
            SwitchKey::VkStyles,
            self.config.enable_vkstyles,
            now,
        );
        let vkstyles_row = row![
            column![
                text("VK Styles (темы и оформление для VK Музыки)").size(fs).color(p.text),
                text("Подключает пользовательские темы в веб-плеере VK Музыки")
                    .size(fs - 2.0)
                    .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            settings_switch(
                p,
                self.config.enable_vkstyles,
                vkstyles_value,
                Message::ToggleVkStyles,
            ),
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let extensions_content = column![adguard_row, vkstyles_row]
            .spacing(12)
            .width(Length::Fill);
        let extensions_section = settings_section(
            p,
            "РАСШИРЕНИЯ ВЕБ-ПЛЕЕРА",
            extensions_content.into(),
        );

        // Секция «Источники в меню»: включение и отключение сервисов в сайдбаре.
        let enabled_sources_count = self.config.enabled_sources.len();
        let mut source_rows: Vec<Element<'_, Message>> = Vec::new();
        for source in SourceKind::ALL {
            let enabled = self.config.source_enabled(source.key());
            let last_enabled = enabled && enabled_sources_count <= 1;
            let label = match source {
                SourceKind::Local => "Локальная музыка",
                _ => source.title(),
            };
            let hint = if last_enabled {
                "Минимум один источник должен оставаться включённым"
            } else if enabled {
                "Отображается в боковой панели"
            } else {
                "Скрыт в боковой панели"
            };
            let switch_value =
                self.switch_value(SwitchKey::Source(source.key()), enabled, now);
            let switch: Element<'_, Message> = if last_enabled {
                settings_switch_maybe(p, true, 1.0, None)
            } else {
                settings_switch(
                    p,
                    enabled,
                    switch_value,
                    Message::ToggleSource(source),
                )
            };
            source_rows.push(
                row![
                    column![
                        text(label).size(fs).color(p.text),
                        text(hint).size(fs - 2.0).color(p.muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    switch,
                ]
                .spacing(16)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .into(),
            );
        }
        let sources_content = column(source_rows).spacing(12).width(Length::Fill);
        let sources_section = settings_section(p, "ИСТОЧНИКИ В МЕНЮ", sources_content.into());

        let accounts = column![
            web_account_row(p, WebService::Yandex),
            web_account_row(p, WebService::Vk),
            web_account_row(p, WebService::Spotify),
        ]
        .spacing(8)
        .width(Length::Fill);
        let accounts_section = settings_section(p, "АККАУНТЫ", accounts.into());

        let done_button = button(
            text("Готово").size(fs).color(p.on_accent())
                .width(Length::Fill).align_x(Horizontal::Center),
        )
        .width(Length::Fixed(160.0))
        .padding([11, 18])
        .style(move |_, status| primary_button_style(p, status))
        .on_press(Message::CloseSettings);

        let actions = row![
            text("Изменения сохраняются автоматически").size(p.small()).color(p.muted),
            horizontal_space(),
            done_button,
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let mut body = column![header];
        if let Some(banner) = &self.banner {
            body = body.push(notice_banner(p, banner));
        }
        let body = body
            .push(appearance_section)
            .push(cache_section)
            .push(extensions_section)
            .push(sources_section)
            .push(accounts_section)
            .push(actions)
            .spacing(16)
            .width(Length::Fill)
            .max_width(760.0);

        let settings_scroll = scrollable(
            container(body)
                .width(Length::Fill)
                .align_x(Horizontal::Center)
                .padding([24, 32]),
        )
        .id(self.scroll_settings.id.clone())
        .on_scroll(scroll_viewport_message(SmoothScrollArea::Settings))
        .width(Length::Fill)
        .height(Length::Fill);

        container(WheelCapture::new(
            settings_scroll.into(),
            SmoothScrollArea::Settings,
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| library_style(p))
        .into()
    }

    fn view_player(&self, p: Palette) -> Element<'_, Message> {
        let now = Instant::now();
        let fs = p.font_size;
        let density = p.density;
        let current = self.status.current_track.as_ref();
        let has_current = current.is_some();
        let has_tracks = !self.tracks.is_empty();
        let title = current.map(|t| t.title.clone()).unwrap_or_else(|| "Ничего не играет".into());
        let subtitle = current.map(|t| t.artist.clone()).unwrap_or_else(|| "Выберите трек из библиотеки".into());

        let capsule_height = (66.0 * density).clamp(60.0, 78.0);
        let artwork_size = (44.0 * density).clamp(38.0, 52.0);
        let artwork_radius = (10.0 * density).clamp(8.0, 12.0);
        let artwork = if let Some(handle) = &self.cover_handle {
            container(
                image(image::Handle::clone(handle))
                    .width(Length::Fixed(artwork_size))
                    .height(Length::Fixed(artwork_size))
                    .content_fit(ContentFit::Cover),
            )
            .width(Length::Fixed(artwork_size))
            .height(Length::Fixed(artwork_size))
            .clip(true)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                border: Border { radius: artwork_radius.into(), ..Default::default() },
                ..Default::default()
            })
        } else {
            container(icons::music_icon(
                if has_current { p.accent_soft() } else { p.muted },
                (artwork_size * 0.46).max(16.0),
            ))
            .width(Length::Fixed(artwork_size))
            .height(Length::Fixed(artwork_size))
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                border: Border { radius: artwork_radius.into(), ..Default::default() },
                ..Default::default()
            })
        };

        // Обложка в нижней панели — кнопка открытия подробностей трека:
        // по hover появляется мягкая подсветка, клик открывает карточку.
        let artwork_button_size = artwork_size + 4.0;
        let artwork_button = button(
            container(artwork)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(artwork_button_size))
        .height(Length::Fixed(artwork_button_size))
        .padding(2)
        .style(move |_, status| {
            let (background, border_color) = match status {
                button::Status::Hovered => {
                    (p.hover().scale_alpha(0.55), p.accent_soft().scale_alpha(0.55))
                }
                button::Status::Pressed => {
                    (p.border.scale_alpha(0.85), p.accent_soft().scale_alpha(0.85))
                }
                _ => (Color::TRANSPARENT, Color::TRANSPARENT),
            };
            button::Style {
                background: Some(Background::Color(background)),
                text_color: p.text,
                border: Border {
                    color: border_color,
                    width: 1.0,
                    radius: artwork_radius.into(),
                },
                shadow: Shadow::default(),
            }
        })
        .on_press_maybe(has_current.then_some(Message::OpenTrackDetails));

        // Левая капсула: обложка, статус и информация о текущем треке.
        let left_capsule = container(
            row![
                artwork_button,
                column![
                    text("СЕЙЧАС ИГРАЕТ")
                        .size((fs - 4.0).max(9.0))
                        .color(p.accent)
                        .wrapping(Wrapping::None),
                    text(title)
                        .size(fs + 1.0)
                        .color(if has_current { p.text } else { p.muted })
                        .wrapping(Wrapping::None),
                    text(subtitle)
                        .size((fs - 1.0).max(9.0))
                        .color(p.muted)
                        .wrapping(Wrapping::None),
                ]
                .spacing((1.0 * density).max(1.0))
                .width(Length::Fill),
            ]
            .spacing((10.0 * density).clamp(8.0, 14.0))
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(5))
        .height(Length::Fixed(capsule_height))
        .padding(p.pad(0.0, 12.0))
        .align_y(Alignment::Center)
        .clip(true)
        .style(move |_| player_capsule_style(p, p.radius));

        let shuffle_color = if self.shuffle { p.accent_soft() } else { p.muted };
        let shuffle_button = control_button(
            p,
            icons::shuffle_icon(shuffle_color, 18.0),
            44.0,
            has_tracks.then_some(Message::ToggleShuffle),
            false,
            self.shuffle,
        );
        let prev_button = control_button(
            p,
            icons::prev_icon(p.text, 18.0),
            44.0,
            has_tracks.then_some(Message::Prev),
            false,
            false,
        );
        let play_icon = if self.status.is_playing {
            icons::pause_icon(p.on_accent(), 20.0)
        } else {
            icons::play_icon(p.on_accent(), 20.0)
        };
        let play_button = control_button(
            p,
            play_icon,
            56.0,
            has_current.then_some(Message::TogglePause),
            true,
            false,
        );
        let next_button = control_button(
            p,
            icons::next_icon(p.text, 18.0),
            44.0,
            has_tracks.then_some(Message::Next),
            false,
            false,
        );
        let repeat_active = self.repeat_mode != RepeatMode::Off;
        let repeat_icon = match self.repeat_mode {
            RepeatMode::Off => icons::repeat_off_icon(p.muted, 18.0),
            RepeatMode::All => icons::repeat_all_icon(p.accent_soft(), 18.0),
            RepeatMode::One => icons::repeat_one_icon(p.accent_soft(), 18.0),
        };
        let repeat_button = control_button(
            p,
            repeat_icon,
            44.0,
            has_tracks.then_some(Message::CycleRepeat),
            false,
            repeat_active,
        );

        // Центральная капсула: кнопки управления внутри общей подложки.
        let control_gap = (8.0 * density).clamp(6.0, 12.0);
        let controls_padding = (14.0 * density).clamp(10.0, 18.0);
        let controls_width = 44.0 * 4.0 + 56.0 + control_gap * 4.0 + controls_padding * 2.0;
        let controls = container(
            row![
                shuffle_button,
                prev_button,
                play_button,
                next_button,
                repeat_button
            ]
            .spacing(control_gap)
            .align_y(Alignment::Center),
        )
        .width(Length::Fixed(controls_width))
        .height(Length::Fixed(capsule_height))
        .padding([0.0, controls_padding])
        .align_x(Horizontal::Center)
        .align_y(Alignment::Center)
        .style(move |_| player_capsule_style(p, p.radius));

        // Правая капсула: громкость и процент внутри отдельного «острова».
        let volume_slider = slider(0.0..=1.0, self.status.volume, Message::VolumeChanged)
            .step(0.01_f32)
            .width(Length::Fill)
            .height(22.0)
            .style(move |_, status| volume_slider_style(p, status));
        let volume_percent = format!("{}%", (self.status.volume * 100.0).round() as u32);
        let volume_width = (46.0 * density).clamp(38.0, 56.0);
        let volume = container(
            row![
                icons::volume_icon(p.muted, 18.0),
                volume_slider,
                text(volume_percent)
                    .size((fs - 2.0).max(9.0))
                    .color(p.text)
                    .width(Length::Fixed(volume_width))
                    .align_x(Horizontal::Right),
            ]
            .spacing((10.0 * density).clamp(8.0, 14.0))
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(3))
        .height(Length::Fixed(capsule_height))
        .padding(p.pad(0.0, 12.0))
        .align_y(Alignment::Center)
        .style(move |_| player_capsule_style(p, p.radius));

        let capsules_row = row![left_capsule, controls, volume]
            .spacing((10.0 * density).clamp(8.0, 14.0))
            .align_y(Alignment::Center)
            .width(Length::Fill);

        let duration_secs = current.map(|t| t.duration_secs).unwrap_or(0);
        let duration = duration_secs as f32;
        let max_position = if duration > 0.0 { duration } else { 1.0 };
        let position = if has_current {
            self.seek_preview.unwrap_or(self.status.position).clamp(0.0, max_position)
        } else {
            0.0
        };
        let duration_label = if duration_secs > 0 { format_duration(duration_secs) } else { "--:--".into() };
        let expand = self.seek_expand_value(now).clamp(0.0, 1.0);
        let seek_height = (24.0 * density).clamp(20.0, 30.0);

        let seek_slider = slider(0.0..=max_position, position, Message::SeekChanged)
            .step(0.1_f32)
            .on_release(Message::SeekReleased)
            .height(seek_height)
            .width(Length::Fill)
            .style(move |_, status| seek_slider_style_at(p, status, expand));

        // Время плавно появляется вместе с увеличением полосы и ползунка.
        let time_size = (fs - 2.0).max(9.0);
        let time_color = p.muted.scale_alpha(expand);
        let time_width = ((54.0 * density).clamp(44.0, 64.0) + 8.0 * density) * expand;
        let current_time = container(
            text(format_time(position))
                .size(time_size)
                .color(time_color)
                .wrapping(Wrapping::None),
        )
        .width(Length::Fixed(time_width))
        .clip(true)
        .align_x(Horizontal::Left)
        .align_y(Alignment::Center);
        let total_time = container(
            text(duration_label)
                .size(time_size)
                .color(time_color)
                .wrapping(Wrapping::None),
        )
        .width(Length::Fixed(time_width))
        .clip(true)
        .align_x(Horizontal::Right)
        .align_y(Alignment::Center);

        let seek_row = row![current_time, seek_slider, total_time]
            .spacing(0)
            .align_y(Alignment::Center)
            .width(Length::Fill);

        // MouseArea ловит наведение на всю зону перемотки, не мешая слайдеру
        // обрабатывать нажатие и перетаскивание.
        let seek_area: Element<'_, Message> = MouseArea::new(
            container(seek_row)
                .width(Length::Fill)
                .height(Length::Fixed(seek_height))
                .align_y(Alignment::Center),
        )
        .on_enter(Message::SeekHover(true))
        .on_exit(Message::SeekHover(false))
        .into();

        // Верхний ряд — три отдельные капсулы, под ними компактная перемотка.
        container(
            column![capsules_row, seek_area]
                .spacing((6.0 * density).clamp(4.0, 8.0))
                .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding(p.pad(8.0, 16.0))
        .align_y(Alignment::Center)
        .style(move |_| player_dock_style(p))
        .into()
    }

    /// Синхронизирует оверлей ОС и Discord с текущим состоянием плеера.
    fn sync_system_status(&mut self) {
        let current = self.status.current_track.clone();
        let playing = self.status.is_playing && current.is_some();
        let position = self.status.position.max(0.0);

        let track_changed = match (&self.synced_track, &current) {
            (Some(old), Some(new)) => !old.same_as(new),
            (None, None) => false,
            _ => true,
        };
        let playing_changed = playing != self.synced_playing;
        let discord_toggled = self.config.discord_rpc != self.synced_discord_enabled;
        let forced = std::mem::take(&mut self.system_sync_dirty);
        let should_refresh = track_changed || playing_changed || forced;

        if !should_refresh && !discord_toggled {
            return;
        }

        if (track_changed || forced) && let Some(track) = current.as_ref() {
            self.media
                .set_metadata(&track.title, &track.artist, track.duration_secs);
        }

        if should_refresh {
            match (current.as_ref(), playing) {
                (Some(track), true) => {
                    self.media.set_playing(position);
                    if self.config.discord_rpc {
                        self.discord.set_playing(
                            &track.title,
                            &track.artist,
                            track.duration_secs,
                            position,
                            track.cover_url.as_deref(),
                        );
                    } else {
                        self.discord.clear();
                    }
                }
                (Some(_), false) => {
                    self.media.set_paused(position);
                    self.discord.clear();
                }
                (None, _) => {
                    self.media.set_stopped();
                    self.discord.clear();
                }
            }
        }

        if discord_toggled {
            self.synced_discord_enabled = self.config.discord_rpc;
            self.discord.set_enabled(self.config.discord_rpc);
            if !self.config.discord_rpc {
                self.discord.clear();
            } else if playing && let Some(track) = current.as_ref() {
                self.discord.set_playing(
                    &track.title,
                    &track.artist,
                    track.duration_secs,
                    position,
                    track.cover_url.as_deref(),
                );
            }
        }

        self.synced_track = current;
        self.synced_playing = playing;
    }

    fn handle_media_control(&mut self, event: MediaControlEvent) -> Task<Message> {
        match event {
            MediaControlEvent::Play => {
                if self.status.current_track.is_some() && !self.status.is_playing {
                    return self.update(Message::TogglePause);
                }
            }
            MediaControlEvent::Pause => {
                if self.status.current_track.is_some() && self.status.is_playing {
                    return self.update(Message::TogglePause);
                }
            }
            MediaControlEvent::Toggle => {
                if self.status.current_track.is_some() {
                    return self.update(Message::TogglePause);
                }
            }
            MediaControlEvent::Next => return self.update(Message::Next),
            MediaControlEvent::Previous => return self.update(Message::Prev),
            MediaControlEvent::Stop => {
                if self.status.current_track.is_some() && self.status.is_playing {
                    self.status.is_playing = false;
                    self.system_sync_dirty = true;
                    self.send_command(AudioCommand::TogglePause);
                    self.sync_system_status();
                }
                self.synced_playing = false;
                self.media.set_stopped();
                self.discord.clear();
            }
            _ => {}
        }
        Task::none()
    }

    fn seek_relative(&mut self, delta_secs: f32) {
        if self.status.current_track.is_none() || !delta_secs.is_finite() {
            return;
        }
        let base = self.seek_preview.unwrap_or(self.status.position);
        let duration = self.current_duration();
        let target = if duration > 0.0 {
            (base + delta_secs).clamp(0.0, duration)
        } else {
            (base + delta_secs).max(0.0)
        };
        self.seek_preview = None;
        self.status.position = target;
        self.system_sync_dirty = true;
        self.send_command(AudioCommand::Seek(target));
        self.sync_system_status();
    }

    /// Полностью останавливает фоновые интеграции перед выходом из приложения.
    fn shutdown_integrations(&mut self) {
        // Сбрасываем открытые оверлеи, чтобы состояние не осталось после выхода.
        self.track_details_open = false;
        self.track_details_anim = None;
        // Гарантированно фиксируем громкость и остальные настройки перед закрытием.
        let _ = self.config.save(crate::config::config_path());
        // Закрываем веб-плеер, чтобы WebView2 не оставался в памяти после выхода.
        self.stop_web_player();
        self.discord.shutdown();
        self.media.detach();
    }

    /// Показывает и разворачивает главное окно при выборе трея.
    /// Применяет или снимает скругление внешних углов главного окна:
    /// в развёрнутом состоянии окно должно занимать экран без скруглений.
    fn update_window_rounding(&self) {
        if let Some(hwnd) = self.main_hwnd {
            apply_window_rounding(hwnd, self.maximized);
        }
    }

    fn show_main_window(&mut self) -> Task<Message> {
        self.window_hidden = false;
        self.window_focused = true;
        // После возврата из трея веб-плеер запускается заново с сохранённой сессией.
        if let Some(url) = self.web_resume_url() {
            self.schedule_web_player(&url);
        }
        window::get_latest().then(|id| match id {
            Some(id) => Task::batch([
                window::change_mode(id, window::Mode::Windowed),
                window::minimize(id, false),
                window::gain_focus(id),
            ]),
            None => Task::none(),
        })
    }

    /// Запускает фоновую загрузку обложки при смене текущего трека.
    fn sync_cover(&mut self, tasks: &mut Vec<Task<Message>>) {
        let Some(track) = self.status.current_track.clone() else {
            self.cover_key = None;
            self.cover_handle = None;
            return;
        };
        let key = cache::track_key(&track);
        if self.cover_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.cover_key = Some(key.clone());
        self.cover_handle = None;
        tasks.push(Task::perform(
            run_blocking(move || load_cover_bytes(track)),
            move |result| Message::CoverLoaded {
                key: key.clone(),
                result,
            },
        ));
    }

    fn poll_audio(&mut self) {
        loop {
            match self.audio.events.try_recv() {
                Ok(AudioEvent::Status(status)) => {
                    let previous_track = self.status.current_track.clone();
                    let previous_position = self.status.position;
                    let preview = self.seek_preview;
                    self.status = status;
                    let track_changed = match (&previous_track, &self.status.current_track) {
                        (Some(old), Some(new)) => !old.same_as(new),
                        (None, None) => false,
                        _ => true,
                    };
                    if track_changed {
                        // Карточка подробностей не должна показывать устаревший трек.
                        self.dismiss_track_details();
                    }
                    if track_changed || self.status.position + 1.0 < previous_position {
                        self.prefetch_requested = false;
                        self.system_sync_dirty = true;
                    }
                    if self.status.current_track.is_none() {
                        self.status.position = 0.0;
                        self.seek_preview = None;
                        self.prefetch_requested = false;
                    } else if let Some(position) = preview {
                        self.status.position = position;
                    }
                }
                Ok(AudioEvent::Upcoming(index)) => {
                    if self.upcoming_track_index != index {
                        self.upcoming_track_index = index;
                        self.prefetch_requested = false;
                    }
                }
                Ok(AudioEvent::Error(message)) => self.show_error(message),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.status.is_playing = false;
                    break;
                }
            }
        }
        self.maybe_prefetch();
        self.sync_system_status();
    }

    /// Отправляет фоновую предзагрузку следующего трека на 60% или за 20 сек до конца.
    fn maybe_prefetch(&mut self) {
        if self.prefetch_requested {
            return;
        }
        let Some(current) = self.status.current_track.as_ref() else {
            return;
        };
        let Some(index) = self.upcoming_track_index else {
            return;
        };
        let duration = current.duration_secs as f32;
        if duration <= 0.0 {
            return;
        }
        let position = self.seek_preview.unwrap_or(self.status.position);
        let passed_60_percent = position >= duration * 0.6;
        let near_end = duration - position < 20.0;
        if !passed_60_percent && !near_end {
            return;
        }
        let Some(next_track) = self.tracks.get(index).cloned() else {
            return;
        };
        self.prefetch_requested = true;
        self.send_command(AudioCommand::Prefetch(next_track));
    }

    fn send_command(&mut self, command: AudioCommand) {
        if self.audio.commands.send(command).is_err() {
            self.show_error("Аудиопоток недоступен. Попробуйте перезапустить приложение.");
        }
    }

    /// Обновляет поля адресной строки и текущего адреса веб-плеера.
    fn reset_web_url(&mut self, url: &str) {
        self.web_url_input = url.to_string();
        self.web_url_dirty = false;
        self.web_current_url = url.to_string();
    }

    /// Возвращает безопасный адрес для возобновления работы активного веб-сервиса.
    fn web_resume_url(&self) -> Option<String> {
        let service = self.source.web_service()?;
        let pending = self.web_pending_url.trim();
        if pending.is_empty() {
            return Some(service.default_url().to_string());
        }
        Some(
            service
                .normalize_url(pending)
                .unwrap_or_else(|_| service.default_url().to_string()),
        )
    }

    /// Планирует запуск (или перезапуск) встроенного веб-плеера с указанного адреса.
    fn schedule_web_player(&mut self, url: &str) {
        self.stop_web_player();
        self.web_pending_url = url.to_string();
        self.web_autostart = true;
        self.sync_web_player();
    }

    /// Возвращает текущий адрес активного веб-плеера или стартовый URL сервиса.
    fn current_web_url_or_default(&self, service: WebService) -> String {
        let current = self.web_current_url.trim();
        if current.is_empty() {
            service.default_url().to_string()
        } else {
            current.to_string()
        }
    }

    /// Запускает (перезапускает) одноразовый таймер автообновления страницы.
    fn arm_web_auto_reload(&mut self) {
        // Каждый запуск получает новый уникальный токен, чтобы iced не переиспользовал
        // поток старого таймера с тем же идентификатором подписки.
        self.web_auto_reload_serial = self.web_auto_reload_serial.wrapping_add(1);
        if self.web_auto_reload_serial == 0 {
            self.web_auto_reload_serial = 1;
        }
        self.web_auto_reload_token = self.web_auto_reload_serial;
    }

    /// Отменяет запланированное автообновление страницы.
    fn cancel_web_auto_reload(&mut self) {
        self.web_auto_reload_token = 0;
    }

    /// Перезапускает открытый веб-плеер, чтобы применить новые настройки расширений.
    fn restart_web_player_if_active(&mut self) {
        if self.web_player.is_none() {
            return;
        }
        let Some(service) = self.source.web_service() else {
            return;
        };
        if self.show_settings {
            // Во время открытых настроек процесс не завершаем: изменения
            // расширений применим сразу при закрытии настроек.
            self.web_restart_pending = true;
            return;
        }
        let url = self.current_web_url_or_default(service);
        self.schedule_web_player(&url);
    }

    /// Запускает дочерний процесс WebView2 выбранного сервиса в области-плейсхолдере.
    fn start_web_player(
        &mut self,
        service: WebService,
        url: &str,
        hwnd: isize,
        bounds: WebBounds,
    ) {
        // Перезапуск без потери актуальных границ области просмотра.
        if let Some(mut process) = self.web_player.take() {
            process.shutdown();
        }
        self.web_restart_pending = false;
        self.web_command_sender = None;
        self.reset_web_draw_bounds();
        self.web_autostart = false;
        self.web_pending_url = url.to_string();
        match WebPlayerProcess::spawn(
            service,
            url,
            hwnd,
            bounds,
            self.config.enable_adguard,
            self.config.enable_vkstyles,
        ) {
            Ok(process) => {
                self.web_command_sender = process.command_sender();
                self.web_player = Some(process);
                self.web_current_url = url.to_string();
                self.web_url_input = url.to_string();
                self.web_url_dirty = false;
                self.web_status = "Веб-плеер работает · загрузка страницы…".to_string();
                self.web_sent_bounds = Some(bounds);
                self.web_sent_visible = Some(true);
                self.dismiss_banner();
                // Сразу отправляем актуальный пользовательский CSS (например, если
                // файл изменился между запуском подпроцесса и готовностью страницы).
                self.push_custom_css_to_web_player();
            }
            Err(error) => {
                self.web_player = None;
                self.web_command_sender = None;
                self.web_current_url.clear();
                self.web_status = "Не удалось запустить веб-плеер".to_string();
                self.web_sent_bounds = None;
                self.web_sent_visible = None;
                self.show_error(format!(
                    "Не удалось запустить веб-плеер «{}»: {error}",
                    service.title()
                ));
            }
        }
    }

    /// Останавливает веб-плеер и дожидается освобождения памяти WebView2.
    fn stop_web_player(&mut self) {
        // Запоминаем последний открытый адрес для следующего запуска.
        if self.web_player.is_some() && !self.web_current_url.trim().is_empty() {
            self.web_pending_url = self.web_current_url.clone();
        }
        if let Some(mut process) = self.web_player.take() {
            process.shutdown();
            self.web_status = "Веб-плеер остановлен · память WebView2 освобождена".to_string();
        }
        self.cancel_web_auto_reload();
        self.web_restart_pending = false;
        self.web_command_sender = None;
        self.reset_web_draw_bounds();
        self.web_autostart = false;
        self.web_sent_bounds = None;
        self.web_sent_visible = None;
    }

    /// Сбрасывает запомненные границы области: при следующем показе раздела
    /// плейсхолдер заново сообщит актуальные координаты.
    fn clear_web_slot_bounds(&mut self) {
        if let Ok(mut slot) = self.web_slot_bounds.lock() {
            *slot = None;
        }
        self.reset_web_draw_bounds();
    }

    /// Пересчитывает область WebSlot после изменения высоты верхней панели:
    /// сбрасывает старые координаты, чтобы при перерисовке слот немедленно
    /// отправил WebView2 новые BOUNDS.
    fn refresh_web_slot_geometry(&mut self) {
        if !self.source.is_web() || self.show_settings || self.window_hidden {
            return;
        }
        self.clear_web_slot_bounds();
        self.web_sent_bounds = None;
        self.sync_web_player();
    }

    /// Сбрасывает последние границы, отправленные напрямую из WebSlot::draw.
    fn reset_web_draw_bounds(&mut self) {
        if let Ok(mut sent) = self.web_draw_sent_bounds.lock() {
            *sent = None;
        }
    }

    /// Отправляет в WebView2 команду RELOAD вместе со свежими BOUNDS и VISIBLE:true.
    fn reload_web_player_with_bounds(&mut self) {
        if !self.source.is_web() || self.show_settings || self.window_hidden {
            return;
        }
        let Some(service) = self.source.web_service() else {
            return;
        };
        self.poll_web_player();
        if !self
            .web_player
            .as_ref()
            .is_some_and(|process| process.service() == service)
        {
            return;
        }
        // Принудительно повторяем BOUNDS и VISIBLE, даже если они совпадают
        // с ранее отправленными значениями.
        self.web_sent_bounds = None;
        self.web_sent_visible = None;
        self.reset_web_draw_bounds();
        self.sync_web_player();
        if self.web_player.is_some() {
            self.set_web_visible(true);
            self.send_web_command("RELOAD");
        }
    }

    /// Синхронизирует дочерний WebView2 с областью-плейсхолдером:
    /// запускает процесс при необходимости и отправляет экранные BOUNDS/VISIBLE.
    fn sync_web_player(&mut self) {
        let Some(service) = self.source.web_service() else {
            if self.web_player.is_some() {
                self.stop_web_player();
            }
            return;
        };
        if self.window_hidden {
            if self.web_player.is_some() {
                self.stop_web_player();
            }
            return;
        }
        if self.show_settings {
            // В открытых настройках процесс веб-плеера не завершаем (музыка
            // продолжает играть), но его окно обязательно скрываем.
            let same_service = self
                .web_player
                .as_ref()
                .is_some_and(|process| process.service() == service);
            if same_service {
                self.set_web_visible(false);
            } else if self.web_player.is_some() {
                self.stop_web_player();
            }
            return;
        }
        if self.about_overlay_visible() || self.track_details_overlay_visible() {
            // Как и в настройках, процесс веб-плеера не завершаем: музыка
            // продолжает играть, а окно браузера прячем под оверлеем.
            let same_service = self
                .web_player
                .as_ref()
                .is_some_and(|process| process.service() == service);
            if same_service {
                self.set_web_visible(false);
            } else if self.web_player.is_some() {
                self.stop_web_player();
            }
            return;
        }

        // Процесс другого сервиса не должен оставаться в памяти ни при каких условиях.
        if self
            .web_player
            .as_ref()
            .is_some_and(|process| process.service() != service)
        {
            self.stop_web_player();
            let url = service.default_url().to_string();
            self.reset_web_url(&url);
            self.web_pending_url = url;
            self.web_autostart = true;
        }

        let bounds = self.web_screen_bounds();

        if self.web_player.is_none() {
            // Не создаём окно WebView2, пока главное окно скрыто, свёрнуто
            // или не в фокусе.
            if !self.web_autostart || !self.web_should_be_visible() {
                return;
            }
            let Some(hwnd) = self.main_hwnd else {
                return;
            };
            let Some(bounds) = bounds else {
                return;
            };
            // Пытаемся запустить процесс один раз: после ошибки или неожиданного
            // выхода не перезапускаем его автоматически на каждом тике.
            self.web_autostart = false;
            let pending = self.web_pending_url.clone();
            let url = if pending.trim().is_empty() {
                service.default_url().to_string()
            } else {
                service
                    .normalize_url(&pending)
                    .unwrap_or_else(|_| service.default_url().to_string())
            };
            self.start_web_player(service, &url, hwnd, bounds);
            return;
        }

        if let Some(bounds) = bounds {
            if self.web_sent_bounds != Some(bounds) {
                let command = bounds.to_command();
                if let Err(error) = self.try_web_command(&command) {
                    self.show_error(format!("Не удалось обновить область веб-плеера: {error}"));
                    self.stop_web_player();
                    return;
                }
                self.web_sent_bounds = Some(bounds);
            }
        }
        let visible = self.web_should_be_visible();
        self.set_web_visible(visible);
    }

    /// Вычисляет экранные физические координаты области-плейсхолдера WebSlot:
    /// физическую позицию клиентской области главного окна через `ClientToScreen`
    /// плюс логические координаты WebSlot, умноженные на масштаб DPI окна.
    fn web_screen_bounds(&self) -> Option<WebBounds> {
        let hwnd = self.main_hwnd?;
        let rect = self
            .web_slot_bounds
            .lock()
            .ok()
            .and_then(|slot| *slot)?;
        web_slot_physical_bounds(hwnd, rect)
    }

    /// Открыто или ещё проигрывает анимацию окно «О программе».
    fn about_overlay_visible(&self) -> bool {
        self.about_open || self.about_anim.is_some()
    }

    /// Открыта или ещё проигрывает анимацию карточка подробностей трека.
    fn track_details_overlay_visible(&self) -> bool {
        self.track_details_open || self.track_details_anim.is_some()
    }

    /// Немедленно убирает карточку подробностей трека и возвращает WebView2,
    /// если он был скрыт под ней.
    fn dismiss_track_details(&mut self) {
        if !self.track_details_overlay_visible() {
            return;
        }
        self.track_details_open = false;
        self.track_details_anim = None;
        self.sync_web_player();
        if self.web_player.is_some() {
            let visible = self.web_should_be_visible();
            self.set_web_visible(visible);
        }
    }

    /// Определяет, должен ли встроенный WebView2 быть видимым в данный момент.
    fn web_should_be_visible(&self) -> bool {
        if !self.source.is_web()
            || self.show_settings
            || self.about_overlay_visible()
            || self.track_details_overlay_visible()
            || self.window_hidden
            || !self.window_focused
            || self.window_size.width < 32.0
            || self.window_size.height < 32.0
        {
            return false;
        }
        match self.main_hwnd {
            Some(hwnd) => !main_window_is_iconic(hwnd),
            None => true,
        }
    }

    /// Показывает или скрывает встроенный WebView2, не перезапуская процесс.
    fn set_web_visible(&mut self, visible: bool) {
        if self.web_player.is_none() || self.web_sent_visible == Some(visible) {
            return;
        }
        let command = format!("VISIBLE:{visible}");
        if let Err(error) = self.try_web_command(&command) {
            self.show_error(format!("Не удалось изменить видимость веб-плеера: {error}"));
            self.stop_web_player();
            return;
        }
        self.web_sent_visible = Some(visible);
    }

    /// Служебная отправка команды без пользовательских уведомлений.
    fn try_web_command(&mut self, command: &str) -> Result<(), String> {
        let process = self
            .web_player
            .as_mut()
            .ok_or_else(|| "Веб-плеер не запущен.".to_string())?;
        process.send_command(command)
    }

    /// Обрабатывает события дочернего процесса веб-плеера.
    fn poll_web_player(&mut self) {
        let mut urls: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut exited = false;
        if let Some(process) = self.web_player.as_ref() {
            while let Ok(event) = process.events().try_recv() {
                match event {
                    WebPlayerEvent::Url(url) => urls.push(url),
                    WebPlayerEvent::Error(error) => errors.push(error),
                    WebPlayerEvent::Exited => exited = true,
                }
            }
        }
        if let Some(last) = urls.last() {
            self.web_current_url = last.clone();
            if !self.web_url_dirty {
                self.web_url_input = last.clone();
            }
            self.web_status = "Веб-плеер работает".to_string();
        }
        for error in errors {
            self.show_error(format!("Веб-плеер: {error}"));
        }
        let finished = exited
            || self
                .web_player
                .as_mut()
                .is_some_and(|process| process.has_exited());
        if !finished {
            return;
        }
        let Some(process) = self.web_player.take() else {
            return;
        };
        let error = process.finish();
        self.cancel_web_auto_reload();
        self.web_restart_pending = false;
        self.web_command_sender = None;
        self.reset_web_draw_bounds();
        if !self.web_current_url.trim().is_empty() {
            self.web_pending_url = self.web_current_url.clone();
        }
        self.web_status = "Веб-плеер закрыт · память WebView2 освобождена".to_string();
        self.web_sent_bounds = None;
        self.web_sent_visible = None;
        self.web_autostart = false;
        if let Some(error) = error {
            self.web_status = "Веб-плеер завершился с ошибкой".to_string();
            self.show_error(format!("Веб-плеер завершился с ошибкой: {error}"));
        }
    }

    /// Отправляет команду в окно веб-плеера через `stdin` дочернего процесса.
    fn send_web_command(&mut self, command: &str) {
        let Some(service) = self.source.web_service() else {
            return;
        };
        if !self
            .web_player
            .as_ref()
            .is_some_and(|process| process.service() == service)
        {
            self.show_error(
                "Веб-плеер не запущен. Нажмите «Открыть / Перезапустить веб-плеер».",
            );
            if self.web_player.is_some() {
                self.stop_web_player();
            }
            return;
        }
        let Some(process) = self.web_player.as_mut() else {
            return;
        };
        if let Err(error) = process.send_command(command) {
            self.show_error(format!("Не удалось передать команду веб-плееру: {error}"));
            self.stop_web_player();
        }
    }

    /// Показывает баннер процесса или информации. Повторный вызов с тем же текстом
    /// не сбрасывает время появления, пока процесс ещё выполняется.
    fn show_progress(&mut self, text: &str) {
        let normalized = normalize_progress_text(text);
        let base = if normalized.is_empty() {
            "Загрузка".to_string()
        } else {
            normalized
        };
        let keep_current = self.banner.as_ref().is_some_and(|banner| {
            banner.kind == BannerKind::Progress
                && banner.finish_at.is_none()
                && banner.phase != BannerAnimPhase::Exiting
                && banner.text == base
        });
        if !keep_current {
            self.banner = Some(StatusBanner::progress(&base));
        }
    }

    /// Запускает фоновое сканирование локальной папки с возможностью отмены.
    fn start_local_scan(
        &mut self,
        folder: PathBuf,
        switches_to_local: bool,
        banner_text: &str,
    ) -> Task<Message> {
        if let Some(previous) = self.scan_cancel.take() {
            previous.store(true, Ordering::Relaxed);
        }
        self.scan_serial = self.scan_serial.wrapping_add(1);
        if self.scan_serial == 0 {
            self.scan_serial = 1;
        }
        let scan_id = self.scan_serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.scan_cancel = Some(Arc::clone(&cancel));
        self.scan_switches_to_local = switches_to_local;
        self.is_scanning = true;
        self.show_progress(banner_text);
        let provider = LocalProvider::new(Some(folder.clone()));
        Task::perform(
            async move {
                run_blocking(move || provider.scan_folder_cancellable(&folder, cancel.as_ref()))
                    .await
            },
            move |result| Message::FolderScanned(scan_id, result),
        )
    }

    /// Показывает баннер активного сканирования.
    fn show_scan_progress(&mut self) {
        self.show_progress("Сканирование песен");
    }

    /// Показывает краткое информационное сообщение и скрывает его после минимальной паузы.
    fn show_info(&mut self, text: &str) {
        self.show_progress(text);
        self.finish_progress();
    }

    /// Показывает баннер ошибки с обратным отсчётом на 10 секунд.
    fn show_error(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !text.trim().is_empty() {
            self.banner = Some(StatusBanner::error(text));
        }
    }

    /// Завершает процесс в баннере: если прошло меньше секунды, оставляет его
    /// до истечения минимального времени показа.
    fn finish_progress(&mut self) {
        let Some(banner) = self.banner.as_mut() else {
            return;
        };
        if banner.kind != BannerKind::Progress || banner.finish_at.is_some() {
            return;
        }
        let hide_at = banner.shown_at + PROGRESS_MIN_DISPLAY;
        banner.finish_at = Some(hide_at);
        let now = Instant::now();
        if now >= hide_at {
            banner.begin_exit(now);
        }
    }

    /// Запускает плавное убирание текущего баннера.
    fn dismiss_banner(&mut self) {
        let now = Instant::now();
        if let Some(banner) = self.banner.as_mut() {
            banner.begin_exit(now);
        }
    }

    /// Запускает убирание баннера по истечении времени показа ошибки
    /// или минимальной паузы процесса.
    fn tick_banner(&mut self) {
        let now = Instant::now();
        let hide = self.banner.as_ref().is_some_and(|banner| match banner.kind {
            BannerKind::Progress => banner.finish_at.is_some_and(|hide_at| now >= hide_at),
            BannerKind::Error => banner.expires_at.is_some_and(|expires_at| now >= expires_at),
        });
        if hide {
            if let Some(banner) = self.banner.as_mut() {
                banner.begin_exit(now);
            }
        }
        self.advance_banner_animation_at(now);
    }

    /// Обновляет фазу пружинной анимации по текущему времени.
    fn advance_banner_animation(&mut self) {
        self.advance_banner_animation_at(Instant::now());
    }

    /// Переводит баннер в следующую фазу анимации или удаляет его по завершении ухода.
    fn advance_banner_animation_at(&mut self, now: Instant) {
        let mut remove = false;
        if let Some(banner) = self.banner.as_mut() {
            let elapsed = now.saturating_duration_since(banner.phase_started_at);
            match banner.phase {
                BannerAnimPhase::Entering => {
                    if elapsed >= BANNER_ENTER_DURATION {
                        banner.phase = BannerAnimPhase::Visible;
                        banner.phase_started_at = now;
                    }
                }
                BannerAnimPhase::Exiting => {
                    if elapsed >= BANNER_EXIT_DURATION {
                        remove = true;
                    }
                }
                BannerAnimPhase::Visible => {}
            }
        }
        if remove {
            self.banner = None;
        }
    }

    /// Переключает количество точек в баннере процесса: `.` -> `..` -> `...` -> `.`.
    fn advance_banner_dots(&mut self) {
        if let Some(banner) = self.banner.as_mut() {
            if banner.kind == BannerKind::Progress {
                banner.dots = match banner.dots {
                    1 => 2,
                    2 => 3,
                    _ => 1,
                };
            }
        }
    }

    fn rebuild_visible(&mut self) {
        let query = self.search_query.trim().to_lowercase();
        if query.is_empty() {
            self.visible = self.tracks.clone();
            return;
        }
        self.visible = self
            .tracks
            .iter()
            .filter(|t| t.title.to_lowercase().contains(&query) || t.artist.to_lowercase().contains(&query))
            .cloned()
            .collect();
    }

    fn current_duration(&self) -> f32 {
        self.status.current_track.as_ref().map(|t| t.duration_secs as f32).unwrap_or(0.0)
    }

    fn is_current(&self, track: &Track) -> bool {
        self.status.current_track.as_ref().is_some_and(|c| c.same_as(track))
    }

    fn library_subtitle(&self) -> String {
        if self.is_scanning {
            "Сканирование папки…".into()
        } else if self.loading_tracks {
            "Загрузка треков…".into()
        } else if self.tracks.is_empty() {
            "Треки не загружены".into()
        } else if self.search_query.trim().is_empty() {
            format!("{}: треков {}", self.source.title(), self.tracks.len())
        } else {
            format!("Найдено: {} из {}", self.visible.len(), self.tracks.len())
        }
    }
}

/// Пустой растягивающийся виджет-плейсхолдер, который запоминает свои
/// логические границы в окне, чтобы встроенный WebView2 точно совпадал с ним.
struct WebSlot {
    bounds: Arc<Mutex<Option<Rectangle>>>,
    /// Канал немедленного уведомления родителя об изменении геометрии области.
    bounds_changed: tokio::sync::broadcast::Sender<()>,
    /// HWND главного окна для расчёта физических экранных координат слота.
    hwnd: Option<isize>,
    /// Канал команд активного веб-плеера для прямой отправки BOUNDS.
    sender: Option<WebCommandSender>,
    /// Последние физические границы, уже отправленные из этой отрисовки.
    last_sent_bounds: Arc<Mutex<Option<WebBounds>>>,
}

impl<Message, Theme, Renderer> iced::advanced::Widget<Message, Theme, Renderer> for WebSlot
where
    Renderer: iced::advanced::Renderer,
{
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &self,
        _tree: &mut iced::advanced::widget::Tree,
        _renderer: &Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        iced::advanced::layout::atomic(limits, Length::Fill, Length::Fill)
    }

    fn draw(
        &self,
        _tree: &iced::advanced::widget::Tree,
        _renderer: &mut Renderer,
        _theme: &Theme,
        _style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        _cursor: iced::advanced::mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let rect = layout.bounds();
        if let Ok(mut slot) = self.bounds.lock() {
            // Во время перетаскивания рамки iced перерисовывает WebSlot каждый кадр:
            // при изменении области сразу запоминаем её и будим родителя.
            if *slot != Some(rect) {
                *slot = Some(rect);
                let _ = self.bounds_changed.send(());
            }
        }
        // Дополнительно отправляем точные физические BOUNDS напрямую в stdin
        // веб-плеера — без ожидания 50-мс таймера и независимо от перемещения окна.
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        let Some(physical) = web_slot_physical_bounds(hwnd, rect) else {
            return;
        };
        let already_sent = self
            .last_sent_bounds
            .lock()
            .map(|slot| *slot == Some(physical))
            .unwrap_or(true);
        if already_sent {
            return;
        }
        if sender.send(&physical.to_command()).is_ok() {
            if let Ok(mut slot) = self.last_sent_bounds.lock() {
                *slot = Some(physical);
            }
        }
    }
}

/// Переводит логические границы WebSlot в физические экранные координаты
/// Windows: физическая позиция клиентской области окна плюс координаты слота,
/// умноженные на масштаб DPI (`GetDpiForWindow / 96`).
fn web_slot_physical_bounds(hwnd: isize, rect: Rectangle) -> Option<WebBounds> {
    let (origin_x, origin_y) = physical_client_origin(hwnd)?;
    let scale = window_dpi_scale(hwnd);
    WebBounds::new(
        origin_x + f64::from(rect.x) * scale,
        origin_y + f64::from(rect.y) * scale,
        f64::from(rect.width) * scale,
        f64::from(rect.height) * scale,
    )
}

impl Drop for App {
    fn drop(&mut self) {
        // Страховка при аварийном завершении: не оставляем процесс WebView2 в памяти.
        self.shutdown_integrations();
    }
}

/// Возвращает физические экранные координаты левого верхнего угла клиентской
/// области окна. WinAPI `ClientToScreen` уже отдаёт физические пиксели.
#[cfg(target_os = "windows")]
fn physical_client_origin(hwnd: isize) -> Option<(f64, f64)> {
    use std::ffi::c_void;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ClientToScreen(hwnd: *mut c_void, point: *mut Point) -> i32;
    }

    let mut point = Point { x: 0, y: 0 };
    // Безопасность: hwnd принадлежит живому главному окну iced,
    // а point — валидный буфер для записи координат.
    let ok = unsafe { ClientToScreen(hwnd as *mut c_void, &mut point) };
    if ok == 0 {
        return None;
    }
    Some((f64::from(point.x), f64::from(point.y)))
}

#[cfg(not(target_os = "windows"))]
fn physical_client_origin(_hwnd: isize) -> Option<(f64, f64)> {
    None
}

/// Сильно скругляет внешние углы окна через оконный регион Windows.
/// В развёрнутом состоянии регион снимается, чтобы окно занимало весь экран.
#[cfg(target_os = "windows")]
fn apply_window_rounding(hwnd: isize, maximized: bool) {
    use std::ffi::c_void;

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
        fn SetWindowRgn(hwnd: *mut c_void, region: *mut c_void, redraw: i32) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateRoundRectRgn(
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
            width: i32,
            height: i32,
        ) -> *mut c_void;
        fn DeleteObject(object: *mut c_void) -> i32;
    }

    let handle = hwnd as *mut c_void;
    unsafe {
        if maximized {
            // В развёрнутом окне углы должны быть прямыми.
            SetWindowRgn(handle, std::ptr::null_mut(), 1);
            return;
        }
        let mut rect = Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(handle, &mut rect) == 0 {
            return;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return;
        }
        let scale = window_dpi_scale(hwnd);
        let radius = ((20.0 * scale).round() as i32).clamp(2, width.min(height) / 2);
        let diameter = radius * 2;
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if region.is_null() {
            return;
        }
        // При успехе система сама владеет регионом, при ошибке освобождаем его.
        if SetWindowRgn(handle, region, 1) == 0 {
            DeleteObject(region);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_window_rounding(_hwnd: isize, _maximized: bool) {}

/// Масштаб DPI окна (`GetDpiForWindow / 96`): переводит логические пиксели
/// iced в физические пиксели Windows без расхождения при 125% / 150%.
#[cfg(target_os = "windows")]
fn window_dpi_scale(hwnd: isize) -> f64 {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
    }

    // Безопасность: hwnd принадлежит живому главному окну iced.
    let dpi = unsafe { GetDpiForWindow(hwnd as *mut c_void) };
    if dpi >= 48 {
        f64::from(dpi) / 96.0
    } else {
        1.0
    }
}

#[cfg(not(target_os = "windows"))]
fn window_dpi_scale(_hwnd: isize) -> f64 {
    1.0
}

/// Проверяет, что активное окно системы — главное окно SiB-MRS или его
/// дочернее окно-владелец (например, встроенный веб-плеер).
#[cfg(target_os = "windows")]
fn main_window_has_foreground(hwnd: isize) -> bool {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindow(hwnd: *mut c_void, command: u32) -> *mut c_void;
    }

    const GW_OWNER: u32 = 4;
    let parent = hwnd as *mut c_void;
    // Безопасность: WinAPI только читает дескрипторы окон и не разыменовывает память.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return false;
    }
    if foreground == parent {
        return true;
    }
    let owner = unsafe { GetWindow(foreground, GW_OWNER) };
    owner == parent
}

#[cfg(not(target_os = "windows"))]
fn main_window_has_foreground(_hwnd: isize) -> bool {
    false
}

/// Проверяет, свёрнуто ли главное окно в панель задач.
#[cfg(target_os = "windows")]
fn main_window_is_iconic(hwnd: isize) -> bool {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsIconic(hwnd: *mut c_void) -> i32;
    }

    // Безопасность: IsIconic только читает состояние переданного окна.
    unsafe { IsIconic(hwnd as *mut c_void) != 0 }
}

#[cfg(not(target_os = "windows"))]
fn main_window_is_iconic(_hwnd: isize) -> bool {
    false
}

/// Проверяет, развёрнуто ли главное окно.
#[cfg(target_os = "windows")]
fn main_window_is_maximized(hwnd: isize) -> bool {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsZoomed(hwnd: *mut c_void) -> i32;
    }

    // Безопасность: IsZoomed только читает состояние переданного окна.
    unsafe { IsZoomed(hwnd as *mut c_void) != 0 }
}

#[cfg(not(target_os = "windows"))]
fn main_window_is_maximized(_hwnd: isize) -> bool {
    false
}

/// Запускает нативное изменение размера окна за край или угол.
/// При `decorations: false` winit не оставляет рамки ресайза, поэтому
/// имитируем нажатие на невидимую границу так же, как это делает winit.
#[cfg(target_os = "windows")]
fn start_native_window_resize(hwnd: isize, direction: ResizeDirection) {
    use std::ffi::c_void;

    #[repr(C)]
    struct Points {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
        fn ReleaseCapture() -> i32;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    let hit_test = match direction {
        ResizeDirection::Left => 10,
        ResizeDirection::Right => 11,
        ResizeDirection::Top => 12,
        ResizeDirection::TopLeft => 13,
        ResizeDirection::TopRight => 14,
        ResizeDirection::Bottom => 15,
        ResizeDirection::BottomLeft => 16,
        ResizeDirection::BottomRight => 17,
    };
    let mut point = Point { x: 0, y: 0 };
    // Безопасность: hwnd принадлежит главному окну, GetCursorPos пишет
    // в валидную локальную переменную, PostMessageW не разыменовывает указатели.
    unsafe {
        if GetCursorPos(&mut point) == 0 {
            return;
        }
        let points = Points {
            x: point.x as i16,
            y: point.y as i16,
        };
        ReleaseCapture();
        PostMessageW(
            hwnd as *mut c_void,
            WM_NCLBUTTONDOWN,
            hit_test,
            &points as *const Points as isize,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn start_native_window_resize(_hwnd: isize, _direction: ResizeDirection) {}

/// Извлекает нативный Win32 HWND из окна iced (нужен souvlaki в Windows).
fn extract_window_handle(handle: window::raw_window_handle::WindowHandle<'_>) -> Option<isize> {
    #[cfg(target_os = "windows")]
    {
        use window::raw_window_handle::RawWindowHandle;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = handle;
        None
    }
}

fn control_button<'a>(
    p: Palette,
    icon: Element<'a, Message>,
    size: f32,
    message: Option<Message>,
    primary: bool,
    active: bool,
) -> Element<'a, Message> {
    button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(size))
    .height(Length::Fixed(if primary { 46.0 } else { 42.0 }))
    .padding(0)
    .style(move |_, status| {
        if primary {
            primary_button_style(p, status)
        } else if active {
            option_button_style(p, status, true)
        } else {
            secondary_button_style(p, status)
        }
    })
    .on_press_maybe(message)
    .into()
}

fn round_icon_button<'a>(p: Palette, icon: Element<'a, Message>, message: Message, active: bool) -> Element<'a, Message> {
    button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(36.0))
    .height(Length::Fixed(36.0))
    .padding(0)
    .style(move |_, status| icon_button_style(p, status, active))
    .on_press(message)
    .into()
}

/// Ширина невидимой зоны перетаскивания окна слева от кнопок.
const WINDOW_DRAG_HANDLE_WIDTH: f32 = 56.0;
/// Отступ кнопок окна от правого края.
const WINDOW_CONTROLS_RIGHT_PADDING: f32 = 10.0;

/// Размеры кнопок окна и ширина области справа, которую нужно освободить
/// в верхних строках контента, чтобы они не перекрывались с кнопками окна.
fn window_controls_metrics(p: Palette) -> (f32, f32, f32, f32) {
    let button_height = (22.0 * p.density).clamp(20.0, 24.0);
    let button_width = (button_height * 1.35).clamp(26.0, 34.0);
    let icon_size = (button_height * 0.5).clamp(10.0, 13.0);
    let reserved = WINDOW_CONTROLS_RIGHT_PADDING
        + WINDOW_DRAG_HANDLE_WIDTH
        + 4.0
        + button_width * 3.0
        + 4.0 * 2.0;
    (button_height, button_width, icon_size, reserved)
}

/// Компактная кнопка окна (свернуть, развернуть, закрыть).
fn title_bar_button<'a>(
    p: Palette,
    icon: Element<'a, Message>,
    message: Message,
    width: f32,
    height: f32,
) -> Element<'a, Message> {
    button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .padding(0)
    .style(move |_, status| title_bar_button_style(p, status))
    .on_press(message)
    .into()
}

/// Невидимая зона изменения размера окна с курсором нужного направления.
fn window_resize_zone<'a>(
    direction: ResizeDirection,
    cursor: mouse::Interaction,
    width: Length,
    height: Length,
    align_x: Horizontal,
    align_y: Alignment,
) -> Element<'a, Message> {
    let area = MouseArea::new(
        container(horizontal_space())
            .width(width)
            .height(height),
    )
    .on_press(Message::WindowResizeStart(direction))
    .interaction(cursor);
    container(area)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(align_x)
        .align_y(align_y)
        .into()
}

/// Создаёт обработчик вьюпорта `scrollable` для указанной области прокрутки.
fn scroll_viewport_message(area: SmoothScrollArea) -> impl Fn(scrollable::Viewport) -> Message {
    move |viewport: scrollable::Viewport| {
        let offset = viewport.absolute_offset();
        let max_scroll_y = (viewport.content_bounds().height - viewport.bounds().height).max(0.0);
        Message::SmoothScrollViewport {
            area,
            y: offset.y,
            max_scroll_y,
        }
    }
}

fn settings_button<'a>(p: Palette, active: bool, radians: f32) -> Element<'a, Message> {
    let color = if active { p.on_accent() } else { p.text };
    round_icon_button(
        p,
        icons::settings_icon(color, 18.0, radians),
        Message::OpenSettings,
        active,
    )
}

fn reload_button<'a>(p: Palette) -> Element<'a, Message> {
    round_icon_button(
        p,
        icons::refresh_icon(p.text, 18.0),
        Message::RefreshLocalLibrary,
        false,
    )
}

/// Кнопка навигации встроенного браузера (назад / вперёд / обновить).
fn browser_nav_button<'a>(
    p: Palette,
    icon: Element<'a, Message>,
    message: Option<Message>,
) -> Element<'a, Message> {
    button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(40.0))
    .height(Length::Fixed(40.0))
    .padding(0)
    .style(move |_, status| secondary_button_style(p, status))
    .on_press_maybe(message)
    .into()
}

/// Компактная круглая кнопка сворачивания адресной строки.
fn web_bar_collapse_button<'a>(p: Palette) -> Element<'a, Message> {
    let button = round_icon_button(
        p,
        icons::chevron_up_icon(p.text, 16.0),
        Message::ToggleWebBar,
        false,
    );
    // Подсказка слева остаётся поверх панели навигации и не прячется
    // под дочерним окном WebView2.
    web_bar_tooltip(
        button,
        "Свернуть адресную строку",
        tooltip::Position::Left,
        p,
    )
}

/// Компактная закладка-капсула для разворачивания панели навигации.
fn web_bar_restore_tab<'a>(p: Palette) -> Element<'a, Message> {
    let tab = button(
        container(icons::chevron_down_icon(p.text, 14.0))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(64.0))
    .height(Length::Fixed(22.0))
    .padding(0)
    .style(move |_, status| web_bar_tab_style(p, status))
    .on_press(Message::ToggleWebBar);
    // Подсказка справа располагается в полосе закладки над WebView2.
    container(web_bar_tooltip(
        tab.into(),
        "Развернуть адресную строку",
        tooltip::Position::Right,
        p,
    ))
    .width(Length::Fill)
    .align_x(Horizontal::Center)
    .into()
}

/// Всплывающая подсказка в стиле iOS для кнопок панели веб-плеера.
fn web_bar_tooltip<'a>(
    content: Element<'a, Message>,
    hint: &'static str,
    position: tooltip::Position,
    p: Palette,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(hint).size((p.font_size - 2.0).max(10.0)).color(p.text))
            .padding([6, 10])
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                text_color: Some(p.text),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        position,
    )
    .into()
}

/// Мягкая кнопка-капля закладки в верхней части области веб-плеера.
fn web_bar_tab_style(p: Palette, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered => p.hover(),
        button::Status::Pressed => p.border,
        button::Status::Disabled => p.surface,
        button::Status::Active => p.elevated(),
    };
    animated_button_style(
        p,
        status,
        background,
        p.text,
        Border {
            radius: button_shape_radius(10.0),
            ..Default::default()
        },
    )
}

/// Тёмная панель навигации встроенного браузера в стиле iOS.
fn browser_toolbar_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: p.glass_border(p.radius),
        ..Default::default()
    }
}

fn source_item<'a>(
    p: Palette,
    source: SourceKind,
    active: bool,
    highlight: f32,
    animation: bool,
) -> Element<'a, Message> {
    // Во время перетекания капли цвет иконки и текста плавно переходит
    // от обычного к акцентному, а фон рисует отдельный слой анимации.
    let color = mix(p.text, p.accent_soft(), highlight.clamp(0.0, 1.0));
    let icon = match source {
        SourceKind::Local => icons::local_icon(color, 16.0),
        SourceKind::Yandex => icons::yandex_icon(color, 18.0),
        SourceKind::Vk => icons::vk_icon(color, 16.0),
        SourceKind::Spotify => icons::spotify_icon(color, 16.0),
    };
    button(
        row![icon, text(source.title()).size(p.font_size).color(color)]
            .spacing(9)
            .align_y(Alignment::Center)
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding([10, 12])
    .style(move |_, status| {
        if animation {
            button::Style {
                background: None,
                text_color: color,
                border: Border::default(),
                shadow: Shadow::default(),
            }
        } else {
            source_button_style(p, status, active)
        }
    })
    .on_press(Message::SelectSource(source))
    .into()
}

/// Компактная кнопка-иконка источника для узкого сайдбара «Только иконки».
fn compact_source_button<'a>(
    p: Palette,
    source: SourceKind,
    active: bool,
    highlight: f32,
    animation: bool,
) -> Element<'a, Message> {
    let color = mix(p.text, p.on_accent(), highlight.clamp(0.0, 1.0));
    let icon = match source {
        SourceKind::Local => icons::local_icon(color, 18.0),
        SourceKind::Yandex => icons::yandex_icon(color, 20.0),
        SourceKind::Vk => icons::vk_icon(color, 18.0),
        SourceKind::Spotify => icons::spotify_icon(color, 18.0),
    };
    let button = button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(44.0))
    .height(Length::Fixed(44.0))
    .padding(0)
    .style(move |_, status| {
        if animation {
            button::Style {
                background: None,
                text_color: color,
                border: Border::default(),
                shadow: Shadow::default(),
            }
        } else {
            icon_button_style(p, status, active)
        }
    })
    .on_press(Message::SelectSource(source));
    tooltip(
        button,
        container(text(source.title()).size(p.small()).color(p.text))
            .padding([6, 10])
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                text_color: Some(p.text),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        tooltip::Position::Right,
    )
    .into()
}

/// Кнопка одного сегмента iOS-переключателя в настройках.
fn segmented_option<'a>(
    p: Palette,
    label: &'static str,
    active: bool,
    message: Message,
) -> Element<'a, Message> {
    button(
        text(label)
            .size(p.font_size)
            .color(if active { p.accent_soft() } else { p.text })
            .width(Length::Fill)
            .align_x(Horizontal::Center),
    )
    .width(Length::Fill)
    .padding(p.pad(11.0, 14.0))
    .style(move |_, status| option_button_style(p, status, active))
    .on_press(message)
    .into()
}

/// Компактная строка аккаунта онлайн-сервиса: название, бейдж встроенного
/// веб-плеера и кнопка сброса сохранённой сессии WebView2.
fn web_account_row<'a>(p: Palette, service: WebService) -> Element<'a, Message> {
    let fs = p.font_size;
    let reset_button = button(
        text("Сбросить сессию")
            .size((fs - 2.0).max(10.0))
            .color(p.text)
            .align_x(Horizontal::Center),
    )
    .padding([5, 10])
    .style(move |_, status| secondary_button_style(p, status))
    .on_press(Message::ResetWebSession(service));

    row![
        text(service.title()).size(fs).color(p.text),
        horizontal_space(),
        text("Встроенный веб-плеер")
            .size(p.small())
            .color(p.success()),
        reset_button,
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

/// iOS-переключатель для строк настроек.
fn settings_switch<'a>(
    p: Palette,
    enabled: bool,
    value: f32,
    message: Message,
) -> Element<'a, Message> {
    settings_switch_maybe(p, enabled, value, Some(message))
}

/// iOS-переключатель с опциональной блокировкой: при `None` он некликабелен
/// и отрисовывается приглушённым стилем. `value` — текущее положение бегунка
/// (0 — выключен, 1 — включён); во время анимации оно может слегка выходить
/// за эти пределы, создавая отскок.
fn settings_switch_maybe<'a>(
    p: Palette,
    enabled: bool,
    value: f32,
    message: Option<Message>,
) -> Element<'a, Message> {
    let knob = container(horizontal_space())
        .width(Length::Fixed(24.0))
        .height(Length::Fixed(24.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(Color::WHITE)),
            border: Border { radius: 12.0.into(), ..Default::default() },
            ..Default::default()
        });
    // Дорожка шириной 52 px с отступом 3 px и бегунком 24 px: ход 22 px.
    // При перелёте ease_out_back бегунок остаётся в пределах дорожки.
    let knob_x = (3.0 + 22.0 * value).max(0.0);
    let interactive = message.is_some();
    button(
        container(row![
            horizontal_space().width(Length::Fixed(knob_x)),
            knob,
        ])
        .width(Length::Fixed(52.0))
        .height(Length::Fixed(30.0))
        .align_y(Alignment::Center),
    )
    .width(Length::Fixed(52.0))
    .height(Length::Fixed(30.0))
    .padding(0)
    .style(move |_, status| {
        if interactive {
            switch_style(p, status, value)
        } else {
            locked_switch_style(p, enabled)
        }
    })
    .on_press_maybe(message)
    .into()
}

fn settings_section<'a>(p: Palette, title: &'a str, content: Element<'a, Message>) -> Element<'a, Message> {
    container(
        column![text(title).size(p.small()).color(p.muted), content]
            .spacing(10)
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(16)
    .style(move |_| card_style(p))
    .into()
}

/// Круглая цветная кнопка-капсула быстрого выбора акцентного цвета.
fn accent_swatch_button<'a>(
    p: Palette,
    label: &'static str,
    hex: &'static str,
    selected: bool,
) -> Element<'a, Message> {
    let color = parse_hex_or(hex, p.accent);
    let dot = container(horizontal_space())
        .width(Length::Fixed(24.0))
        .height(Length::Fixed(24.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            border: Border {
                color: Color::WHITE,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        });
    let swatch = button(
        container(dot)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(38.0))
    .height(Length::Fixed(38.0))
    .padding(0)
    .style(move |_, status| accent_swatch_style(p, status, selected))
    .on_press(Message::SelectAccent(Some(hex.to_string())));

    tooltip(
        swatch,
        container(text(format!("{label} {hex}")).size(p.small()).color(p.text))
            .padding([6, 10])
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                text_color: Some(p.text),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        tooltip::Position::Top,
    )
    .into()
}

/// Стиль кнопки-капли для выбора акцентного цвета.
fn accent_swatch_style(p: Palette, status: button::Status, selected: bool) -> button::Style {
    let background = match status {
        button::Status::Hovered => p.hover(),
        button::Status::Pressed => p.selected(),
        button::Status::Disabled => p.surface,
        button::Status::Active => {
            if selected {
                p.selected()
            } else {
                p.elevated()
            }
        }
    };
    let border = if selected {
        Border {
            color: p.text,
            width: 2.0,
            radius: button_shape_radius(19.0),
        }
    } else if matches!(status, button::Status::Hovered) {
        Border {
            color: p.border_color,
            width: 1.0,
            radius: button_shape_radius(19.0),
        }
    } else {
        Border {
            color: Color::TRANSPARENT,
            width: 1.0,
            radius: button_shape_radius(19.0),
        }
    };
    animated_button_style(p, status, background, p.text, border)
}

/// Возвращает имя темы по умолчанию: `dark`, если она есть, иначе первую доступную.
fn fallback_theme_name(themes: &BTreeMap<String, ThemeConfig>) -> String {
    if themes.contains_key("dark") {
        "dark".to_string()
    } else {
        themes
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "dark".to_string())
    }
}

/// Проверяет, относится ли событие файловой системы к `.toml`-файлу темы.
fn theme_event_is_relevant(event: &notify::Event) -> bool {
    if matches!(event.kind, notify::event::EventKind::Access(_)) {
        return false;
    }
    event.paths.iter().any(|path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"))
    })
}

/// Проверяет, относится ли событие файловой системы к `themes/custom_web.css`.
fn web_css_event_is_relevant(event: &notify::Event) -> bool {
    if matches!(event.kind, notify::event::EventKind::Access(_)) {
        return false;
    }
    event.paths.iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(CUSTOM_WEB_CSS_FILE))
    })
}

/// Открывает папку `themes/` в Проводнике Windows или системном файловом менеджере.
fn open_themes_folder() -> std::io::Result<()> {
    let dir = themes_dir();
    std::fs::create_dir_all(&dir)?;
    // Используем обычный абсолютный путь без `\\?\`-префикса, который не понимает Проводник.
    let target = if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()?.join(dir)
    };
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer").arg(&target).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(&target).spawn().map(|_| ())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(&target).spawn().map(|_| ())
    }
}

/// Открывает `themes/custom_web.css` в системном текстовом редакторе,
/// предварительно создав файл с шаблонным комментарием, если его ещё нет.
fn open_web_css_editor() -> std::io::Result<()> {
    ensure_custom_web_css(themes_dir());
    let path = custom_web_css_path(themes_dir());
    let target = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    #[cfg(target_os = "windows")]
    {
        Command::new("notepad").arg(&target).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(&target).spawn().map(|_| ())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(&target).spawn().map(|_| ())
    }
}

fn prettify_theme(name: &str) -> String {
    match name {
        "dark" => "iOS Dark".to_string(),
        "oled" => "OLED Pitch Black".to_string(),
        "light" => "iOS Light".to_string(),
        "catppuccin" => "Catppuccin Mocha".to_string(),
        "nord" => "Nord".to_string(),
        _ => {
            let mut chars = name.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

fn format_track(track: &Track, format: &str) -> String {
    let duration = if track.duration_secs > 0 { format_duration(track.duration_secs) } else { "--:--".into() };
    format
        .replace("{artist}", &track.artist)
        .replace("{title}", &track.title)
        .replace("{duration}", &duration)
}

fn empty_state<'a>(p: Palette, title: &'a str, hint: &'a str) -> Element<'a, Message> {
    container(
        column![
            icons::music_icon(p.muted, 36.0),
            text(title).size(p.font_size + 3.0).color(p.text),
            text(hint).size(p.font_size - 1.0).color(p.muted).align_x(Horizontal::Center),
        ]
        .spacing(6)
        .align_x(Horizontal::Center)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .align_x(Horizontal::Center)
    .align_y(Alignment::Center)
    .into()
}

fn notice_banner<'a>(p: Palette, banner: &StatusBanner) -> Element<'a, Message> {
    let now = Instant::now();
    let metrics = banner.animation_metrics(now);
    let font_size = (p.font_size - 1.0).max(10.0);
    let vertical_padding = metrics.vertical_padding.max(0.0);
    let content: Element<'a, Message> = match banner.kind {
        BannerKind::Progress => {
            let radius = p.control_radius();
            container(
                text(banner.animated_text())
                    .size(font_size)
                    .color(p.text)
                    .width(Length::Fill),
            )
            .width(Length::Fill)
            .padding([vertical_padding, 14.0])
            .style(move |_| container::Style {
                background: Some(Background::Color(p.surface)),
                text_color: Some(p.text),
                border: Border {
                    radius: radius.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
        }
        BannerKind::Error => {
            let background = p.error_bg();
            let text_color = p.error_text();
            // Мягкая подложка бейджа в тон тёмно-красному баннеру.
            let badge_background = mix(background, text_color, 0.16);
            let radius = p.control_radius();
            let remaining = banner.remaining_seconds(now);
            let badge = container(
                text(format!("{remaining}с"))
                    .size(p.small())
                    .color(text_color),
            )
            .width(Length::Fixed(40.0))
            .padding([3, 0])
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(badge_background)),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            });
            container(
                row![
                    badge,
                    text(banner.text.clone())
                        .size(font_size)
                        .color(text_color)
                        .width(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .width(Length::Fill)
            .padding([vertical_padding, 14.0])
            .style(move |_| container::Style {
                background: Some(Background::Color(background)),
                text_color: Some(text_color),
                border: Border {
                    radius: radius.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
        }
    };
    // Обёртка обрезает выезжающий баннер по верхней границе и применяет
    // пружинное смещение, не позволяя ему перекрывать панель навигации.
    Element::new(BannerReveal {
        content,
        offset_y: metrics.offset_y,
        reveal: metrics.reveal,
    })
}

/// Обёртка баннера, которая применяет вертикальное смещение и плавно
/// раскрывает/схлопывает его видимую высоту с обрезкой по границам области.
struct BannerReveal<'a> {
    content: Element<'a, Message>,
    offset_y: f32,
    reveal: f32,
}

impl<'a> iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for BannerReveal<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        self.content.as_widget().diff(tree);
    }

    fn operate(
        &self,
        state: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content
                .as_widget()
                .operate(state, child_layout, renderer, operation);
        }
    }

    fn on_event(
        &mut self,
        state: &mut iced::advanced::widget::Tree,
        event: iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        // Полностью свёрнутый баннер не должен перехватывать события.
        if self.reveal <= 0.0 {
            return event::Status::Ignored;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget_mut().on_event(
                state,
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            ),
            None => event::Status::Ignored,
        }
    }

    fn mouse_interaction(
        &self,
        state: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.reveal <= 0.0 {
            return mouse::Interaction::None;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget().mouse_interaction(
                state,
                child_layout,
                cursor,
                viewport,
                renderer,
            ),
            None => mouse::Interaction::None,
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        // Измеряем естественную высоту содержимого без ограничения по высоте,
        // затем оставляем видимой только долю, соответствующую фазе анимации.
        let child_limits = iced::advanced::layout::Limits::NONE.max_width(limits.max().width);
        let child = self
            .content
            .as_widget()
            .layout(tree, renderer, &child_limits);
        let width = child.size().width;
        let natural_height = child.size().height;
        let visible_height = (natural_height * self.reveal.clamp(0.0, 1.0)).max(0.0);
        iced::advanced::layout::Node::with_children(
            Size::new(width, visible_height),
            vec![child],
        )
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::advanced::mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        if bounds.height <= 0.0 {
            return;
        }
        let Some(child_layout) = layout.children().next() else {
            return;
        };

        // Полностью раскрытый баннер рисуем без отдельного слоя обрезки:
        // иначе скруглённая рамка и сглаживание у нижнего края срезаются
        // границей этого слоя и баннер выглядит обрезанным.
        let fully_visible = self.reveal >= 1.0 && self.offset_y.abs() <= f32::EPSILON;
        if fully_visible {
            self.content.as_widget().draw(
                tree,
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                viewport,
            );
            return;
        }

        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        renderer.with_layer(clipped, |renderer| {
            renderer.with_translation(iced::Vector::new(0.0, self.offset_y), |renderer| {
                self.content.as_widget().draw(
                    tree,
                    renderer,
                    theme,
                    style,
                    child_layout,
                    cursor,
                    &clipped,
                );
            });
        });
    }
}

/// Обёртка карточки палитры, плавно раскрывающая и сворачивающая её видимую
/// высоту с обрезкой и полным пробросом событий к вложенному `Canvas`.
struct PaletteReveal<'a> {
    content: Element<'a, Message>,
    reveal: f32,
}

impl<'a> iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for PaletteReveal<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        // Измеряем естественную высоту карточки без ограничения по высоте,
        // затем оставляем видимой только долю, соответствующую анимации.
        let child_limits = iced::advanced::layout::Limits::NONE.max_width(limits.max().width);
        let child = self
            .content
            .as_widget()
            .layout(tree, renderer, &child_limits);
        let width = child.size().width;
        let natural_height = child.size().height;
        let visible_height = (natural_height * self.reveal.clamp(0.0, 1.0)).max(0.0);
        iced::advanced::layout::Node::with_children(
            Size::new(width, visible_height),
            vec![child],
        )
    }

    fn operate(
        &self,
        state: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content
                .as_widget()
                .operate(state, child_layout, renderer, operation);
        }
    }

    fn on_event(
        &mut self,
        state: &mut iced::advanced::widget::Tree,
        event: iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        // Полностью свёрнутая карточка не должна перехватывать события.
        if self.reveal <= 0.0 {
            return event::Status::Ignored;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget_mut().on_event(
                state,
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            ),
            None => event::Status::Ignored,
        }
    }

    fn mouse_interaction(
        &self,
        state: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.reveal <= 0.0 {
            return mouse::Interaction::None;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget().mouse_interaction(
                state,
                child_layout,
                cursor,
                viewport,
                renderer,
            ),
            None => mouse::Interaction::None,
        }
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        if bounds.height <= 0.0 {
            return;
        }
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        renderer.with_layer(clipped, |renderer| {
            self.content.as_widget().draw(
                tree,
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                &clipped,
            );
        });
    }
}

/// Слой анимации переключения источников: рисует обычные фоновые кнопки,
/// полупрозрачный шлейф и перетекающую каплю активной подсветки, а иконки и
/// подписи рисует поверх, чтобы они оставались чёткими.
/// Слот панели управления музыкой с плавной обрезкой по высоте.
/// Содержимое всегда раскладывается в полную высоту, а видимая часть
/// плавно уменьшается или увеличивается без сжатия самих элементов.
struct PlayerSlot<'a> {
    content: Element<'a, Message>,
    visibility: f32,
    /// Прижатие содержимого к нижней границе слота (для верхней панели).
    anchor_end: bool,
}

impl<'a> PlayerSlot<'a> {
    fn new(content: Element<'a, Message>, visibility: f32, anchor_end: bool) -> Self {
        Self {
            content,
            visibility: visibility.clamp(0.0, 1.0),
            anchor_end,
        }
    }
}

impl<'a> iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for PlayerSlot<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        // Раскладываем панель в полную высоту, а слот получает только
        // видимую её часть; смещение задаёт направление выезда.
        let child = self
            .content
            .as_widget()
            .layout(tree, renderer, &limits.width(Length::Fill));
        let full = child.size();
        let height = (full.height * self.visibility).clamp(0.0, full.height);
        let offset_y = if self.anchor_end {
            height - full.height
        } else {
            0.0
        };
        let child = child.move_to(Point::new(0.0, offset_y));
        iced::advanced::layout::Node::with_children(
            Size::new(full.width, height),
            vec![child],
        )
    }

    fn operate(
        &self,
        state: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content
                .as_widget()
                .operate(state, child_layout, renderer, operation);
        }
    }

    fn on_event(
        &mut self,
        state: &mut iced::advanced::widget::Tree,
        event: iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        if self.visibility <= 0.001 || cursor.position_in(layout.bounds()).is_none() {
            return event::Status::Ignored;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget_mut().on_event(
                state,
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            ),
            None => event::Status::Ignored,
        }
    }

    fn mouse_interaction(
        &self,
        state: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.visibility <= 0.001 || cursor.position_in(layout.bounds()).is_none() {
            return mouse::Interaction::None;
        }
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget().mouse_interaction(
                state,
                child_layout,
                cursor,
                viewport,
                renderer,
            ),
            None => mouse::Interaction::None,
        }
    }

    fn overlay<'b>(
        &'b mut self,
        state: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        translation: iced::Vector,
    ) -> Option<
        iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>,
    > {
        if self.visibility <= 0.001 {
            return None;
        }
        let child_layout = layout.children().next()?;
        self.content
            .as_widget_mut()
            .overlay(state, child_layout, renderer, translation)
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        let Some(clipped_viewport) = layout.bounds().intersection(viewport) else {
            return;
        };
        if clipped_viewport.width <= 0.0 || clipped_viewport.height <= 0.0 {
            return;
        }
        self.content.as_widget().draw(
            tree,
            renderer,
            theme,
            style,
            child_layout,
            cursor,
            &clipped_viewport,
        );
    }
}

struct SourceSwitchLayer<'a> {
    content: Element<'a, Message>,
    palette: Palette,
    compact: bool,
    from_idx: usize,
    to_idx: usize,
    raw: f32,
    eased: f32,
}

impl<'a> iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for SourceSwitchLayer<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        let child = self.content.as_widget().layout(tree, renderer, limits);
        let size = child.size();
        iced::advanced::layout::Node::with_children(size, vec![child])
    }

    fn operate(
        &self,
        state: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content
                .as_widget()
                .operate(state, child_layout, renderer, operation);
        }
    }

    fn on_event(
        &mut self,
        state: &mut iced::advanced::widget::Tree,
        event: iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget_mut().on_event(
                state,
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            ),
            None => event::Status::Ignored,
        }
    }

    fn mouse_interaction(
        &self,
        state: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        match layout.children().next() {
            Some(child_layout) => self.content.as_widget().mouse_interaction(
                state,
                child_layout,
                cursor,
                viewport,
                renderer,
            ),
            None => mouse::Interaction::None,
        }
    }

    fn overlay<'b>(
        &'b mut self,
        state: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        translation: iced::Vector,
    ) -> Option<
        iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>,
    > {
        // Пробрасываем всплывающие подсказки компактных кнопок.
        let child_layout = layout.children().next()?;
        self.content
            .as_widget_mut()
            .overlay(state, child_layout, renderer, translation)
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        use iced::advanced::renderer::Quad;

        let Some(column_layout) = layout.children().next() else {
            return;
        };
        let item_bounds: Vec<Rectangle> = column_layout
            .children()
            .map(|child| child.bounds())
            .collect();
        let p = self.palette;
        let radius_hint = if self.compact { 18.0 } else { p.control_radius() };
        let base_radius = button_shape_radius(radius_hint);
        let inactive_base = if self.compact { p.elevated() } else { p.bg };

        // Сначала рисуем обычные (неактивные) фоны всех кнопок — так кнопки
        // не «мигают» при старте и финише анимации.
        for bounds in &item_bounds {
            if bounds.width <= 0.0 || bounds.height <= 0.0 {
                continue;
            }
            let button::Style {
                background,
                border,
                shadow,
                ..
            } = animated_button_style(
                p,
                button::Status::Active,
                inactive_base,
                p.text,
                Border {
                    radius: base_radius,
                    ..Default::default()
                },
            );
            if let Some(background) = background {
                renderer.fill_quad(
                    Quad {
                        bounds: *bounds,
                        border,
                        shadow,
                    },
                    background,
                );
            }
        }

        let source_rects = item_bounds.get(self.from_idx).zip(item_bounds.get(self.to_idx));
        if let Some((&from, &to)) = source_rects {
            let from_center = Point::new(
                from.x + from.width / 2.0,
                from.y + from.height / 2.0,
            );
            let to_center = Point::new(to.x + to.width / 2.0, to.y + to.height / 2.0);
            let drop_cx = from_center.x + (to_center.x - from_center.x) * self.eased;
            let drop_cy = from_center.y + (to_center.y - from_center.y) * self.eased;
            let stretch = (std::f32::consts::PI * self.raw).sin().clamp(0.0, 1.0);
            let base_w = from.width + (to.width - from.width) * self.eased;
            let base_h = from.height + (to.height - from.height) * self.eased;
            let drop_w = (base_w * (1.0 - 0.12 * stretch)).max(1.0);
            let drop_h = (base_h * (1.0 + 0.46 * stretch)).max(1.0);
            let active_base = if self.compact { p.accent } else { p.selected() };
            let active_color = if self.compact {
                p.on_accent()
            } else {
                p.accent_soft()
            };

            // Полупрозрачный шлейф тянется от исходной кнопки к капле и тает
            // к концу движения, создавая эффект перетекания воды.
            let trail_alpha = 0.26 * stretch;
            if trail_alpha > 0.004 {
                let trail_cx = (from_center.x + drop_cx) / 2.0;
                let trail_cy = (from_center.y + drop_cy) / 2.0;
                let dx = drop_cx - from_center.x;
                let dy = drop_cy - from_center.y;
                let distance = (dx * dx + dy * dy).sqrt();
                let trail_w = (drop_w * 0.32).max(1.0);
                let trail_h = (distance + drop_h * 0.45).max(1.0);
                let trail_bounds = Rectangle {
                    x: trail_cx - trail_w / 2.0,
                    y: trail_cy - trail_h / 2.0,
                    width: trail_w,
                    height: trail_h,
                };
                let trail_pill = trail_w.min(trail_h) / 2.0;
                let trail_radius = Radius {
                    top_left: trail_pill,
                    top_right: trail_pill,
                    bottom_right: trail_pill,
                    bottom_left: trail_pill,
                };
                let trail_bg = animated_button_background(p, active_base).scale_alpha(trail_alpha);
                renderer.fill_quad(
                    Quad {
                        bounds: trail_bounds,
                        border: Border {
                            radius: trail_radius,
                            ..Default::default()
                        },
                        shadow: Shadow::default(),
                    },
                    trail_bg,
                );
            }

            // Сама капля: вытягивается по вертикали в полёте, слегка
            // сплющивается у цели и принимает форму кнопки текущего вида.
            let drop_pill = drop_w.min(drop_h) / 2.0;
            let drop_radius = morph_radius(base_radius, drop_pill, smoothstep(stretch));
            let drop_style = animated_button_style(
                p,
                button::Status::Active,
                active_base,
                active_color,
                Border {
                    radius: drop_radius,
                    ..Default::default()
                },
            );
            if let Some(background) = drop_style.background {
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: drop_cx - drop_w / 2.0,
                            y: drop_cy - drop_h / 2.0,
                            width: drop_w,
                            height: drop_h,
                        },
                        border: drop_style.border,
                        shadow: drop_style.shadow,
                    },
                    background,
                );
            }
        }

        self.content.as_widget().draw(
            tree,
            renderer,
            theme,
            style,
            column_layout,
            cursor,
            viewport,
        );
    }
}

/// Геометрия сетки правильных шестиугольников с плоской верхней гранью.
#[derive(Debug, Clone, Copy)]
struct HexLayout {
    origin: Point,
    size: f32,
}

impl HexLayout {
    /// Подбирает размер соты так, чтобы кластер из 127 шестиугольников
    /// (13 рядов, ширина 20 радиусов, высота 13√3 радиусов) помещался в холст.
    fn new(bounds: Size) -> Self {
        let available_width = (bounds.width - 2.0 * HEX_GRID_PADDING).max(0.0);
        let available_height = (bounds.height - 2.0 * HEX_GRID_PADDING).max(0.0);
        let size = (available_width / 20.0)
            .min(available_height / (13.0 * SQRT_3))
            .max(1.0);
        Self {
            origin: Point::new(bounds.width / 2.0, bounds.height / 2.0),
            size,
        }
    }

    /// Центр соты в аксиальных координатах `(q, r)`.
    fn center(&self, q: i32, r: i32) -> Point {
        let qf = q as f32;
        let rf = r as f32;
        Point::new(
            self.origin.x + 1.5 * self.size * qf,
            self.origin.y + SQRT_3 * self.size * (rf + qf / 2.0),
        )
    }

    /// Ближайшая сота под точкой (в локальных координатах холста).
    fn cell_at(&self, point: Point) -> Option<(i32, i32)> {
        let mut best: Option<((i32, i32), f32)> = None;
        for q in -HEX_RING_RADIUS..=HEX_RING_RADIUS {
            for r in -HEX_RING_RADIUS..=HEX_RING_RADIUS {
                if q.abs().max(r.abs()).max((q + r).abs()) > HEX_RING_RADIUS {
                    continue;
                }
                let center = self.center(q, r);
                let dx = point.x - center.x;
                let dy = point.y - center.y;
                let dist_sq = dx * dx + dy * dy;
                if best.is_none_or(|(_, best_dist)| dist_sq < best_dist) {
                    best = Some(((q, r), dist_sq));
                }
            }
        }
        let (cell, dist_sq) = best?;
        // Шестиугольник Вороного вокруг центра соты имеет радиус, равный size.
        (dist_sq <= self.size * self.size).then_some(cell)
    }

    /// Путь правильного шестиугольника с центром в соте `(q, r)`.
    fn cell_path(&self, q: i32, r: i32, radius: f32) -> Path {
        let center = self.center(q, r);
        Path::new(|builder| {
            for index in 0..6 {
                let angle = std::f32::consts::FRAC_PI_3 * index as f32;
                let point = Point::new(
                    center.x + radius * angle.cos(),
                    center.y + radius * angle.sin(),
                );
                if index == 0 {
                    builder.move_to(point);
                } else {
                    builder.line_to(point);
                }
            }
            builder.close();
        })
    }
}

/// Цвет соты шестиугольной палитры (Apple Color Hexagon): угол вокруг центра
/// задаёт тон, а расстояние от центра (номер кольца) — насыщенность и яркость.
fn hex_cell_color(q: i32, r: i32) -> Color {
    let ring = q.abs().max(r.abs()).max((q + r).abs());
    let t = (ring as f32 / HEX_RING_RADIUS as f32).clamp(0.0, 1.0);
    let qf = q as f32;
    let rf = r as f32;
    let dx = 1.5 * qf;
    let dy = SQRT_3 * (rf + qf / 2.0);
    let angle = dy.atan2(dx).to_degrees();
    // Верх — синий (240°), слева голубой и зелёный, снизу жёлтый,
    // справа красный и пурпурный.
    let hue = (330.0 + angle).rem_euclid(360.0);
    let saturation = t.powf(0.85);
    let value = 1.0 - 0.42 * t.powf(1.5);
    hsv_to_rgb(hue, saturation, value)
}

/// Преобразование HSV (тон 0..360°, насыщенность и яркость 0..1) в `Color`.
fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> Color {
    let hue = hue.rem_euclid(360.0) / 60.0;
    let saturation = saturation.clamp(0.0, 1.0);
    let value = value.clamp(0.0, 1.0);
    let chroma = value * saturation;
    let secondary = chroma * (1.0 - ((hue % 2.0) - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, secondary, 0.0),
        1 => (secondary, chroma, 0.0),
        2 => (0.0, chroma, secondary),
        3 => (0.0, secondary, chroma),
        4 => (secondary, 0.0, chroma),
        _ => (chroma, 0.0, secondary),
    };
    let m = value - chroma;
    Color::from_rgb(
        (r + m).clamp(0.0, 1.0),
        (g + m).clamp(0.0, 1.0),
        (b + m).clamp(0.0, 1.0),
    )
}

/// Форматирует цвет в верхний регистр `#RRGGBB` для сохранения и сравнения.
fn color_to_hex(color: Color) -> String {
    let channel = |value: f32| -> u8 { (value.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!(
        "#{:02X}{:02X}{:02X}",
        channel(color.r),
        channel(color.g),
        channel(color.b)
    )
}

/// Сообщение выбора цвета соты `(q, r)`.
fn hex_cell_message(q: i32, r: i32) -> Message {
    Message::SelectAccent(Some(color_to_hex(hex_cell_color(q, r))))
}

/// Внутреннее состояние холста шестиугольной палитры (перетаскивание кисти).
#[derive(Debug, Default)]
struct HexPaletteState {
    dragging: bool,
    last_drag_cell: Option<(i32, i32)>,
}

/// Интерактивная программа `Canvas` для шестиугольной палитры цветов.
#[derive(Debug, Clone)]
struct HexPaletteProgram {
    selected_hex: Option<String>,
}

impl canvas::Program<Message> for HexPaletteProgram {
    type State = HexPaletteState;

    fn update(
        &self,
        state: &mut Self::State,
        event: CanvasEvent,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> (CanvasStatus, Option<Message>) {
        let layout = HexLayout::new(bounds.size());
        let pointer = cursor.position_in(bounds);
        match event {
            CanvasEvent::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(cell) = pointer.and_then(|position| layout.cell_at(position)) {
                    state.dragging = true;
                    state.last_drag_cell = Some(cell);
                    return (CanvasStatus::Captured, Some(hex_cell_message(cell.0, cell.1)));
                }
                (CanvasStatus::Ignored, None)
            }
            CanvasEvent::Mouse(mouse::Event::CursorMoved { .. }) => {
                if state.dragging {
                    if let Some(cell) = pointer.and_then(|position| layout.cell_at(position)) {
                        if state.last_drag_cell != Some(cell) {
                            state.last_drag_cell = Some(cell);
                            return (
                                CanvasStatus::Captured,
                                Some(hex_cell_message(cell.0, cell.1)),
                            );
                        }
                    }
                    // Удерживаем захват, пока пользователь ведёт курсор с зажатой кнопкой.
                    (CanvasStatus::Captured, None)
                } else {
                    (CanvasStatus::Ignored, None)
                }
            }
            CanvasEvent::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.dragging {
                    state.dragging = false;
                    state.last_drag_cell = None;
                    (CanvasStatus::Captured, None)
                } else {
                    (CanvasStatus::Ignored, None)
                }
            }
            CanvasEvent::Mouse(mouse::Event::CursorLeft) => {
                state.dragging = false;
                state.last_drag_cell = None;
                (CanvasStatus::Ignored, None)
            }
            _ => (CanvasStatus::Ignored, None),
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        if bounds.width <= 1.0 || bounds.height <= 1.0 {
            return vec![frame.into_geometry()];
        }
        let layout = HexLayout::new(bounds.size());
        let cell_radius = layout.size * 0.94;
        let hovered = cursor
            .position_in(bounds)
            .and_then(|position| layout.cell_at(position));
        let selected_hex = self.selected_hex.as_deref();
        let mut selected_cell: Option<(i32, i32)> = None;
        let mut hovered_cell: Option<(i32, i32)> = None;

        for q in -HEX_RING_RADIUS..=HEX_RING_RADIUS {
            for r in -HEX_RING_RADIUS..=HEX_RING_RADIUS {
                if q.abs().max(r.abs()).max((q + r).abs()) > HEX_RING_RADIUS {
                    continue;
                }
                let color = hex_cell_color(q, r);
                let path = layout.cell_path(q, r, cell_radius);
                frame.fill(&path, color);
                let cell_hex = color_to_hex(color);
                if selected_hex.is_some_and(|hex| hex.eq_ignore_ascii_case(&cell_hex)) {
                    selected_cell = Some((q, r));
                } else if hovered == Some((q, r)) {
                    hovered_cell = Some((q, r));
                }
            }
        }

        // Выбранная сота выделяется двойной контрастной обводкой, заметной
        // как на светлых, так и на тёмных оттенках палитры.
        if let Some((q, r)) = selected_cell {
            let path = layout.cell_path(q, r, cell_radius);
            frame.stroke(
                &path,
                Stroke::default()
                    .with_color(Color::from_rgba(0.0, 0.0, 0.0, 0.65))
                    .with_width(4.0),
            );
            frame.stroke(
                &path,
                Stroke::default()
                    .with_color(Color::WHITE)
                    .with_width(2.0),
            );
        }
        if let Some((q, r)) = hovered_cell {
            if Some((q, r)) != selected_cell {
                let path = layout.cell_path(q, r, cell_radius);
                frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.7))
                        .with_width(1.5),
                );
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let over_cell = cursor
            .position_in(bounds)
            .and_then(|position| HexLayout::new(bounds.size()).cell_at(position))
            .is_some();
        if over_cell {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
}

fn format_time(seconds: f32) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".into();
    }
    let total = seconds.floor() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn format_duration(duration_secs: u64) -> String {
    let (h, m, s) = (duration_secs / 3600, (duration_secs % 3600) / 60, duration_secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Человекочитаемое название источника трека по полю `provider`.
fn provider_label(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "local" => "Локально",
        "yandex" => "Яндекс Музыка",
        "vk" => "VK Музыка",
        "spotify" => "Spotify",
        _ => "Другой источник",
    }
}

/// Текущая фаза анимации градиента кнопок в диапазоне 0.0..1.0.
fn button_animation_phase() -> f32 {
    let start = BUTTON_ANIM_START.get_or_init(Instant::now);
    let period = BUTTON_GRADIENT_PERIOD.as_secs_f32().max(f32::EPSILON);
    (start.elapsed().as_secs_f32() / period).fract()
}

/// Применяет выбранную в настройках форму кнопок и значков.
fn set_button_shape(shape: &str) {
    let value = match shape.trim().to_lowercase().as_str() {
        "drop" => BUTTON_SHAPE_DROP,
        "round" => BUTTON_SHAPE_ROUND,
        _ => BUTTON_SHAPE_ROUNDED,
    };
    BUTTON_SHAPE.store(value, Ordering::Relaxed);
}

/// Радиусы углов кнопки с учётом выбранной формы: «капля» — один угол острее,
/// «скруглённая» — равномерное скругление, «круглая» — круг/капсула.
fn button_shape_radius(radius: f32) -> Radius {
    match BUTTON_SHAPE.load(Ordering::Relaxed) {
        BUTTON_SHAPE_ROUNDED => {
            let round = radius.max(0.0);
            Radius {
                top_left: round,
                top_right: round,
                bottom_right: round,
                bottom_left: round,
            }
        }
        BUTTON_SHAPE_ROUND => {
            // Большой радиус iced ограничивает половиной меньшей стороны:
            // квадратные кнопки становятся круглыми, широкие — капсулой.
            let pill = 999.0;
            Radius {
                top_left: pill,
                top_right: pill,
                bottom_right: pill,
                bottom_left: pill,
            }
        }
        _ => {
            let round = radius.max(4.0);
            let tail = (radius * 0.34).clamp(3.0, 8.0);
            Radius {
                top_left: tail,
                top_right: round,
                bottom_right: round,
                bottom_left: round,
            }
        }
    }
}

/// Анимированный градиентный фон кнопки: переливается между базовым,
/// акцентным и затемнённым оттенками; прозрачный фон остаётся прозрачным.
fn animated_button_background(p: Palette, base: Color) -> Background {
    if base.a <= 0.0 {
        return Background::Color(base);
    }
    let phase = button_animation_phase();
    let wave = (phase * std::f32::consts::TAU).sin();
    let highlight = mix(base, p.accent, 0.30 + 0.12 * wave);
    let light = mix(
        base,
        Color::WHITE,
        if p.is_light() { 0.14 } else { 0.10 + 0.05 * wave },
    );
    let deep = mix(base, Color::BLACK, 0.10 - 0.04 * wave);
    // Угол плавно покачивается вокруг диагонали сверху слева вниз направо.
    let angle = std::f32::consts::FRAC_PI_4 * 3.0 + wave * 0.35;
    Background::Gradient(Gradient::Linear(Linear {
        angle: angle.into(),
        stops: [
            Some(ColorStop { offset: 0.0, color: light }),
            Some(ColorStop { offset: 0.5, color: highlight }),
            Some(ColorStop { offset: 1.0, color: deep }),
            None,
            None,
            None,
            None,
            None,
        ],
    }))
}

/// Собирает стиль кнопки-капли с анимированным градиентом и мягким свечением.
fn animated_button_style(
    p: Palette,
    status: button::Status,
    background: Color,
    text_color: Color,
    border: Border,
) -> button::Style {
    let disabled = matches!(status, button::Status::Disabled);
    let glow_alpha = match status {
        button::Status::Hovered => 0.32,
        button::Status::Pressed => 0.20,
        button::Status::Active => 0.16,
        button::Status::Disabled => 0.0,
    };
    let shadow = if disabled || background.a <= 0.0 {
        Shadow::default()
    } else {
        Shadow {
            color: Color { a: glow_alpha, ..p.accent },
            offset: iced::Vector::new(
                0.0,
                if matches!(status, button::Status::Pressed) { 1.0 } else { 2.0 },
            ),
            blur_radius: if matches!(status, button::Status::Hovered) { 14.0 } else { 8.0 },
        }
    };
    button::Style {
        background: Some(animated_button_background(p, background)),
        text_color,
        border,
        shadow,
    }
}

fn primary_button_style(p: Palette, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Active => (p.accent, p.on_accent()),
        button::Status::Hovered => (p.accent_hover(), p.on_accent()),
        button::Status::Pressed => (p.accent_pressed(), p.on_accent()),
        button::Status::Disabled => (p.elevated(), p.muted),
    };
    animated_button_style(
        p,
        status,
        background,
        text_color,
        Border { radius: button_shape_radius(p.radius), ..Default::default() },
    )
}

fn secondary_button_style(p: Palette, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Active => (p.elevated(), p.text),
        button::Status::Hovered => (p.hover(), p.text),
        button::Status::Pressed => (p.border, p.accent_soft()),
        button::Status::Disabled => (p.surface, p.muted),
    };
    animated_button_style(
        p,
        status,
        background,
        text_color,
        Border {
            radius: button_shape_radius((p.radius * 0.875).clamp(10.0, 16.0)),
            ..Default::default()
        },
    )
}

fn icon_button_style(p: Palette, status: button::Status, active: bool) -> button::Style {
    let background = if active {
        match status {
            button::Status::Hovered => p.accent_hover(),
            button::Status::Pressed => p.accent_pressed(),
            _ => p.accent,
        }
    } else {
        match status {
            button::Status::Hovered => p.hover(),
            button::Status::Pressed => p.border,
            button::Status::Disabled => p.surface,
            button::Status::Active => p.elevated(),
        }
    };
    animated_button_style(
        p,
        status,
        background,
        p.text,
        Border { radius: button_shape_radius(18.0), ..Default::default() },
    )
}

fn title_bar_button_style(p: Palette, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered => p.hover(),
        button::Status::Pressed => p.border,
        button::Status::Disabled => Color::TRANSPARENT,
        button::Status::Active => Color::TRANSPARENT,
    };
    animated_button_style(
        p,
        status,
        background,
        p.text,
        Border { radius: 8.0.into(), ..Default::default() },
    )
}

fn option_button_style(p: Palette, status: button::Status, active: bool) -> button::Style {
    let background = match status {
        button::Status::Hovered => if active { p.selected_hover() } else { p.hover() },
        button::Status::Pressed => if active { p.selected_pressed() } else { p.border },
        button::Status::Disabled => p.surface,
        button::Status::Active => if active { p.selected() } else { p.elevated() },
    };
    animated_button_style(
        p,
        status,
        background,
        if active { p.accent_soft() } else { p.text },
        Border {
            radius: button_shape_radius(p.control_radius()),
            ..Default::default()
        },
    )
}

fn source_button_style(p: Palette, status: button::Status, active: bool) -> button::Style {
    let background = if active {
        match status {
            button::Status::Hovered => p.selected_hover(),
            button::Status::Pressed => p.selected_pressed(),
            _ => p.selected(),
        }
    } else {
        match status {
            button::Status::Hovered => p.hover(),
            button::Status::Pressed => p.border,
            _ => p.bg,
        }
    };
    animated_button_style(
        p,
        status,
        background,
        if active { p.accent_soft() } else { p.text },
        Border {
            radius: button_shape_radius(p.control_radius()),
            ..Default::default()
        },
    )
}

fn track_row_style(p: Palette, status: button::Status, current: bool) -> button::Style {
    let background = if current {
        match status {
            button::Status::Hovered => p.selected_hover(),
            button::Status::Pressed => p.selected_pressed(),
            _ => p.selected(),
        }
    } else {
        match status {
            button::Status::Hovered => p.elevated(),
            button::Status::Pressed => p.border,
            _ => Color::TRANSPARENT,
        }
    };
    animated_button_style(
        p,
        status,
        background,
        if current { p.accent_soft() } else { p.text },
        Border {
            radius: button_shape_radius(p.control_radius()),
            ..Default::default()
        },
    )
}

fn text_input_style(p: Palette, status: text_input::Status) -> text_input::Style {
    let (background, border_color, border_width) = match status {
        text_input::Status::Focused => (p.input(), p.accent, 1.0),
        text_input::Status::Hovered => (p.hover(), Color::TRANSPARENT, 0.0),
        _ => (p.input(), Color::TRANSPARENT, 0.0),
    };
    text_input::Style {
        background: Background::Color(background),
        border: Border { color: border_color, width: border_width, radius: p.radius.into() },
        icon: p.muted,
        placeholder: p.muted,
        value: p.text,
        selection: p.selected_hover(),
    }
}

/// Стиль ползунка громкости: заполненная акцентная часть и белая круглая
/// ручка ровно на её правом краю (как у ползунка перемотки).
fn volume_slider_style(p: Palette, status: slider::Status) -> slider::Style {
    let active = match status {
        slider::Status::Dragged => p.accent_soft(),
        slider::Status::Hovered => p.accent_hover(),
        slider::Status::Active => p.accent,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (Background::Color(active), Background::Color(p.border)),
            width: 6.0,
            border: Border { radius: 3.0.into(), ..Default::default() },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 7.0 },
            background: Background::Color(Color::WHITE),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

fn seek_slider_style(p: Palette, status: slider::Status) -> slider::Style {
    seek_slider_style_at(p, status, 1.0)
}

/// Стиль перемотки с плавной толщиной полосы и появлением ползунка:
/// `expand` = 0.0 — тонкая компактная линия, 1.0 — раскрытый вид.
fn seek_slider_style_at(p: Palette, status: slider::Status, expand: f32) -> slider::Style {
    let expand = if expand.is_finite() { expand.clamp(0.0, 1.0) } else { 0.0 };
    let active = match status {
        slider::Status::Dragged => p.accent_soft(),
        slider::Status::Hovered => p.accent_hover(),
        slider::Status::Active => p.accent,
    };
    let rail_width = ((2.5 + 4.5 * expand) * p.density).clamp(2.0, 8.0);
    let handle_radius = 7.0 * expand * p.density;
    slider::Style {
        rail: slider::Rail {
            backgrounds: (Background::Color(active), Background::Color(p.border)),
            width: rail_width,
            border: Border {
                radius: (rail_width * 0.5).into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: handle_radius },
            background: Background::Color(Color::WHITE),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

/// Стиль ползунка прозрачности подложки: при выключенном «Стекле» он приглушён.
fn window_opacity_slider_style(
    p: Palette,
    status: slider::Status,
    enabled: bool,
) -> slider::Style {
    if enabled {
        return seek_slider_style(p, status);
    }
    slider::Style {
        rail: slider::Rail {
            backgrounds: (Background::Color(p.border), Background::Color(p.border)),
            width: 6.0,
            border: Border { radius: 3.0.into(), ..Default::default() },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 7.0 },
            background: Background::Color(p.muted),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

/// Стиль тумблера с плавной сменой цвета дорожки по положению бегунка.
fn switch_style(p: Palette, status: button::Status, value: f32) -> button::Style {
    let off = match status {
        button::Status::Hovered => p.hover(),
        button::Status::Pressed => p.elevated(),
        _ => p.border,
    };
    let on = match status {
        button::Status::Hovered => p.accent_hover(),
        button::Status::Pressed => p.accent_pressed(),
        _ => p.accent,
    };
    let background = mix(off, on, value.clamp(0.0, 1.0));
    animated_button_style(
        p,
        status,
        background,
        p.text,
        Border { radius: button_shape_radius(15.0), ..Default::default() },
    )
}

/// Приглушённый стиль заблокированного переключателя (например, последнего источника).
fn locked_switch_style(p: Palette, enabled: bool) -> button::Style {
    let background = if enabled {
        mix(p.border, p.accent, 0.35)
    } else {
        p.border
    };
    animated_button_style(
        p,
        button::Status::Disabled,
        background,
        p.muted,
        Border { radius: button_shape_radius(15.0), ..Default::default() },
    )
}

fn sidebar_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: p.glass_border(0.0),
        ..Default::default()
    }
}

/// Фон центральной области: в обычном режиме — цвет темы, в режиме «Стекло»
/// область прозрачна, чтобы сквозь неё был виден градиент корневого контейнера.
fn library_style(p: Palette) -> container::Style {
    container::Style {
        background: if p.glass {
            None
        } else {
            Some(Background::Color(p.bg))
        },
        text_color: Some(p.text),
        ..Default::default()
    }
}

/// Прозрачная подложка нижней зоны плеера: вокруг капсул виден фон окна.
fn player_dock_style(p: Palette) -> container::Style {
    container::Style {
        background: None,
        text_color: Some(p.text),
        ..Default::default()
    }
}

/// Скруглённая капсула плеера в цветах текущей палитры с учётом «Стекла».
fn player_capsule_style(p: Palette, radius: f32) -> container::Style {
    let shadow = if p.glass {
        Shadow::default()
    } else {
        Shadow {
            color: Color { a: 0.12, ..Color::BLACK },
            offset: iced::Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        }
    };
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: p.content_border(radius),
        shadow,
    }
}

fn card_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: p.content_border(p.radius),
        ..Default::default()
    }
}

fn panel_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.bg)),
        text_color: Some(p.text),
        border: p.content_border(p.control_radius()),
        ..Default::default()
    }
}

