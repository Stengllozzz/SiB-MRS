#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Точка входа музыкального плеера `SiB-MRS`.
//!
//! Здесь собираются модули приложения и запускается цикл событий `iced`
//! с софтверным рендерингом и тёмной темой оформления.

mod audio;
mod cache;
mod config;
mod discord;
mod media;
mod models;
mod providers;
mod tray;
mod ui;
mod web_player;

use std::io::Write;

use ui::App;

fn main() -> iced::Result {
    // Режим подпроцесса встроенного веб-плеера: WebView2 создаётся в главном
    // потоке, поэтому цикл событий `iced` и цикл `wry`/`tao` не конфликтуют.
    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next() {
        if flag == "--web-player" {
            // Аргументы встроенного веб-плеера: сервис, HWND, координаты области и URL.
            let web_args: Vec<String> = args.collect();
            match web_player::run_web_player_process(&web_args) {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!("WEB_PLAYER_ERR:{error}");
                    let _ = std::io::stderr().flush();
                    std::process::exit(1);
                }
            }
        }
    }

    // Переносим старый конфиг и темы в папку пользовательских данных,
    // если они остались рядом с исполняемым файлом или на рабочем столе.
    config::migrate_legacy_data();
    // Восстанавливаем сохранённый пользователем размер окна из конфигурации.
    let window_config = config::AppConfig::load_or_create(config::config_path());
    let mut window = iced::window::Settings::default();
    window.size = iced::Size::new(window_config.window_width, window_config.window_height);
    // Окно должно оставаться непрозрачным: `transparent = true` в winit на Windows
    // создаёт слой DirectComposition размером 1000x700, из-за которого при
    // разворачивании окна появляется серый прямоугольник. Эффект «Стекло»
    // рисуется нативно внутри iced градиентом и полупрозрачными панелями.
    window.transparent = false;
    // Убираем системную рамку: сверху рисуется собственная минимальная полоса
    // окна, а изменение размеров обеспечивается краевыми зонами интерфейса.
    window.decorations = false;
    window.resizable = true;
    window.icon = window_icon();

    iced::application("SiB-MRS", App::update, App::view)
        .window(window)
        .subscription(App::subscription)
        .theme(|_| iced::Theme::Dark)
        .style(App::style)
        .run()
}

/// Декодирует встроенный логотип в RGBA-буфер и создаёт иконку окна.
fn window_icon() -> Option<iced::window::Icon> {
    let decoded = image::load_from_memory(include_bytes!("../assets/logo.png"))
        .ok()?
        .to_rgba8();
    let (width, height) = decoded.dimensions();
    iced::window::icon::from_rgba(decoded.into_raw(), width, height).ok()
}
