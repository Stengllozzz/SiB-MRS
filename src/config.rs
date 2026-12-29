//! Загрузка и сохранение пользовательской конфигурации и тем оформления.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use iced::Color;
use serde::{Deserialize, Serialize};

/// Имя папки пользовательских данных приложения.
const APP_DATA_DIR_NAME: &str = "SiB-MRS";
/// Имя основного файла конфигурации.
const CONFIG_FILE_NAME: &str = "config.toml";
/// Имя папки с пользовательскими темами.
const THEMES_DIR_NAME: &str = "themes";
/// Имя файла пользовательского CSS для встроенных веб-плееров.
pub const CUSTOM_WEB_CSS_FILE: &str = "custom_web.css";

/// Возвращает папку пользовательских данных приложения.
/// В Windows это `%APPDATA%\SiB-MRS`, на других системах — `~/.config/sib-mrs`
/// (или `$XDG_CONFIG_HOME/sib-mrs`). Если переменные окружения недоступны,
/// данные сохраняются в текущей папке.
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(dir).join(APP_DATA_DIR_NAME);
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join(APP_DATA_DIR_NAME);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(dir).join("sib-mrs");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home).join(".config").join("sib-mrs");
        }
    }
    PathBuf::from(".")
}

/// Полный путь к основному файлу конфигурации.
pub fn config_path() -> PathBuf {
    app_data_dir().join(CONFIG_FILE_NAME)
}

/// Полный путь к папке с пользовательскими темами.
pub fn themes_dir() -> PathBuf {
    app_data_dir().join(THEMES_DIR_NAME)
}

/// Переносит старый `config.toml` (и папку `themes/`) из папки рядом с exe,
/// текущей рабочей папки или рабочего стола в `%APPDATA%\SiB-MRS`, если там
/// ещё нет конфигурации. Исходные файлы не удаляются.
pub fn migrate_legacy_data() {
    let target_config = config_path();
    if target_config.exists() {
        return;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
            let profile = PathBuf::from(profile);
            candidates.push(profile.join("Desktop"));
            if let Some(one_drive) = std::env::var_os("OneDrive").filter(|value| !value.is_empty()) {
                candidates.push(PathBuf::from(one_drive).join("Desktop"));
            }
        }
    }

    let Some(source_config) = candidates
        .iter()
        .map(|dir| dir.join(CONFIG_FILE_NAME))
        .find(|path| path.is_file() && *path != target_config)
    else {
        return;
    };
    if let Some(parent) = target_config.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if fs::copy(&source_config, &target_config).is_err() {
        return;
    }

    // Копируем пользовательские темы и CSS из папки рядом со старым конфигом.
    let Some(legacy_base) = source_config.parent() else {
        return;
    };
    let legacy_themes = legacy_base.join(THEMES_DIR_NAME);
    let target_themes = themes_dir();
    if !legacy_themes.is_dir() || target_themes.exists() {
        return;
    }
    if fs::create_dir_all(&target_themes).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(&legacy_themes) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_supported = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml") || ext.eq_ignore_ascii_case("css"));
        if path.is_file() && is_supported {
            if let Some(name) = path.file_name() {
                let _ = fs::copy(&path, target_themes.join(name));
            }
        }
    }
}

/// Шаблонный комментарий для только что созданного `themes/custom_web.css`.
const CUSTOM_WEB_CSS_TEMPLATE: &str = "\
/* Пользовательские стили для встроенных веб-плееров (Яндекс Музыка, VK Музыка, Spotify).

   Этот файл подключается к веб-плееру автоматически при запуске, а после
   сохранения изменения применяются на лету — без перезагрузки страницы
   и перезапуска приложения.

   Пишите обычные CSS-правила. Примеры:

   body { background: #101014 !important; }
   [class*=\"PlayerBar\"] { border-radius: 16px !important; }
*/
";

/// Громкость локального плеера по умолчанию.
fn default_volume() -> f32 {
    0.8
}

/// Эффект окна без системного размытия (обычный непрозрачный фон).
pub const WINDOW_EFFECT_NONE: &str = "none";
/// Встроенный эффект «Стекло»: градиентная подложка и полупрозрачные панели.
pub const WINDOW_EFFECT_GLASS: &str = "glass";
/// Минимальная прозрачность подложки окна в режиме «Стекло».
pub const WINDOW_OPACITY_MIN: f32 = 0.45;
/// Максимальная прозрачность подложки окна в режиме «Стекло».
pub const WINDOW_OPACITY_MAX: f32 = 0.95;
/// Прозрачность подложки окна по умолчанию.
pub const WINDOW_OPACITY_DEFAULT: f32 = 0.78;
/// Ширина окна по умолчанию в логических пикселях.
pub const WINDOW_WIDTH_DEFAULT: f32 = 1280.0;
/// Высота окна по умолчанию в логических пикселях.
pub const WINDOW_HEIGHT_DEFAULT: f32 = 800.0;
/// Минимально допустимая сохраняемая ширина окна.
pub const WINDOW_WIDTH_MIN: f32 = 320.0;
/// Минимально допустимая сохраняемая высота окна.
pub const WINDOW_HEIGHT_MIN: f32 = 240.0;
/// Максимально допустимая сохраняемая ширина окна.
pub const WINDOW_WIDTH_MAX: f32 = 16384.0;
/// Максимально допустимая сохраняемая высота окна.
pub const WINDOW_HEIGHT_MAX: f32 = 16384.0;

/// Ширина окна по умолчанию.
fn default_window_width() -> f32 {
    WINDOW_WIDTH_DEFAULT
}

/// Высота окна по умолчанию.
fn default_window_height() -> f32 {
    WINDOW_HEIGHT_DEFAULT
}

/// Эффект окна по умолчанию (обычное непрозрачное окно).
fn default_window_effect() -> String {
    WINDOW_EFFECT_NONE.to_string()
}

/// Прозрачность подложки окна по умолчанию.
fn default_window_opacity() -> f32 {
    WINDOW_OPACITY_DEFAULT
}

/// Цвет тонких границ карточек и панелей по умолчанию.
fn default_border_color() -> String {
    "#2C2C2E".to_string()
}

/// Толщина границ карточек и панелей по умолчанию.
fn default_border_width() -> f32 {
    1.0
}

/// Базовый размер шрифта темы по умолчанию.
fn default_font_size() -> f32 {
    14.0
}

/// Режим боковой панели по умолчанию (полная панель с подписями).
fn default_sidebar_mode() -> String {
    "full".to_string()
}

/// Плотность интерфейса по умолчанию.
fn default_ui_density() -> String {
    "normal".to_string()
}

/// Форма кнопок и значков по умолчанию.
fn default_button_shape() -> String {
    "rounded".to_string()
}

/// Список источников, отображаемых в меню по умолчанию.
fn default_enabled_sources() -> Vec<String> {
    vec![
        "local".to_string(),
        "yandex".to_string(),
        "vk".to_string(),
        "spotify".to_string(),
    ]
}

/// Основные настройки приложения (`config.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Идентификатор активной темы (имя файла в `themes/` без расширения).
    pub theme: String,
    /// Пользовательский акцентный цвет (`#HEX`), перекрывающий акцент темы.
    /// `None` — используется акцентный цвет из файла активной темы.
    pub custom_accent: Option<String>,
    /// Расположение панели плеера: `"bottom"` или `"top"`.
    pub player_position: String,
    /// Показывать ли левую панель (устаревшее поле, синхронизируется с `sidebar_mode`).
    pub show_sidebar: bool,
    /// Режим боковой панели: `"full"`, `"compact"` (только иконки) или `"hidden"`.
    #[serde(default = "default_sidebar_mode")]
    pub sidebar_mode: String,
    /// Плотность интерфейса: `"compact"` (0.85x), `"normal"` (1.0x) или `"spacious"` (1.15x).
    #[serde(default = "default_ui_density")]
    pub ui_density: String,
    /// Форма кнопок и значков: `"drop"` (капля), `"rounded"` (скруглённая) или `"round"` (круглая).
    #[serde(default = "default_button_shape")]
    pub button_shape: String,
    /// Ключи источников, отображаемых в боковой панели (`local`, `yandex`, `vk`, `spotify`).
    #[serde(default = "default_enabled_sources")]
    pub enabled_sources: Vec<String>,
    /// Шаблон отображения трека, например `"{artist} - {title}"`.
    pub track_format: String,
    /// Путь к последней выбранной папке с локальной музыкой.
    pub local_music_dir: Option<String>,
    /// Последний активный источник: `"local"`, `"yandex"`, `"vk"` или `"spotify"`.
    pub last_source: String,
    /// Сворачивать окно в системный трей при закрытии крестиком.
    pub minimize_to_tray: bool,
    /// Показывать статус воспроизведения в Discord (Rich Presence).
    pub discord_rpc: bool,
    /// Подключать расширение AdGuard в встроенном веб-плеере.
    pub enable_adguard: bool,
    /// Подключать расширение VK Styles в встроенном веб-плеере VK Музыки.
    pub enable_vkstyles: bool,
    /// Свернута ли верхняя панель навигации встроенного веб-плеера.
    pub web_bar_collapsed: bool,
    /// Громкость локального плеера в диапазоне от 0.0 до 1.0.
    #[serde(default = "default_volume")]
    pub volume: f32,
    /// Эффект окна: `"none"` (обычный фон) или `"glass"` (стекло с градиентом).
    #[serde(default = "default_window_effect")]
    pub window_effect: String,
    /// Прозрачность подложки окна в режиме «Стекло» в диапазоне от 0.45 до 0.95.
    #[serde(default = "default_window_opacity")]
    pub window_opacity: f32,
    /// Ширина окна в логических пикселях (сохраняется после изменения размера).
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    /// Высота окна в логических пикселях (сохраняется после изменения размера).
    #[serde(default = "default_window_height")]
    pub window_height: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            custom_accent: None,
            player_position: "bottom".to_string(),
            show_sidebar: true,
            sidebar_mode: default_sidebar_mode(),
            ui_density: default_ui_density(),
            button_shape: default_button_shape(),
            enabled_sources: default_enabled_sources(),
            track_format: "{artist} - {title}".to_string(),
            local_music_dir: None,
            last_source: "local".to_string(),
            minimize_to_tray: true,
            discord_rpc: true,
            enable_adguard: true,
            enable_vkstyles: true,
            web_bar_collapsed: false,
            volume: default_volume(),
            window_effect: default_window_effect(),
            window_opacity: default_window_opacity(),
            window_width: default_window_width(),
            window_height: default_window_height(),
        }
    }
}

impl AppConfig {
    /// Загружает конфиг из файла; если файла нет — создаёт его со значениями по умолчанию.
    pub fn load_or_create(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(content) => toml::from_str::<AppConfig>(&content)
                .unwrap_or_default()
                .sanitized(),
            Err(_) => {
                let config = AppConfig::default();
                let _ = config.save(path);
                config
            }
        }
    }

    /// Сохраняет конфиг в TOML-файл.
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let content = toml::to_string_pretty(self)
            .map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
        fs::write(path, content)
    }

    /// Приводит значения к допустимым.
    pub fn sanitized(mut self) -> Self {
        self.theme = self.theme.trim().to_string();
        if self.theme.is_empty() {
            self.theme = "dark".to_string();
        }
        // Некорректный или пустой пользовательский акцент сбрасываем на цвет темы.
        self.custom_accent = self
            .custom_accent
            .take()
            .and_then(|value| normalize_hex_color(&value));
        self.player_position = match self.player_position.trim().to_lowercase().as_str() {
            "top" => "top".to_string(),
            _ => "bottom".to_string(),
        };
        if self.track_format.trim().is_empty() {
            self.track_format = AppConfig::default().track_format;
        }
        // Режим боковой панели: поддерживаем старый конфиг с `show_sidebar = false`.
        let normalized_mode = match self.sidebar_mode.trim().to_lowercase().as_str() {
            "compact" => "compact",
            "hidden" => "hidden",
            "full" => "full",
            _ => {
                if self.show_sidebar {
                    "full"
                } else {
                    "hidden"
                }
            }
        };
        let sidebar_mode = if normalized_mode == "full" && !self.show_sidebar {
            "hidden"
        } else {
            normalized_mode
        };
        self.sidebar_mode = sidebar_mode.to_string();
        self.show_sidebar = self.sidebar_mode != "hidden";
        // Плотность интерфейса.
        self.ui_density = match self.ui_density.trim().to_lowercase().as_str() {
            "compact" => "compact".to_string(),
            "spacious" => "spacious".to_string(),
            _ => "normal".to_string(),
        };
        // Форма кнопок и значков.
        self.button_shape = match self.button_shape.trim().to_lowercase().as_str() {
            "drop" => "drop".to_string(),
            "round" => "round".to_string(),
            _ => "rounded".to_string(),
        };
        // Нормализуем последний источник и путь к локальной папке.
        self.last_source = match self.last_source.trim().to_lowercase().as_str() {
            "yandex" => "yandex".to_string(),
            "vk" => "vk".to_string(),
            "spotify" => "spotify".to_string(),
            _ => "local".to_string(),
        };
        // Оставляем только известные источники без дублей; пустой список — все источники.
        let mut enabled_sources = Vec::new();
        for raw in &self.enabled_sources {
            let key = match raw.trim().to_lowercase().as_str() {
                "local" => "local",
                "yandex" => "yandex",
                "vk" => "vk",
                "spotify" => "spotify",
                _ => continue,
            };
            if !enabled_sources.iter().any(|item| item == key) {
                enabled_sources.push(key.to_string());
            }
        }
        if enabled_sources.is_empty() {
            enabled_sources = default_enabled_sources();
        }
        // Если последний активный источник скрыт, переключаемся на первый доступный.
        if !enabled_sources.iter().any(|key| key == &self.last_source) {
            if let Some(first) = enabled_sources.first() {
                self.last_source = first.clone();
            }
        }
        self.enabled_sources = enabled_sources;
        if let Some(dir) = &self.local_music_dir {
            let trimmed = dir.trim().to_string();
            self.local_music_dir = if trimmed.is_empty() { None } else { Some(trimmed) };
        }
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            default_volume()
        };
        // Эффект окна: поддерживаем встроенные режимы «none» и «glass»;
        // устаревшие значения «acrylic» и «mica» из старых конфигов
        // перенаправляем на встроенное «Стекло» с градиентом.
        self.window_effect = match self.window_effect.trim().to_lowercase().as_str() {
            "glass" | "acrylic" | "mica" => WINDOW_EFFECT_GLASS.to_string(),
            _ => WINDOW_EFFECT_NONE.to_string(),
        };
        // Прозрачность подложки «Стекла» ограничиваем безопасным диапазоном.
        self.window_opacity = if self.window_opacity.is_finite() {
            self.window_opacity
                .clamp(WINDOW_OPACITY_MIN, WINDOW_OPACITY_MAX)
        } else {
            WINDOW_OPACITY_DEFAULT
        };
        // Некорректный или нулевой размер окна заменяем значением по умолчанию.
        self.window_width = sanitize_window_dimension(
            self.window_width,
            WINDOW_WIDTH_DEFAULT,
            WINDOW_WIDTH_MIN,
            WINDOW_WIDTH_MAX,
        );
        self.window_height = sanitize_window_dimension(
            self.window_height,
            WINDOW_HEIGHT_DEFAULT,
            WINDOW_HEIGHT_MIN,
            WINDOW_HEIGHT_MAX,
        );
        self
    }

    /// Проверяет, включён ли источник с указанным ключом.
    pub fn source_enabled(&self, key: &str) -> bool {
        self.enabled_sources.iter().any(|item| item == key)
    }

    /// Возвращает коэффициент плотности интерфейса.
    pub fn density_scale(&self) -> f32 {
        match self.ui_density.as_str() {
            "compact" => 0.85,
            "spacious" => 1.15,
            _ => 1.0,
        }
    }
}

/// Проверяет конечность и диапазон размера окна; некорректное значение
/// заменяет значением по умолчанию и округляет до целых пикселей.
fn sanitize_window_dimension(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() && value >= min && value <= max {
        value.round()
    } else {
        default
    }
}

/// Цвета и размеры темы оформления (`themes/*.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    /// Основной фон окна (HEX).
    pub background: String,
    /// Фон панелей и карточек (HEX).
    pub surface: String,
    /// Основной цвет текста (HEX).
    pub text: String,
    /// Приглушённый цвет текста (HEX).
    pub text_muted: String,
    /// Акцентный цвет (HEX).
    pub accent: String,
    /// Цвет рамок, разделителей и неактивных поверхностей (HEX).
    pub border: String,
    /// Цвет тонких границ карточек и панелей (HEX).
    #[serde(default = "default_border_color")]
    pub border_color: String,
    /// Толщина границ карточек и панелей.
    #[serde(default = "default_border_width")]
    pub border_width: f32,
    /// Радиус скругления углов.
    pub border_radius: f32,
    /// Базовый размер шрифта.
    #[serde(default = "default_font_size")]
    pub font_size: f32,
}

impl Default for ThemeConfig {
    /// Стандартная тема iOS Dark / Apple Music.
    fn default() -> Self {
        Self {
            background: "#0B0B0D".to_string(),
            surface: "#1C1C1E".to_string(),
            text: "#FFFFFF".to_string(),
            text_muted: "#8E8E93".to_string(),
            accent: "#FA2D48".to_string(),
            border: "#2C2C2E".to_string(),
            border_color: default_border_color(),
            border_width: default_border_width(),
            border_radius: 16.0,
            font_size: default_font_size(),
        }
    }
}

impl ThemeConfig {
    /// Тема OLED Pitch Black с абсолютно чёрным фоном.
    pub fn oled() -> Self {
        Self {
            background: "#000000".to_string(),
            surface: "#121214".to_string(),
            text: "#FFFFFF".to_string(),
            text_muted: "#8E8E93".to_string(),
            accent: "#0A84FF".to_string(),
            border: "#242428".to_string(),
            border_color: "#242428".to_string(),
            border_width: 1.0,
            border_radius: 16.0,
            font_size: 14.0,
        }
    }

    /// Светлая тема iOS Light.
    pub fn light() -> Self {
        Self {
            background: "#F2F2F7".to_string(),
            surface: "#FFFFFF".to_string(),
            text: "#1C1C1E".to_string(),
            text_muted: "#6C6C70".to_string(),
            accent: "#FA2D48".to_string(),
            border: "#D1D1D6".to_string(),
            border_color: "#D1D1D6".to_string(),
            border_width: 1.0,
            border_radius: 16.0,
            font_size: 14.0,
        }
    }

    /// Тема Catppuccin Mocha с лавандовым акцентом.
    pub fn catppuccin() -> Self {
        Self {
            background: "#1E1E2E".to_string(),
            surface: "#313244".to_string(),
            text: "#CDD6F4".to_string(),
            text_muted: "#A6ADC8".to_string(),
            accent: "#CBA6F7".to_string(),
            border: "#45475A".to_string(),
            border_color: "#45475A".to_string(),
            border_width: 1.0,
            border_radius: 14.0,
            font_size: 14.0,
        }
    }

    /// Тема Nord.
    pub fn nord() -> Self {
        Self {
            background: "#2E3440".to_string(),
            surface: "#3B4252".to_string(),
            text: "#ECEFF4".to_string(),
            text_muted: "#9AA5B8".to_string(),
            accent: "#88C0D0".to_string(),
            border: "#4C566A".to_string(),
            border_color: "#4C566A".to_string(),
            border_width: 1.0,
            border_radius: 10.0,
            font_size: 14.0,
        }
    }

    /// Проверяет корректность цветов и размеров, подставляя значения по умолчанию.
    pub fn sanitized(mut self) -> Self {
        let fallback = ThemeConfig::default();
        if parse_hex(&self.background).is_none() {
            self.background = fallback.background;
        }
        if parse_hex(&self.surface).is_none() {
            self.surface = fallback.surface;
        }
        if parse_hex(&self.text).is_none() {
            self.text = fallback.text;
        }
        if parse_hex(&self.text_muted).is_none() {
            self.text_muted = fallback.text_muted;
        }
        if parse_hex(&self.accent).is_none() {
            self.accent = fallback.accent;
        }
        if parse_hex(&self.border).is_none() {
            self.border = fallback.border.clone();
        }
        if parse_hex(&self.border_color).is_none() {
            self.border_color = if parse_hex(&self.border).is_some() {
                self.border.clone()
            } else {
                fallback.border_color
            };
        }
        if !self.border_width.is_finite() {
            self.border_width = fallback.border_width;
        }
        self.border_width = self.border_width.clamp(0.0, 8.0);
        if !self.border_radius.is_finite() {
            self.border_radius = fallback.border_radius;
        }
        self.border_radius = self.border_radius.clamp(0.0, 32.0);
        if !self.font_size.is_finite() || self.font_size <= 0.0 {
            self.font_size = fallback.font_size;
        }
        self.font_size = self.font_size.clamp(9.0, 32.0);
        self
    }
}

/// Проверяет HEX-цвет и нормализует его к верхнему регистру с ведущим `#`.
pub fn normalize_hex_color(value: &str) -> Option<String> {
    let trimmed = value.trim();
    parse_hex(trimmed)?;
    let with_hash = if trimmed.starts_with('#') {
        trimmed.to_string()
    } else {
        format!("#{trimmed}")
    };
    Some(with_hash.to_ascii_uppercase())
}

/// Парсер HEX-строки (`#1E1E2E`, `#abc`, `#1E1E2ECC`) в [`iced::Color`].
pub fn parse_hex(value: &str) -> Option<Color> {
    let trimmed = value.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.is_ascii() {
        return None;
    }
    let byte = |part: &str| u8::from_str_radix(part, 16).ok();
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(Color::from_rgb8(r, g, b))
        }
        6 => Some(Color::from_rgb8(
            byte(&hex[0..2])?,
            byte(&hex[2..4])?,
            byte(&hex[4..6])?,
        )),
        8 => Some(Color::from_rgba8(
            byte(&hex[0..2])?,
            byte(&hex[2..4])?,
            byte(&hex[4..6])?,
            byte(&hex[6..8])? as f32 / 255.0,
        )),
        _ => None,
    }
}

/// Парсит HEX-цвет или возвращает запасной цвет.
pub fn parse_hex_or(value: &str, fallback: Color) -> Color {
    parse_hex(value).unwrap_or(fallback)
}

/// Создаёт папку `themes/` и пять встроенных тем, если соответствующих файлов ещё нет.
pub fn ensure_default_themes(dir: impl AsRef<Path>) {
    let dir = dir.as_ref();
    let _ = fs::create_dir_all(dir);
    let defaults = [
        ("dark", ThemeConfig::default()),
        ("oled", ThemeConfig::oled()),
        ("light", ThemeConfig::light()),
        ("catppuccin", ThemeConfig::catppuccin()),
        ("nord", ThemeConfig::nord()),
    ];
    for (name, config) in defaults {
        let path = dir.join(format!("{name}.toml"));
        if !path.exists() {
            if let Ok(content) = toml::to_string_pretty(&config) {
                let _ = fs::write(path, content);
            }
        }
    }
}

/// Полный путь к файлу пользовательского CSS веб-плееров внутри папки тем.
pub fn custom_web_css_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(CUSTOM_WEB_CSS_FILE)
}

/// Создаёт папку тем и файл `themes/custom_web.css` с шаблонным комментарием,
/// если его ещё нет. Существующий файл не перезаписывается.
pub fn ensure_custom_web_css(dir: impl AsRef<Path>) {
    let dir = dir.as_ref();
    let _ = fs::create_dir_all(dir);
    let path = custom_web_css_path(dir);
    if !path.exists() {
        let _ = fs::write(path, CUSTOM_WEB_CSS_TEMPLATE);
    }
}

/// Загружает все темы из папки `themes/` (имя файла без расширения → конфигурация).
pub fn load_themes(dir: impl AsRef<Path>) -> BTreeMap<String, ThemeConfig> {
    let dir = dir.as_ref();
    ensure_default_themes(dir);
    let mut themes = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_toml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("toml"))
                == Some(true);
            if !is_toml {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(theme) = toml::from_str::<ThemeConfig>(&content) {
                    themes.insert(stem.to_string(), theme.sanitized());
                }
            }
        }
    }
    if themes.is_empty() {
        themes.insert("dark".to_string(), ThemeConfig::default());
    }
    themes
}
