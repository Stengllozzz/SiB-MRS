//! Надёжные векторные SVG-иконки в стиле iOS.
//!
//! Иконки хранятся в памяти как чистый SVG и рендерятся штатным виджетом
//! `iced::widget::svg`, поэтому не пропадают при наведении и перерисовке.

use iced::widget::svg::{self, Handle, Svg};
use iced::{Color, Element, Length};

/// Предыдущий трек.
const PREV: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none">
  <path d="M5.5 5.5v13" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M18.5 6.2v11.6a1.1 1.1 0 0 1-1.7.9l-9.6-5.8a1.1 1.1 0 0 1 0-1.9l9.6-5.8a1.1 1.1 0 0 1 1.7.9Z" fill="#FFFFFF"/>
</svg>"##;

/// Воспроизведение.
const PLAY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none">
  <path d="M8 5.14v13.72a1 1 0 0 0 1.52.85l11.02-6.86a1 1 0 0 0 0-1.7L9.52 4.29A1 1 0 0 0 8 5.14Z" fill="#FFFFFF"/>
</svg>"##;

/// Пауза.
const PAUSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none">
  <rect x="6" y="5" width="4" height="14" rx="2" fill="#FFFFFF"/>
  <rect x="14" y="5" width="4" height="14" rx="2" fill="#FFFFFF"/>
</svg>"##;

/// Случайный порядок (перемешивание).
const SHUFFLE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M2 18h1.4c1.3 0 2.5-.6 3.3-1.7l6.1-8.6c.7-1.1 2-1.7 3.3-1.7H22"/>
  <path d="m18 2 4 4-4 4"/>
  <path d="M2 6h1.9c1.5 0 2.9.9 3.6 2.2"/>
  <path d="M22 18h-5.9c-1.3 0-2.6-.7-3.3-1.8l-.5-.8"/>
  <path d="m18 14 4 4-4 4"/>
</svg>"##;

/// Повтор выключен (две зацикленные стрелки по кругу).
const REPEAT_OFF: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="m17 2 4 4-4 4"/>
  <path d="M3 11v-1a4 4 0 0 1 4-4h14"/>
  <path d="m7 22-4-4 4-4"/>
  <path d="M21 13v1a4 4 0 0 1-4 4H3"/>
</svg>"##;

/// Повтор всего списка (две зацикленные стрелки по кругу).
const REPEAT_ALL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="m17 2 4 4-4 4"/>
  <path d="M3 11v-1a4 4 0 0 1 4-4h14"/>
  <path d="m7 22-4-4 4-4"/>
  <path d="M21 13v1a4 4 0 0 1-4 4H3"/>
</svg>"##;

/// Повтор текущего трека (стрелки по кругу с цифрой 1 в центре).
const REPEAT_ONE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="m17 2 4 4-4 4"/>
  <path d="M3 11v-1a4 4 0 0 1 4-4h14"/>
  <path d="m7 22-4-4 4-4"/>
  <path d="M21 13v1a4 4 0 0 1-4 4H3"/>
  <path d="M11.5 10.6 12.7 9.6v4.8" stroke-width="1.8"/>
</svg>"##;

/// Следующий трек.
const NEXT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none">
  <path d="M18.5 5.5v13" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M5.5 6.2v11.6a1.1 1.1 0 0 0 1.7.9l9.6-5.8a1.1 1.1 0 0 0 0-1.9L7.2 5.3a1.1 1.1 0 0 0-1.7.9Z" fill="#FFFFFF"/>
</svg>"##;

/// Круговая стрелка перезагрузки в стиле Safari.
const REFRESH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/>
  <path d="M21 3v5h-5"/>
</svg>"##;

/// Крестик отмены сканирования и закрытия окна.
const CLOSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M6 6l12 12"/>
  <path d="M18 6 6 18"/>
</svg>"##;

/// Свернуть окно: горизонтальная черта.
const MINIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M6 12h12"/>
</svg>"##;

/// Развернуть окно: квадрат.
const MAXIMIZE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
  <rect x="5.5" y="5.5" width="13" height="13" rx="1.8"/>
</svg>"##;

/// Восстановить размер окна: два наложенных квадрата.
const RESTORE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
  <rect x="8" y="8" width="12" height="12" rx="1.8"/>
  <path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>
</svg>"##;

/// Стрелка «Назад» для панели навигации встроенного браузера.
const ARROW_BACK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
  <path d="M19 12H5"/>
  <path d="m12 19-7-7 7-7"/>
</svg>"##;

/// Стрелка «Вперёд» для панели навигации встроенного браузера.
const ARROW_FORWARD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
  <path d="M5 12h14"/>
  <path d="m12 5 7 7-7 7"/>
</svg>"##;

/// Шеврон вверх для сворачивания верхней панели веб-плеера.
const CHEVRON_UP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round">
  <path d="m6 15 6-6 6 6"/>
</svg>"##;

/// Шеврон вниз для разворачивания верхней панели веб-плеера.
const CHEVRON_DOWN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round">
  <path d="m6 9 6 6 6-6"/>
</svg>"##;

/// Шестерёнка настроек iOS.
const SETTINGS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/>
  <circle cx="12" cy="12" r="3"/>
</svg>"##;

/// Динамик громкости.
const VOLUME: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
  <path d="M11 5 6.5 8.5H3.5A1.5 1.5 0 0 0 2 10v4a1.5 1.5 0 0 0 1.5 1.5h3L11 19V5Z"/>
  <path d="M15.4 8.6a4.8 4.8 0 0 1 0 6.8"/>
  <path d="M18.7 5.3a9.5 9.5 0 0 1 0 13.4"/>
</svg>"##;

/// Лупа поиска.
const SEARCH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
  <circle cx="11" cy="11" r="7"/>
  <path d="m20 20-3.6-3.6"/>
</svg>"##;

/// Папка с музыкой.
const FOLDER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M3 7.5A2.5 2.5 0 0 1 5.5 5h3.1a2 2 0 0 1 1.6.8l.9 1.2h7.4A2.5 2.5 0 0 1 21 9.5v7A2.5 2.5 0 0 1 18.5 19h-13A2.5 2.5 0 0 1 3 16.5v-9Z"/>
  <path d="M9 14.5v-3l3-1.2v3.2"/>
  <circle cx="7.6" cy="14.6" r="1.4"/>
  <circle cx="10.6" cy="13.6" r="1.4"/>
</svg>"##;

/// Нота — иконка музыкальной ноты в панели плеера.
const MUSIC: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
  <path d="M9 18V6.5l10-2v10.2"/>
  <circle cx="6.5" cy="18" r="2.5"/>
  <circle cx="16.5" cy="16.7" r="2.5"/>
</svg>"##;

/// Локальный источник: папка с выглядывающей из верхнего края нотой.
const LOCAL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
  <path d="M3.5 10.2V7.3A2.3 2.3 0 0 1 5.8 5h2.7a2.3 2.3 0 0 1 1.8.9l.9 1.2h7.1a2.3 2.3 0 0 1 2.2 2.3v7.4a2.3 2.3 0 0 1-2.3 2.3H5.8a2.3 2.3 0 0 1-2.3-2.3v-6.6Z"/>
  <path d="M12.4 13.1V5.5l3.7-1.1v7.4"/>
  <circle cx="10.9" cy="13.1" r="1.5"/>
  <circle cx="14.6" cy="12" r="1.5"/>
</svg>"##;

/// Яндекс Музыка: официальный 10-лучевой асимметричный знак сервиса.
/// Только чистая заливка без обводки, чтобы лучи оставались чёткими в размере 18×18.
const YANDEX: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor">
  <path d="M13.53 1.5l1.14 6.53 5.56-3.72-3.44 5.73 5.71 2.24-6.48 1.37 2.27 6.26-4.76-4.7-4.43 6.29 1.07-6.66-6.67 1.31 5.65-3.78L1.5 8.63l6.65.17L5.72 2.5l5.05 4.53L13.53 1.5z"/>
</svg>"##;

/// VK Музыка: круг с пятью вертикальными капсулами эквалайзера.
const VK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor">
  <circle cx="12" cy="12" r="10" fill="none" stroke="currentColor" stroke-width="1.6"/>
  <rect x="5.6" y="10.2" width="1.8" height="3.6" rx="0.9"/>
  <rect x="8.3" y="8.8" width="1.8" height="6.4" rx="0.9"/>
  <rect x="11.1" y="7.2" width="1.8" height="9.6" rx="0.9"/>
  <rect x="13.9" y="5.8" width="1.8" height="12.4" rx="0.9"/>
  <rect x="16.6" y="8" width="1.8" height="8" rx="0.9"/>
</svg>"##;

/// Фирменная иконка Spotify: круг с тремя изогнутыми дугами звуковых волн.
const SPOTIFY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round">
  <circle cx="12" cy="12" r="9.2"/>
  <path d="M7.1 9.3c3.4-.9 6.9-.5 9.8 1.1"/>
  <path d="M7.8 12.4c2.9-.7 5.8-.4 8.3.9"/>
  <path d="M8.4 15.3c2.4-.5 4.7-.3 6.8.8"/>
</svg>"##;

/// Создаёт SVG-элемент нужного размера с перекраской в заданный цвет.
fn icon<'a, Message: 'a>(source: &'static str, color: Color, size: f32) -> Element<'a, Message> {
    icon_rotated(source, color, size, 0.0)
}

/// Строит SVG-иконку с поворотом вокруг центра на заданный угол в радианах.
fn icon_rotated<'a, Message: 'a>(
    source: &'static str,
    color: Color,
    size: f32,
    radians: f32,
) -> Element<'a, Message> {
    Svg::new(Handle::from_memory(source.as_bytes()))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .rotation(radians)
        .style(move |_theme, _status| svg::Style { color: Some(color) })
        .into()
}

/// Иконка предыдущего трека.
pub fn prev_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(PREV, color, size)
}

/// Иконка воспроизведения.
pub fn play_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(PLAY, color, size)
}

/// Иконка паузы.
pub fn pause_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(PAUSE, color, size)
}

/// Иконка случайного порядка.
pub fn shuffle_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(SHUFFLE, color, size)
}

/// Иконка выключенного повтора.
pub fn repeat_off_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(REPEAT_OFF, color, size)
}

/// Иконка повтора всего списка.
pub fn repeat_all_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(REPEAT_ALL, color, size)
}

/// Иконка повтора текущего трека.
pub fn repeat_one_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(REPEAT_ONE, color, size)
}

/// Иконка следующего трека.
pub fn next_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(NEXT, color, size)
}

/// Круговая стрелка перезагрузки конфигурации.
pub fn refresh_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(REFRESH, color, size)
}

/// Крестик отмены сканирования и закрытия окна.
pub fn close_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(CLOSE, color, size)
}

/// Кнопка свернуть окно.
pub fn minimize_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(MINIMIZE, color, size)
}

/// Кнопка развернуть окно.
pub fn maximize_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(MAXIMIZE, color, size)
}

/// Кнопка восстановить размер окна.
pub fn restore_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(RESTORE, color, size)
}

/// Стрелка «Назад» для встроенного веб-плеера.
pub fn arrow_back_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(ARROW_BACK, color, size)
}

/// Стрелка «Вперёд» для встроенного веб-плеера.
pub fn arrow_forward_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(ARROW_FORWARD, color, size)
}

/// Шеврон вверх (свернуть верхнюю панель веб-плеера).
pub fn chevron_up_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(CHEVRON_UP, color, size)
}

/// Шеврон вниз (развернуть верхнюю панель веб-плеера).
pub fn chevron_down_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(CHEVRON_DOWN, color, size)
}

/// Шестерёнка настроек; `radians` задаёт угол поворота вокруг центра.
pub fn settings_icon<'a, Message: 'a>(
    color: Color,
    size: f32,
    radians: f32,
) -> Element<'a, Message> {
    icon_rotated(SETTINGS, color, size, radians)
}

/// Динамик громкости.
pub fn volume_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(VOLUME, color, size)
}

/// Лупа поиска.
pub fn search_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(SEARCH, color, size)
}

/// Иконка папки с музыкой.
pub fn folder_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(FOLDER, color, size)
}

/// Иконка музыкальной ноты.
pub fn music_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(MUSIC, color, size)
}

/// Иконка локального источника: папка с нотой.
pub fn local_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(LOCAL, color, size)
}

/// Иконка Яндекс Музыки.
pub fn yandex_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(YANDEX, color, size)
}

/// Иконка VK Музыки.
pub fn vk_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(VK, color, size)
}

/// Фирменная иконка Spotify.
pub fn spotify_icon<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    icon(SPOTIFY, color, size)
}
