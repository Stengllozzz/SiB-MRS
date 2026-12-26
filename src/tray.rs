//! Системный трей приложения: иконка, контекстное меню и обработка действий.
//!
//! Иконка трея берётся из фирменного логотипа `assets/logo.png`, встроенного
//! в исполняемый файл через `include_bytes!`.

use std::cell::RefCell;

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

/// Размер иконки трея в пикселях.
const ICON_SIZE: u32 = 32;

/// Действия, которые пользователь выбрал через трей.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Показать и развернуть главное окно.
    Open,
    /// Переключить воспроизведение/паузу.
    TogglePause,
    /// Перейти к следующему треку.
    Next,
    /// Полностью завершить приложение.
    Quit,
}

/// Хранит живую иконку трея и идентификаторы пунктов меню.
struct TrayState {
    /// Иконка должна жить, пока приложение работает (поле не читается напрямую).
    _icon: TrayIcon,
    open_id: MenuId,
    play_pause_id: MenuId,
    next_id: MenuId,
    quit_id: MenuId,
}

thread_local! {
    /// `TrayIcon` не является `Send`, поэтому состояние живёт в главном потоке.
    static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

/// Создаёт иконку и меню трея в главном потоке. Повторный вызов безопасен.
pub fn init() {
    TRAY.with(|cell| {
        if cell.borrow().is_some() {
            return;
        }
        match build_tray() {
            Ok(state) => *cell.borrow_mut() = Some(state),
            Err(error) => eprintln!("Не удалось создать иконку в системном трее: {error}"),
        }
    });
}

fn build_tray() -> Result<TrayState, String> {
    let menu = Menu::new();
    let open_item = MenuItem::new("Открыть SiB-MRS", true, None);
    let play_pause_item = MenuItem::new("Пауза / Играть", true, None);
    let next_item = MenuItem::new("Следующий трек", true, None);
    let quit_item = MenuItem::new("Выход", true, None);

    menu.append(&open_item).map_err(|error| error.to_string())?;
    menu.append(&play_pause_item).map_err(|error| error.to_string())?;
    menu.append(&next_item).map_err(|error| error.to_string())?;
    menu.append(&quit_item).map_err(|error| error.to_string())?;

    let icon = logo_icon()?;

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("SiB-MRS")
        .with_icon(icon)
        // На Windows и macOS левый клик должен восстанавливать окно, а не открывать меню.
        .with_menu_on_left_click(false)
        .build()
        .map_err(|error| error.to_string())?;

    Ok(TrayState {
        _icon: tray,
        open_id: open_item.id().clone(),
        play_pause_id: play_pause_item.id().clone(),
        next_id: next_item.id().clone(),
        quit_id: quit_item.id().clone(),
    })
}

/// Забирает накопившиеся события трея и преобразует их в действия приложения.
pub fn poll_actions() -> Vec<TrayAction> {
    let mut actions = Vec::new();

    loop {
        match TrayIconEvent::receiver().try_recv() {
            Ok(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }) => actions.push(TrayAction::Open),
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let mut ids: Vec<MenuId> = Vec::new();
    loop {
        match MenuEvent::receiver().try_recv() {
            Ok(event) => ids.push(event.id().clone()),
            Err(_) => break,
        }
    }
    if ids.is_empty() {
        return actions;
    }

    TRAY.with(|cell| {
        let borrow = cell.borrow();
        let Some(state) = borrow.as_ref() else {
            return;
        };
        for id in ids {
            if id == state.open_id {
                actions.push(TrayAction::Open);
            } else if id == state.play_pause_id {
                actions.push(TrayAction::TogglePause);
            } else if id == state.next_id {
                actions.push(TrayAction::Next);
            } else if id == state.quit_id {
                actions.push(TrayAction::Quit);
            }
        }
    });

    actions
}

/// Декодирует встроенный логотип в RGBA и масштабирует его до размера иконки трея.
fn logo_icon() -> Result<Icon, String> {
    let decoded = image::load_from_memory(include_bytes!("../assets/logo.png"))
        .map_err(|error| format!("Не удалось декодировать логотип: {error}"))?;
    let resized = decoded
        .resize_exact(ICON_SIZE, ICON_SIZE, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (width, height) = resized.dimensions();
    Icon::from_rgba(resized.into_raw(), width, height)
        .map_err(|error| format!("{error:?}"))
}
