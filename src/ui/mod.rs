//! Пользовательский интерфейс музыкального плеера `SiB-MRS` на базе `iced`.
//! Оформление в стиле iOS Dark / Apple Music.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use iced::alignment::Horizontal;
use iced::event;
use iced::futures::SinkExt;
use iced::gradient::{ColorStop, Linear};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse;
use iced::widget::canvas::{
    self, Canvas, Event as CanvasEvent, Frame, Geometry, Path, Stroke, event::Status as CanvasStatus,
};
use iced::widget::{
    button, column, container, horizontal_space, image, row, scrollable, slider, text, text_input,
    tooltip, vertical_space,
};
use iced::window;
use iced::{
    Alignment, Background, Border, Color, ContentFit, Element, Gradient, Length, Point,
    Rectangle, Size, Subscription, Task,
};
use notify::{RecursiveMode, Watcher};
use souvlaki::MediaControlEvent;

use crate::audio::{spawn_audio, AudioCommand, AudioEvent, AudioHandle};
use crate::cache;
use crate::config::{
    custom_web_css_path, ensure_custom_web_css, load_themes, normalize_hex_color, parse_hex,
    parse_hex_or, AppConfig, ThemeConfig, CONFIG_PATH, CUSTOM_WEB_CSS_FILE, THEMES_DIR,
    WINDOW_EFFECT_GLASS, WINDOW_EFFECT_NONE, WINDOW_OPACITY_DEFAULT, WINDOW_OPACITY_MAX,
    WINDOW_OPACITY_MIN,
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

#[derive(Debug, Clone, Copy)]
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
    /// Светлая полупрозрачная кромка стеклянных панелей в режиме «Стекло».
    fn glass_edge_color(&self) -> Color {
        Color {
            a: if self.is_light() { 0.55 } else { 0.22 },
            ..mix(self.border_color, Color::WHITE, 0.55)
        }
    }
    /// Тонкая стеклянная обводка панелей; в обычном режиме граница отсутствует.
    fn glass_border(&self, radius: f32) -> Border {
        if self.glass {
            Border {
                color: self.glass_edge_color(),
                width: 1.0,
                radius: radius.into(),
            }
        } else {
            Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: radius.into(),
            }
        }
    }
    /// Рамка карточек и панелей: стеклянная в режиме «Стекло», обычная из темы иначе.
    fn content_border(&self, radius: f32) -> Border {
        if self.glass {
            self.glass_border(radius)
        } else {
            Border {
                color: self.border_color,
                width: self.border_width,
                radius: radius.into(),
            }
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
/// Длительность плавного раскрытия и сворачивания карточки шестиугольной палитры.
const HEX_PALETTE_ANIM_DURATION: Duration = Duration::from_millis(260);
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

#[derive(Debug, Clone)]
pub enum Message {
    ChooseFolder,
    FolderScanned(Result<Vec<Track>, String>),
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
    OpenSettings,
    CloseSettings,
    ReloadConfig,
    WindowCloseRequested(window::Id),
    MediaWindowHandle(Option<isize>),
    MediaControl(MediaControlEvent),
    ToggleMinimizeToTray,
    ToggleDiscordRpc,
    HotkeyPlayPause,
    HotkeySeek(f32),
    HotkeyFocusSearch,
    ToggleAudioCache,
    /// Включение или отключение расширения AdGuard во встроенном веб-плеере.
    ToggleAdguard,
    /// Включение или отключение расширения VK Styles во встроенном веб-плеере.
    ToggleVkStyles,
    /// Смена кадров анимации точек в баннере процесса.
    BannerDotsTick,
    /// Кадр пружинной анимации выезда или убирания баннера.
    BannerAnimTick,
    ClearAudioCache,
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
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        let audio = spawn_audio();
        let mut config = AppConfig::load_or_create(CONFIG_PATH);
        // Создаём `themes/custom_web.css` с шаблонным комментарием, если файла ещё нет.
        ensure_custom_web_css(THEMES_DIR);
        // `load_themes` также создаёт в `themes/` все пять встроенных тем, если их нет.
        let themes = load_themes(THEMES_DIR);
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
        let _ = audio.commands.send(AudioCommand::SetCacheSettings {
            enabled: config.audio_cache_enabled,
            limit_mb: config.audio_cache_limit_mb,
        });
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
            window_size: Size::new(1280.0, 800.0),
        };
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
                let watch_dir = PathBuf::from(THEMES_DIR);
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
        _window: window::Id,
    ) -> Option<Message> {
        let event::Event::Window(window_event) = event else {
            return None;
        };
        match window_event {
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
            Key::Named(Named::Space) => Some(Message::HotkeyPlayPause),
            Key::Named(Named::ArrowRight) => Some(Message::HotkeySeek(5.0)),
            Key::Named(Named::ArrowLeft) => Some(Message::HotkeySeek(-5.0)),
            _ => None,
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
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
                    self.scan_switches_to_local = true;
                    self.is_scanning = true;
                    self.show_progress("Сканирование папки");
                    let provider = LocalProvider::new(Some(folder.clone()));
                    return Task::perform(
                        async move { MusicProvider::load(&provider, &folder) },
                        Message::FolderScanned,
                    );
                }
            }
            Message::FolderScanned(result) => {
                self.is_scanning = false;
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
                        self.show_error(error);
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
                }
                self.source = source;
                self.config.last_source = source.key().into();
                self.save_config();
                self.active_playlist = None;
                self.dismiss_banner();
                if self.is_scanning {
                    // Сканирование продолжается в фоне — сохраняем индикатор процесса.
                    self.show_progress("Сканирование папки");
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
                                self.scan_switches_to_local = true;
                                self.is_scanning = true;
                                self.show_progress("Сканирование папки");
                                let provider = LocalProvider::new(Some(folder.clone()));
                                return Task::perform(
                                    async move { MusicProvider::load(&provider, &folder) },
                                    Message::FolderScanned,
                                );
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
            Message::SelectPlaylist(playlist) => return self.load_playlist_tracks(playlist),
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
                    self.dismiss_banner();
                }
            }
            Message::SelectAccent(accent) => {
                self.config.custom_accent = accent.as_deref().and_then(normalize_hex_color);
                self.accent_input = self.config.custom_accent.clone().unwrap_or_default();
                self.save_config();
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
                    self.dismiss_banner();
                } else if let Some(color) = normalize_hex_color(value) {
                    self.accent_input = color.clone();
                    self.config.custom_accent = Some(color);
                    self.save_config();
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
                self.dismiss_banner();
                // Размеры элементов изменились — пересчитываем область WebSlot.
                self.refresh_web_slot_geometry();
            }
            Message::SelectWindowEffect(effect) => {
                self.config.window_effect = match effect.trim().to_lowercase().as_str() {
                    "glass" | "acrylic" | "mica" => WINDOW_EFFECT_GLASS.to_string(),
                    _ => WINDOW_EFFECT_NONE.to_string(),
                };
                self.save_config();
                self.dismiss_banner();
            }
            Message::WindowOpacityChanged(opacity) => {
                // Ползунок прозрачности активен только при выбранном режиме «Стекло».
                if self.config.window_effect == WINDOW_EFFECT_GLASS && opacity.is_finite() {
                    self.config.window_opacity = opacity.clamp(WINDOW_OPACITY_MIN, WINDOW_OPACITY_MAX);
                    self.save_config();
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
            Message::OpenSettings => {
                // Процесс веб-плеера не завершаем: музыка из онлайн-сервиса
                // продолжает играть в фоне, а окно WebView2 временно скрывается.
                self.cancel_web_auto_reload();
                self.show_settings = true;
                if self.web_player.is_some() {
                    self.set_web_visible(false);
                }
                self.cache_size_bytes = cache::cache_size_bytes();
                self.last_cache_refresh = Instant::now();
                self.dismiss_banner();
            }
            Message::CloseSettings => {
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
            Message::ReloadConfig => {
                let mut config = AppConfig::load_or_create(CONFIG_PATH);
                let themes = load_themes(THEMES_DIR);
                self.themes = themes;
                if !self.themes.contains_key(&config.theme) {
                    config.theme = fallback_theme_name(&self.themes);
                }
                self.selected_folder = config.local_music_dir.clone().map(PathBuf::from);
                self.local_tracks.clear();
                self.local_playlists.clear();
                self.local_scanned = false;
                self.startup_local_pending = self.selected_folder.is_some();
                if self.source == SourceKind::Local {
                    self.tracks.clear();
                    self.visible.clear();
                    self.playlists.clear();
                }
                self.config = config;
                self.accent_input = self.config.custom_accent.clone().unwrap_or_default();
                // Если после перечитывания активный источник оказался выключен,
                // переключимся на первый доступный из включённых.
                let current_source_disabled = !self.config.source_enabled(self.source.key());
                let reloaded_volume = self.config.volume.clamp(0.0, 1.0);
                self.status.volume = reloaded_volume;
                self.send_command(AudioCommand::SetVolume(reloaded_volume));
                self.send_command(AudioCommand::SetCacheSettings {
                    enabled: self.config.audio_cache_enabled,
                    limit_mb: self.config.audio_cache_limit_mb,
                });
                self.cache_size_bytes = cache::cache_size_bytes();
                self.last_cache_refresh = Instant::now();
                self.system_sync_dirty = true;
                self.dismiss_banner();
                self.sync_system_status();
                if current_source_disabled {
                    if let Some(next_key) = self.config.enabled_sources.first().cloned() {
                        let task = self.update(Message::SelectSource(SourceKind::from_key(&next_key)));
                        self.refresh_web_slot_geometry();
                        return task;
                    }
                }
                // В конфиге могли измениться режим сайдбара, плотность или
                // состояние верхней панели — сразу пересчитываем область WebSlot.
                self.refresh_web_slot_geometry();
            }
            Message::WindowCloseRequested(id) => {
                // При сворачивании в трей или закрытии окна выгружаем WebView2 из памяти.
                if self.config.minimize_to_tray {
                    self.window_hidden = true;
                    self.stop_web_player();
                    return window::change_mode(id, window::Mode::Hidden);
                }
                self.shutdown_integrations();
                return window::close(id);
            }
            Message::MediaWindowHandle(hwnd) => {
                self.media_window_requested = false;
                if let Some(hwnd) = hwnd {
                    self.main_hwnd = Some(hwnd);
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
                self.config.minimize_to_tray = !self.config.minimize_to_tray;
                self.save_config();
                self.dismiss_banner();
            }
            Message::ToggleDiscordRpc => {
                self.config.discord_rpc = !self.config.discord_rpc;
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
            Message::ToggleAudioCache => {
                self.config.audio_cache_enabled = !self.config.audio_cache_enabled;
                self.save_config();
                self.dismiss_banner();
                self.send_command(AudioCommand::SetCacheSettings {
                    enabled: self.config.audio_cache_enabled,
                    limit_mb: self.config.audio_cache_limit_mb,
                });
            }
            Message::ToggleAdguard => {
                self.dismiss_banner();
                self.config.enable_adguard = !self.config.enable_adguard;
                self.save_config();
                // Если веб-плеер открыт, перезапускаем его для немедленного применения.
                self.restart_web_player_if_active();
            }
            Message::ToggleVkStyles => {
                self.dismiss_banner();
                self.config.enable_vkstyles = !self.config.enable_vkstyles;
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
            Message::ClearAudioCache => {
                match cache::clear_cache() {
                    Ok(()) => self.show_info("Кэш аудио и обложек очищен."),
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
                // Достраиваем экранные координаты WebSlot с учётом нового положения окна.
                self.sync_web_player();
            }
            Message::WindowFocusChanged(focused) => {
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
                            self.shutdown_integrations();
                            return iced::exit();
                        }
                    }
                }
                if self.show_settings && self.last_cache_refresh.elapsed() >= Duration::from_secs(1) {
                    self.cache_size_bytes = cache::cache_size_bytes();
                    self.last_cache_refresh = Instant::now();
                }
                let mut tasks: Vec<Task<Message>> = Vec::new();
                self.sync_cover(&mut tasks);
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
                            self.is_scanning = true;
                            self.scan_switches_to_local = false;
                            self.show_progress("Сканирование сохранённой папки");
                            let provider = LocalProvider::new(Some(folder.clone()));
                            tasks.push(Task::perform(
                                async move { MusicProvider::load(&provider, &folder) },
                                Message::FolderScanned,
                            ));
                        }
                    }
                }
                if !tasks.is_empty() {
                    return Task::batch(tasks);
                }
            }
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
        if let Err(error) = self.config.save(CONFIG_PATH) {
            self.show_error(format!("Не удалось сохранить config.toml: {error}"));
        }
    }

    /// Перечитывает темы из `themes/` без перезапуска плеера.
    ///
    /// Если файл активной темы ещё существует, но временно не парсится
    /// (например, редактор сохраняет его не атомарно), оставляем её прежнюю
    /// версию до следующего события сохранения. Удалённую тему заменяем
    /// ближайшей доступной (приоритет — `dark`).
    fn reload_themes(&mut self) {
        let mut themes = load_themes(THEMES_DIR);
        let active = self.config.theme.clone();
        let active_exists = PathBuf::from(THEMES_DIR)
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
    }

    fn palette(&self) -> Palette {
        let fallback = ThemeConfig::default();
        let theme = self.themes.get(&self.config.theme).unwrap_or(&fallback);
        let custom_accent = self.config.custom_accent.as_deref().and_then(parse_hex);
        let mut palette =
            Palette::from_theme(theme, custom_accent, self.config.density_scale());
        // В режиме «Стекло» подложки панелей становятся полупрозрачными: сквозь них
        // просвечивает встроенный градиент, нарисованный на корне окна.
        if self.config.window_effect == WINDOW_EFFECT_GLASS {
            let opacity = self.window_opacity();
            palette.glass = true;
            palette.bg.a = opacity;
            palette.surface.a = opacity;
        }
        palette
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
        let css = std::fs::read_to_string(custom_web_css_path(THEMES_DIR)).unwrap_or_default();
        let command = format!("CSS:{}", BASE64.encode(css.as_bytes()));
        // Ошибку доставки CSS не показываем баннером, чтобы не мешать плееру.
        let _ = self.try_web_command(&command);
    }

    pub fn view(&self) -> Element<'_, Message> {
        let p = self.palette();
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
        // На онлайн-вкладках панель локального плеера полностью скрыта, чтобы
        // не дублировать управление веб-плеера и отдать ему всю высоту окна.
        let content = if self.source.is_web() && !self.show_settings {
            column![main]
        } else {
            let player = self.view_player(p);
            if self.config.player_position == "top" {
                column![player, main]
            } else {
                column![main, player]
            }
        }
        .width(Length::Fill)
        .height(Length::Fill);
        // В обычном режиме корень заливается цветом темы, а в режиме «Стекло» —
        // плавным градиентом из цветов темы с акцентным свечением в углу.
        let root_style = if self.config.window_effect == WINDOW_EFFECT_GLASS {
            container::Style {
                background: Some(Background::Gradient(glass_gradient(p))),
                text_color: Some(p.text),
                ..Default::default()
            }
        } else {
            container::Style {
                background: Some(Background::Color(opaque(p.bg))),
                text_color: Some(p.text),
                ..Default::default()
            }
        };
        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| root_style.clone())
            .into()
    }

    fn view_sidebar(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        let source_items: Vec<Element<'_, Message>> = SourceKind::ALL
            .iter()
            .filter(|source| self.config.source_enabled(source.key()))
            .map(|&source| source_item(p, source, self.source == source))
            .collect();

        let logo = image(image::Handle::clone(&self.logo_handle))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .content_fit(ContentFit::Contain);

        let header = row![
            logo,
            text("SiB-MRS").size(fs + 9.0).color(p.text),
            horizontal_space(),
            settings_button(p, self.show_settings),
            reload_button(p),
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
            column(source_items).spacing(6).width(Length::Fill),
        ]
        .spacing(10)
        .padding(20)
        .width(Length::Fill)
        .height(Length::Fill);
        // У онлайн-сервисов плейлисты находятся внутри веб-плеера, поэтому
        // заголовок и блок «ПЛЕЙЛИСТЫ» показываем только для локальной музыки.
        if self.source == SourceKind::Local {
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
    /// включённых источников и нижние кнопки «Обновить» и «Настройки».
    fn view_sidebar_compact(&self, p: Palette) -> Element<'_, Message> {
        let logo = image(image::Handle::clone(&self.logo_handle))
            .width(Length::Fixed(28.0))
            .height(Length::Fixed(28.0))
            .content_fit(ContentFit::Contain);

        let source_items: Vec<Element<'_, Message>> = SourceKind::ALL
            .iter()
            .filter(|source| self.config.source_enabled(source.key()))
            .map(|&source| compact_source_button(p, source, self.source == source))
            .collect();

        let sidebar = column![
            logo,
            column(source_items).spacing(8).align_x(Horizontal::Center),
            vertical_space(),
            reload_button(p),
            settings_button(p, self.show_settings),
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

        container(
            scrollable(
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
            .height(Length::Fixed(180.0))
            .width(Length::Fill),
        )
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
                // При скрытом сайдбаре оставляем доступ к настройкам и перезагрузке конфигурации.
                toolbar_row = toolbar_row.push(settings_button(p, false)).push(reload_button(p));
            }

            // Верхняя панель навигации в тёмном iOS-стиле.
            container(toolbar_row)
                .width(Length::Fill)
                .padding([10, 12])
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
        let mut heading_row = row![heading].width(Length::Fill).align_y(Alignment::Center);
        if self.config.sidebar_mode == "hidden" {
            heading_row = heading_row.push(settings_button(p, false)).push(reload_button(p));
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
            scrollable(column(rows).spacing(4).width(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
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
                button,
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
        let header = column![
            text("Настройки").size(fs + 8.0).color(p.text),
            text("Оформление, аккаунты и расположение элементов плеера")
                .size(fs - 2.0)
                .color(p.muted),
        ]
        .spacing(2)
        .width(Length::Fill);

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
            text("Градиент рисует плавный фон темы с мягким свечением акцента")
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
        let minimize_knob = container(horizontal_space())
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(Color::WHITE)),
                border: Border { radius: 12.0.into(), ..Default::default() },
                ..Default::default()
            });
        let minimize_switch = button(
            container(minimize_knob)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(3)
                .align_x(if minimize_enabled { Horizontal::Right } else { Horizontal::Left })
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(52.0))
        .height(Length::Fixed(30.0))
        .padding(0)
        .style(move |_, status| switch_style(p, status, minimize_enabled))
        .on_press(Message::ToggleMinimizeToTray);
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
        let discord_knob = container(horizontal_space())
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(Color::WHITE)),
                border: Border { radius: 12.0.into(), ..Default::default() },
                ..Default::default()
            });
        let discord_switch = button(
            container(discord_knob)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(3)
                .align_x(if discord_enabled { Horizontal::Right } else { Horizontal::Left })
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(52.0))
        .height(Length::Fixed(30.0))
        .padding(0)
        .style(move |_, status| switch_style(p, status, discord_enabled))
        .on_press(Message::ToggleDiscordRpc);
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
            .push(window_effect_block)
            .push(opacity_block)
            .push(minimize_row)
            .push(discord_row);
        let appearance_section = settings_section(p, "ОФОРМЛЕНИЕ И ИНТЕРФЕЙС", appearance.into());

        let audio_cache_enabled = self.config.audio_cache_enabled;
        let cache_knob = container(horizontal_space())
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(Color::WHITE)),
                border: Border { radius: 12.0.into(), ..Default::default() },
                ..Default::default()
            });
        let cache_switch = button(
            container(cache_knob)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(3)
                .align_x(if audio_cache_enabled { Horizontal::Right } else { Horizontal::Left })
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(52.0))
        .height(Length::Fixed(30.0))
        .padding(0)
        .style(move |_, status| switch_style(p, status, audio_cache_enabled))
        .on_press(Message::ToggleAudioCache);
        let cache_row = row![
            column![
                text("Кэшировать прослушанные треки на диск").size(fs).color(p.text),
                text(format!(
                    "Лимит {} МБ · старые файлы удаляются автоматически",
                    self.config.audio_cache_limit_mb
                ))
                .size(fs - 2.0)
                .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            cache_switch,
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let cache_size_text = text(format!(
            "Занято в кэше: {:.1} МБ",
            self.cache_size_bytes as f64 / 1_048_576.0
        ))
        .size(fs - 1.0)
        .color(p.muted);
        let clear_cache_button = button(
            text("Очистить кэш")
                .size(fs - 1.0)
                .color(p.text)
                .align_x(Horizontal::Center),
        )
        .padding([9, 16])
        .style(move |_, status| secondary_button_style(p, status))
        .on_press(Message::ClearAudioCache);
        let cache_content = column![
            cache_row,
            row![cache_size_text, horizontal_space(), clear_cache_button]
                .spacing(12)
                .align_y(Alignment::Center)
                .width(Length::Fill),
        ]
        .spacing(12)
        .width(Length::Fill);
        let cache_section = settings_section(p, "КЭШ И ПАМЯТЬ", cache_content.into());

        let adguard_row = row![
            column![
                text("AdGuard (блокировка рекламы в веб-плеерах)").size(fs).color(p.text),
                text("Скрывает рекламные вставки во встроенных онлайн-плеерах")
                    .size(fs - 2.0)
                    .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            settings_switch(p, self.config.enable_adguard, Message::ToggleAdguard),
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        let vkstyles_row = row![
            column![
                text("VK Styles (темы и оформление для VK Музыки)").size(fs).color(p.text),
                text("Подключает пользовательские темы в веб-плеере VK Музыки")
                    .size(fs - 2.0)
                    .color(p.muted),
            ]
            .spacing(2)
            .width(Length::Fill),
            settings_switch(p, self.config.enable_vkstyles, Message::ToggleVkStyles),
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
            let switch: Element<'_, Message> = if last_enabled {
                settings_switch_maybe(p, true, None)
            } else {
                settings_switch(p, enabled, Message::ToggleSource(source))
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

        container(
            scrollable(
                container(body)
                    .width(Length::Fill)
                    .align_x(Horizontal::Center)
                    .padding([24, 32]),
            )
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| library_style(p))
        .into()
    }

    fn view_player(&self, p: Palette) -> Element<'_, Message> {
        let fs = p.font_size;
        let current = self.status.current_track.as_ref();
        let has_current = current.is_some();
        let has_tracks = !self.tracks.is_empty();
        let title = current.map(|t| t.title.clone()).unwrap_or_else(|| "Ничего не играет".into());
        let subtitle = current.map(|t| t.artist.clone()).unwrap_or_else(|| "Выберите трек из библиотеки".into());

        let artwork = if let Some(handle) = &self.cover_handle {
            container(
                image(image::Handle::clone(handle))
                    .width(Length::Fixed(44.0))
                    .height(Length::Fixed(44.0))
                    .content_fit(ContentFit::Cover),
            )
            .width(Length::Fixed(44.0))
            .height(Length::Fixed(44.0))
            .clip(true)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                border: Border { radius: 8.0.into(), ..Default::default() },
                ..Default::default()
            })
        } else {
            container(icons::music_icon(
                if has_current { p.accent_soft() } else { p.muted },
                20.0,
            ))
            .width(Length::Fixed(44.0))
            .height(Length::Fixed(44.0))
            .align_x(Horizontal::Center)
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                border: Border { radius: 8.0.into(), ..Default::default() },
                ..Default::default()
            })
        };

        let track_info = row![
            artwork,
            column![
                text("СЕЙЧАС ИГРАЕТ").size((fs - 4.0).max(9.0)).color(p.accent),
                text(title).size(fs + 3.0).color(if has_current { p.text } else { p.muted }),
                text(subtitle).size(fs - 1.0).color(p.muted),
            ]
            .spacing(3)
            .width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::FillPortion(4));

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

        let controls = container(
            row![
                shuffle_button,
                prev_button,
                play_button,
                next_button,
                repeat_button
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(3))
        .align_x(Horizontal::Center);

        let volume_slider = slider(0.0..=1.0, self.status.volume, Message::VolumeChanged)
            .step(0.01_f32)
            .width(Length::Fixed(150.0))
            .height(22.0)
            .style(move |_, status| volume_slider_style(p, status));
        let volume_percent = format!("{}%", (self.status.volume * 100.0).round() as u32);
        let volume = container(
            row![
                icons::volume_icon(p.muted, 18.0),
                volume_slider,
                text(volume_percent)
                    .size(fs - 2.0)
                    .color(p.text)
                    .width(Length::Fixed(48.0))
                    .align_x(Horizontal::Right),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .width(Length::FillPortion(3))
        .align_x(Horizontal::Right);

        let top_row = row![track_info, controls, volume]
            .spacing(18)
            .align_y(Alignment::Center)
            .width(Length::Fill);

        let duration_secs = current.map(|t| t.duration_secs).unwrap_or(0);
        let duration = duration_secs as f32;
        let max_position = if duration > 0.0 { duration } else { 1.0 };
        let position = self.seek_preview.unwrap_or(self.status.position).clamp(0.0, max_position);
        let duration_label = if duration_secs > 0 { format_duration(duration_secs) } else { "--:--".into() };

        let seek_slider = slider(0.0..=max_position, position, Message::SeekChanged)
            .step(0.1_f32)
            .on_release(Message::SeekReleased)
            .height(18.0)
            .width(Length::Fill)
            .style(move |_, status| seek_slider_style(p, status));

        let seek_row = row![
            text(format_time(position)).size(fs - 2.0).color(p.muted).width(Length::Fixed(56.0)),
            seek_slider,
            text(duration_label)
                .size(fs - 2.0)
                .color(p.muted)
                .width(Length::Fixed(56.0))
                .align_x(Horizontal::Right),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);

        // Фиксированная высота панели и компактные вертикальные отступы гарантируют,
        // что нижняя строка с ползунком перемотки и таймерами не срежется у края окна.
        container(
            column![top_row, seek_row]
                .spacing(8)
                .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(88.0))
        .padding([4, 24])
        .align_y(Alignment::Center)
        .style(move |_| player_bar_style(p))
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
        // Гарантированно фиксируем громкость и остальные настройки перед закрытием.
        let _ = self.config.save(CONFIG_PATH);
        // Закрываем веб-плеер, чтобы WebView2 не оставался в памяти после выхода.
        self.stop_web_player();
        self.discord.shutdown();
        self.media.detach();
    }

    /// Показывает и разворачивает главное окно при выборе трея.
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

    /// Определяет, должен ли встроенный WebView2 быть видимым в данный момент.
    fn web_should_be_visible(&self) -> bool {
        if !self.source.is_web()
            || self.show_settings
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
        let hide_at = match self.banner.as_ref() {
            Some(banner) if banner.kind == BannerKind::Progress && banner.finish_at.is_none() => {
                banner.shown_at + PROGRESS_MIN_DISPLAY
            }
            _ => return,
        };
        let now = Instant::now();
        if now >= hide_at {
            if let Some(banner) = self.banner.as_mut() {
                banner.finish_at = Some(hide_at);
                banner.begin_exit(now);
            }
        } else if let Some(banner) = self.banner.as_mut() {
            banner.finish_at = Some(hide_at);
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

fn settings_button<'a>(p: Palette, active: bool) -> Element<'a, Message> {
    let color = if active { p.on_accent() } else { p.text };
    round_icon_button(p, icons::settings_icon(color, 18.0), Message::OpenSettings, active)
}

fn reload_button<'a>(p: Palette) -> Element<'a, Message> {
    round_icon_button(p, icons::refresh_icon(p.text, 18.0), Message::ReloadConfig, false)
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
                    color: p.border,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            }),
        position,
    )
    .into()
}

/// Мягкая капсула-закладка в верхней части области веб-плеера.
fn web_bar_tab_style(p: Palette, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered => p.hover(),
        button::Status::Pressed => p.border,
        button::Status::Disabled => p.surface,
        button::Status::Active => p.elevated(),
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: p.text,
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: Default::default(),
    }
}

/// Тёмная панель навигации встроенного браузера в стиле iOS.
fn browser_toolbar_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: if p.glass {
            p.glass_border(p.radius)
        } else {
            Border {
                color: p.border_color,
                width: p.border_width.max(1.0),
                radius: p.radius.into(),
            }
        },
        ..Default::default()
    }
}

fn source_item<'a>(p: Palette, source: SourceKind, active: bool) -> Element<'a, Message> {
    let color = if active { p.accent_soft() } else { p.text };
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
    .style(move |_, status| source_button_style(p, status, active))
    .on_press(Message::SelectSource(source))
    .into()
}

/// Компактная кнопка-иконка источника для узкого сайдбара «Только иконки».
fn compact_source_button<'a>(p: Palette, source: SourceKind, active: bool) -> Element<'a, Message> {
    let color = if active { p.on_accent() } else { p.text };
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
    .style(move |_, status| icon_button_style(p, status, active))
    .on_press(Message::SelectSource(source));
    tooltip(
        button,
        container(text(source.title()).size(p.small()).color(p.text))
            .padding([6, 10])
            .style(move |_| container::Style {
                background: Some(Background::Color(p.elevated())),
                text_color: Some(p.text),
                border: Border {
                    color: p.border_color,
                    width: 1.0,
                    radius: 8.0.into(),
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
fn settings_switch<'a>(p: Palette, enabled: bool, message: Message) -> Element<'a, Message> {
    settings_switch_maybe(p, enabled, Some(message))
}

/// iOS-переключатель с опциональной блокировкой: при `None` он некликабелен
/// и отрисовывается приглушённым стилем.
fn settings_switch_maybe<'a>(
    p: Palette,
    enabled: bool,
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
    let interactive = message.is_some();
    button(
        container(knob)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(3)
            .align_x(if enabled { Horizontal::Right } else { Horizontal::Left })
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(52.0))
    .height(Length::Fixed(30.0))
    .padding(0)
    .style(move |_, status| {
        if interactive {
            switch_style(p, status, enabled)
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
                    color: p.border_color,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            }),
        tooltip::Position::Top,
    )
    .into()
}

/// Стиль круглой кнопки-капсулы акцентного цвета.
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
            radius: 19.0.into(),
        }
    } else if matches!(status, button::Status::Hovered) {
        Border {
            color: p.border_color,
            width: 1.0,
            radius: 19.0.into(),
        }
    } else {
        Border {
            color: Color::TRANSPARENT,
            width: 1.0,
            radius: 19.0.into(),
        }
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: p.text,
        border,
        shadow: Default::default(),
    }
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
    let dir = PathBuf::from(THEMES_DIR);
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
    ensure_custom_web_css(THEMES_DIR);
    let path = custom_web_css_path(THEMES_DIR);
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
            let border_color = mix(p.accent, p.surface, 0.45);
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
                    color: border_color,
                    width: 1.0,
                    radius: radius.into(),
                },
                ..Default::default()
            })
            .into()
        }
        BannerKind::Error => {
            let background = p.error_bg();
            let text_color = p.error_text();
            let error_accent = Color::from_rgb(0.85, 0.25, 0.3);
            // Мягкая рамка и подложка бейджа в тон тёмно-красному баннеру.
            let badge_background = mix(background, text_color, 0.16);
            let badge_border = mix(background, text_color, 0.34);
            let outer_border = mix(background, error_accent, 0.5);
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
                    color: badge_border,
                    width: 1.0,
                    radius: 8.0.into(),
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
                    color: outer_border,
                    width: 1.0,
                    radius: radius.into(),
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
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        let Some(child_layout) = layout.children().next() else {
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

fn primary_button_style(p: Palette, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Active => (p.accent, p.on_accent()),
        button::Status::Hovered => (p.accent_hover(), p.on_accent()),
        button::Status::Pressed => (p.accent_pressed(), p.on_accent()),
        button::Status::Disabled => (p.elevated(), p.muted),
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color,
        border: Border { radius: p.radius.into(), ..Default::default() },
        shadow: Default::default(),
    }
}

fn secondary_button_style(p: Palette, status: button::Status) -> button::Style {
    let (background, text_color) = match status {
        button::Status::Active => (p.elevated(), p.text),
        button::Status::Hovered => (p.hover(), p.text),
        button::Status::Pressed => (p.border, p.accent_soft()),
        button::Status::Disabled => (p.surface, p.muted),
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color,
        border: Border { radius: (p.radius * 0.875).clamp(10.0, 16.0).into(), ..Default::default() },
        shadow: Default::default(),
    }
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
    button::Style {
        background: Some(Background::Color(background)),
        text_color: p.text,
        border: Border { radius: 18.0.into(), ..Default::default() },
        shadow: Default::default(),
    }
}

fn option_button_style(p: Palette, status: button::Status, active: bool) -> button::Style {
    let background = match status {
        button::Status::Hovered => if active { p.selected_hover() } else { p.hover() },
        button::Status::Pressed => if active { p.selected_pressed() } else { p.border },
        button::Status::Disabled => p.surface,
        button::Status::Active => if active { p.selected() } else { p.elevated() },
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: if active { p.accent_soft() } else { p.text },
        border: Border { radius: p.control_radius().into(), ..Default::default() },
        shadow: Default::default(),
    }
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
    button::Style {
        background: Some(Background::Color(background)),
        text_color: if active { p.accent_soft() } else { p.text },
        border: Border { radius: p.control_radius().into(), ..Default::default() },
        shadow: Default::default(),
    }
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
    button::Style {
        background: Some(Background::Color(background)),
        text_color: if current { p.accent_soft() } else { p.text },
        border: Border { radius: p.control_radius().into(), ..Default::default() },
        shadow: Default::default(),
    }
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

fn switch_style(p: Palette, status: button::Status, enabled: bool) -> button::Style {
    let background = if enabled {
        match status {
            button::Status::Hovered => p.accent_hover(),
            button::Status::Pressed => p.accent_pressed(),
            _ => p.accent,
        }
    } else {
        match status {
            button::Status::Hovered => p.hover(),
            button::Status::Pressed => p.elevated(),
            _ => p.border,
        }
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: p.text,
        border: Border { radius: 15.0.into(), ..Default::default() },
        shadow: Default::default(),
    }
}

/// Приглушённый стиль заблокированного переключателя (например, последнего источника).
fn locked_switch_style(p: Palette, enabled: bool) -> button::Style {
    let background = if enabled {
        mix(p.border, p.accent, 0.35)
    } else {
        p.border
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: p.muted,
        border: Border { radius: 15.0.into(), ..Default::default() },
        shadow: Default::default(),
    }
}

/// Плавный «глубокий» градиент для режима «Стекло»: цвета активной темы и
/// мягкое свечение акцентного цвета в верхнем левом углу (в духе Apple Music).
fn glass_gradient(p: Palette) -> Gradient {
    let bg = opaque(p.bg);
    let surface = opaque(p.surface);
    let accent = opaque(p.accent);
    // Свечение от акцента в одном углу и плавный переход к глубокому тону темы.
    let glow = mix(bg, accent, if p.is_light() { 0.30 } else { 0.34 });
    let middle = mix(bg, surface, if p.is_light() { 0.85 } else { 0.70 });
    let deep = if p.is_light() {
        mix(surface, accent, 0.08)
    } else {
        mix(bg, Color::BLACK, 0.38)
    };
    Gradient::Linear(Linear {
        // Диагональный угол: градиент идёт от верхнего левого угла к нижнему правому.
        angle: 0.7_f32.into(),
        stops: [
            Some(ColorStop { offset: 0.0, color: glow }),
            Some(ColorStop { offset: 0.42, color: middle }),
            Some(ColorStop { offset: 1.0, color: deep }),
            None,
            None,
            None,
            None,
            None,
        ],
    })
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

fn player_bar_style(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.surface)),
        text_color: Some(p.text),
        border: p.glass_border(0.0),
        ..Default::default()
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

