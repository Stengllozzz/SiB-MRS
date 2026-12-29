//! Встроенный лёгкий мини-браузер для онлайн-разделов «Яндекс Музыка»,
//! «VK Музыка» и «Spotify».
//!
//! `WebView2` является дочерним окном внутри главного окна `SiB-MRS` и создаётся
//! в отдельном дочернем процессе `sib-mrs.exe --web-player`, чтобы цикл событий
//! `wry`/`WebView2` не конфликтовал с циклом событий `iced`. Родитель передаёт
//! процессу ключ сервиса, дескриптор главного окна (`HWND`) и координаты области
//! просмотра, а затем управляет окном через `stdin`:
//! - `NAV_BACK`, `NAV_FORWARD`, `RELOAD`, `GOTO:<url>` — навигация;
//! - `BOUNDS:x,y,w,h` — новые координаты и размер области внутри окна;
//! - `VISIBLE:true|false` — показ или скрытие встроенного браузера;
//! - `CSS:<base64>` — обновление пользовательского CSS (`themes/custom_web.css`)
//!   в теге `<style id="sib-mrs-custom-css">` без перезагрузки страницы;
//! - `CLOSE` — немедленное завершение процесса с освобождением памяти WebView2.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Встроенный архив расширения AdGuard для блокировки рекламы в веб-плеере.
#[cfg(target_os = "windows")]
const ADGUARD_ZIP: &[u8] = include_bytes!("../assets/adguard.zip");

/// Встроенный архив расширения VK Styles для оформления VK Музыки.
#[cfg(target_os = "windows")]
const VKSTYLES_ZIP: &[u8] = include_bytes!("../assets/vkstyles.zip");

/// Флаг Windows `CREATE_NO_WINDOW`: подпроцесс не показывает консоль.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Сколько ждать штатного завершения подпроцесса после команды `CLOSE`.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1500);

/// Период опроса адреса открытой страницы.
#[cfg(target_os = "windows")]
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Период пробуждения цикла событий для плавного применения BOUNDS и VISIBLE.
#[cfg(target_os = "windows")]
const PUMP_INTERVAL: Duration = Duration::from_millis(16);

/// Онлайн-сервис, открываемый во встроенном веб-плеере.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebService {
    /// Яндекс Музыка.
    Yandex,
    /// VK Музыка.
    Vk,
    /// Spotify.
    Spotify,
}

impl WebService {

    /// Короткий стабильный ключ сервиса (используется в аргументах процесса и конфиге).
    pub fn key(self) -> &'static str {
        match self {
            WebService::Yandex => "yandex",
            WebService::Vk => "vk",
            WebService::Spotify => "spotify",
        }
    }

    /// Название сервиса для интерфейса.
    pub fn title(self) -> &'static str {
        match self {
            WebService::Yandex => "Яндекс Музыка",
            WebService::Vk => "VK Музыка",
            WebService::Spotify => "Spotify",
        }
    }

    /// Заголовок дочернего окна веб-плеера.
    pub fn window_title(self) -> String {
        format!("SiB-MRS — {}", self.title())
    }

    /// Стартовый адрес веб-плеера.
    pub fn default_url(self) -> &'static str {
        match self {
            WebService::Yandex => "https://music.yandex.ru/",
            WebService::Vk => "https://vk.ru/audios",
            WebService::Spotify => "https://open.spotify.com/",
        }
    }

    /// Папка постоянного профиля WebView2 (куки и сохранённая сессия браузера).
    pub fn profile_dir_name(self) -> &'static str {
        match self {
            WebService::Yandex => "sib-mrs-yandex-web",
            WebService::Vk => "sib-mrs-vk-web",
            WebService::Spotify => "sib-mrs-spotify-web",
        }
    }

    /// Описание разрешённых доменов для сообщения об ошибке.
    pub fn allowed_domains(self) -> &'static str {
        match self {
            WebService::Yandex => "yandex.ru / *.yandex.ru",
            WebService::Vk => {
                "vk.ru / *.vk.ru / vk.com / *.vk.com / id.vk.com / login.vk.ru"
            }
            WebService::Spotify => "spotify.com / *.spotify.com",
        }
    }

    /// Восстанавливает сервис по его короткому ключу.
    pub fn from_key(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "yandex" => Ok(WebService::Yandex),
            "vk" => Ok(WebService::Vk),
            "spotify" => Ok(WebService::Spotify),
            other => Err(format!("Неизвестный онлайн-сервис веб-плеера: {other}.")),
        }
    }

    /// Проверяет, разрешён ли домен для выбранного сервиса.
    fn domain_allowed(self, host: &str) -> bool {
        let matches = |domain: &str| {
            host == domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
        };
        match self {
            WebService::Yandex => matches("yandex.ru"),
            WebService::Vk => {
                matches("vk.ru") || matches("vk.com") || matches("id.vk.com") || matches("login.vk.ru")
            }
            WebService::Spotify => matches("spotify.com"),
        }
    }

    /// Проверяет и нормализует адрес страницы: разрешены только `http(s)` и
    /// домены, принадлежащие выбранному сервису.
    pub fn normalize_url(self, input: &str) -> Result<String, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(format!("Введите адрес страницы «{}».", self.title()));
        }
        if trimmed
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(
                "Адрес страницы не должен содержать пробелы и управляющие символы.".to_string(),
            );
        }
        let candidate = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };
        let parsed = url::Url::parse(&candidate)
            .map_err(|error| format!("Некорректный URL: {error}"))?;
        match parsed.scheme() {
            "http" | "https" => {}
            _ => return Err("Поддерживаются только ссылки http:// и https://.".to_string()),
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("Адрес не должен содержать логин или пароль.".to_string());
        }
        let host = parsed
            .host_str()
            .map(|host| host.to_ascii_lowercase())
            .ok_or_else(|| "В адресе не указан домен.".to_string())?;
        if !self.domain_allowed(&host) {
            return Err(format!(
                "Для сервиса «{}» можно открывать только страницы доменов {}.",
                self.title(),
                self.allowed_domains()
            ));
        }
        Ok(parsed.to_string())
    }
}

/// Прямоугольник области веб-плеера в экранных физических пикселях Windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WebBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl WebBounds {
    /// Создаёт корректные границы области; слишком маленькие или нечисловые
    /// значения отклоняются, чтобы WebView2 не получал мусорные размеры.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        let finite = [x, y, width, height].iter().all(|value| value.is_finite());
        // Экранные координаты могут быть отрицательными на мониторах левее/выше основного.
        if finite && width >= 1.0 && height >= 1.0 {
            Some(Self {
                x,
                y,
                width,
                height,
            })
        } else {
            None
        }
    }

    /// Представляет границы в виде команды для `stdin` дочернего процесса.
    pub fn to_command(self) -> String {
        format!(
            "BOUNDS:{:.2},{:.2},{:.2},{:.2}",
            self.x, self.y, self.width, self.height
        )
    }

    /// Разбирает аргумент команды `BOUNDS:x,y,w,h`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return Err("Команда BOUNDS должна содержать четыре числа: x,y,w,h.".to_string());
        }
        let parse = |value: &str| {
            value
                .parse::<f64>()
                .map_err(|_| "Некорректное число в команде BOUNDS.".to_string())
        };
        let x = parse(parts[0])?;
        let y = parse(parts[1])?;
        let width = parse(parts[2])?;
        let height = parse(parts[3])?;
        Self::new(x, y, width, height)
            .ok_or_else(|| "Недопустимые координаты или размеры области веб-плеера.".to_string())
    }
}

/// События дочернего процесса веб-плеера для родительского интерфейса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebPlayerEvent {
    /// Изменился адрес открытой страницы.
    Url(String),
    /// Внутренняя ошибка навигации (не закрывает окно).
    Error(String),
    /// Дочерний процесс завершился (stdout закрыт).
    Exited,
}

/// Клонируемый отправитель команд в `stdin` дочернего веб-плеера.
/// Позволяет интерфейсу передавать `BOUNDS` напрямую из отрисовки WebSlot
/// без ожидания периодического таймера.
#[derive(Clone)]
pub struct WebCommandSender {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
}

impl WebCommandSender {
    fn new(stdin: Option<ChildStdin>) -> Self {
        Self {
            stdin: Arc::new(Mutex::new(stdin)),
        }
    }

    /// Отправляет одну команду в `stdin` дочернего процесса.
    pub fn send(&self, command: &str) -> Result<(), String> {
        if command.is_empty() || command.contains('\n') || command.contains('\r') {
            return Err("Недопустимая команда для веб-плеера.".to_string());
        }
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| "Канал управления веб-плеером недоступен.".to_string())?;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| "Канал управления веб-плеером уже закрыт.".to_string())?;
        writeln!(stdin, "{command}")
            .map_err(|error| format!("Не удалось отправить команду веб-плееру: {error}"))?;
        stdin
            .flush()
            .map_err(|error| format!("Не удалось отправить команду веб-плееру: {error}"))
    }

    /// Просит дочерний процесс закрыться и освобождает канал управления.
    fn close(&self) {
        let Ok(mut guard) = self.stdin.lock() else {
            return;
        };
        if let Some(mut stdin) = guard.take() {
            let _ = writeln!(stdin, "CLOSE");
            let _ = stdin.flush();
        }
    }
}

/// Запущенный дочерний процесс `--web-player` и канал событий от него.
pub struct WebPlayerProcess {
    service: WebService,
    child: Child,
    stdin: Option<WebCommandSender>,
    events: Receiver<WebPlayerEvent>,
    stdout_thread: Option<std::thread::JoinHandle<()>>,
    stderr_thread: Option<std::thread::JoinHandle<()>>,
    stderr_log: Arc<Mutex<String>>,
    finished: bool,
}

impl WebPlayerProcess {
    /// Запускает дочерний процесс, который встраивает WebView2 в окно `hwnd`
    /// в указанных физических границах и открывает `initial_url`.
    #[cfg(target_os = "windows")]
    pub fn spawn(
        service: WebService,
        initial_url: &str,
        hwnd: isize,
        bounds: WebBounds,
        enable_adguard: bool,
        enable_vkstyles: bool,
    ) -> Result<Self, String> {
        if hwnd == 0 {
            return Err("Не получен дескриптор главного окна для встраивания веб-плеера.".to_string());
        }
        let url = service.normalize_url(initial_url)?;
        let exe = std::env::current_exe()
            .map_err(|error| format!("Не удалось определить путь к исполняемому файлу: {error}"))?;
        let flag = |enabled: bool| if enabled { "1" } else { "0" };
        let mut command = Command::new(exe);
        command
            .arg("--web-player")
            .arg(service.key())
            .arg(hwnd.to_string())
            .arg(format!("{:.2}", bounds.x))
            .arg(format!("{:.2}", bounds.y))
            .arg(format!("{:.2}", bounds.width))
            .arg(format!("{:.2}", bounds.height))
            .arg(&url)
            // Флаги расширений передаются после адреса, чтобы не менять старый формат.
            .arg(flag(enable_adguard))
            .arg(flag(enable_vkstyles));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("Не удалось запустить процесс веб-плеера: {error}"))?;

        let stdin = Some(WebCommandSender::new(child.stdin.take()));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (sender, events) = mpsc::channel();

        let stdout_result = std::thread::Builder::new()
            .name("web-player-stdout".to_string())
            .spawn(move || {
                if let Some(stdout) = stdout {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines() {
                        let Ok(line) = line else { break };
                        let line = line.trim();
                        if let Some(url) = line.strip_prefix("URL:") {
                            let url = url.trim();
                            if !url.is_empty()
                                && sender.send(WebPlayerEvent::Url(url.to_string())).is_err()
                            {
                                break;
                            }
                        } else if let Some(error) = line.strip_prefix("ERR:") {
                            let error = error.trim();
                            if !error.is_empty() {
                                let _ = sender.send(WebPlayerEvent::Error(error.to_string()));
                            }
                        }
                    }
                }
                // stdout закрылся — дочерний процесс завершается.
                let _ = sender.send(WebPlayerEvent::Exited);
            });
        let stdout_thread = match stdout_result {
            Ok(handle) => Some(handle),
            Err(error) => {
                // Не оставляем запущенный процесс без чтения канала.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "Не удалось запустить поток чтения веб-плеера: {error}"
                ));
            }
        };

        let stderr_log = Arc::new(Mutex::new(String::new()));
        let stderr_log_thread = Arc::clone(&stderr_log);
        let stderr_result = std::thread::Builder::new()
            .name("web-player-stderr".to_string())
            .spawn(move || {
                if let Some(stderr) = stderr {
                    let reader = BufReader::new(stderr);
                    let mut captured = String::new();
                    for line in reader.lines() {
                        let Ok(line) = line else { break };
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if let Some(error) = line.strip_prefix("WEB_PLAYER_ERR:") {
                            captured = error.trim().to_string();
                        } else if captured.is_empty() {
                            captured = line.to_string();
                        }
                    }
                    if let Ok(mut slot) = stderr_log_thread.lock() {
                        *slot = captured;
                    }
                }
            });
        let stderr_thread = stderr_result.ok();

        Ok(Self {
            service,
            child,
            stdin,
            events,
            stdout_thread,
            stderr_thread,
            stderr_log,
            finished: false,
        })
    }

    /// На других платформах встроенный WebView2 недоступен.
    #[cfg(not(target_os = "windows"))]
    pub fn spawn(
        service: WebService,
        initial_url: &str,
        hwnd: isize,
        bounds: WebBounds,
        enable_adguard: bool,
        enable_vkstyles: bool,
    ) -> Result<Self, String> {
        let _ = (service, initial_url, hwnd, bounds, enable_adguard, enable_vkstyles);
        Err("Встроенный веб-плеер доступен только в Windows (WebView2).".to_string())
    }

    /// Сервис, для которого запущен этот процесс.
    pub fn service(&self) -> WebService {
        self.service
    }

    /// Канал событий дочернего процесса (адрес страницы, ошибки, завершение).
    pub fn events(&self) -> &Receiver<WebPlayerEvent> {
        &self.events
    }

    /// Клонируемый отправитель команд для прямого обновления `BOUNDS` из UI.
    pub fn command_sender(&self) -> Option<WebCommandSender> {
        self.stdin.clone()
    }

    /// Отправляет команду в `stdin` дочернего процесса.
    pub fn send_command(&mut self, command: &str) -> Result<(), String> {
        let sender = self
            .stdin
            .as_ref()
            .ok_or_else(|| "Канал управления веб-плеером уже закрыт.".to_string())?;
        sender.send(command)
    }

    /// Проверяет, завершился ли процесс, не дожидаясь его.
    pub fn has_exited(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Штатно закрывает встроенный браузер командой `CLOSE`, при необходимости
    /// завершает процесс принудительно и дожидается освобождения ресурсов WebView2.
    pub fn shutdown(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;

        // Просим дочерний процесс закрыть WebView2 и выйти из цикла событий.
        // close() забирает stdin из общей ячейки, поэтому клоны отправителя
        // в интерфейсе больше не смогут писать в закрытый канал.
        if let Some(sender) = self.stdin.take() {
            sender.close();
        }

        self.wait_for_exit(SHUTDOWN_TIMEOUT);
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();

        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    /// Дожидается завершения уже закрывающегося процесса и возвращает текст
    /// ошибки из `stderr`, если процесс завершился аварийно.
    pub fn finish(mut self) -> Option<String> {
        self.finished = true;
        // Закрываем канал управления, чтобы процесс не ждал новых команд.
        if let Some(sender) = self.stdin.take() {
            sender.close();
        }
        self.wait_for_exit(SHUTDOWN_TIMEOUT);
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        self.stderr_log
            .lock()
            .ok()
            .map(|slot| slot.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    fn wait_for_exit(&mut self, timeout: Duration) {
        let started = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if started.elapsed() >= timeout {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
    }
}

impl Drop for WebPlayerProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Запускается в главном потоке подпроцесса `--web-player`: встраивает WebView2
/// в переданное окно `SiB-MRS`, применяет скрипт очистки рекламы и обрабатывает
/// команды из `stdin`.
///
/// Аргументы: `<сервис> <HWND> <x> <y> <width> <height> [URL] [adguard] [vkstyles]`.
#[cfg(target_os = "windows")]
pub fn run_web_player_process(args: &[String]) -> Result<(), String> {
    if args.len() < 6 {
        return Err(
            "Ожидаются аргументы встроенного веб-плеера: <сервис> <HWND> <x> <y> <width> <height> [URL]."
                .to_string(),
        );
    }
    let service = WebService::from_key(&args[0])?;
    let hwnd = args[1]
        .trim()
        .parse::<isize>()
        .map_err(|_| "Некорректный дескриптор родительского окна (HWND).".to_string())?;
    if hwnd == 0 {
        return Err("Передан нулевой дескриптор родительского окна (HWND).".to_string());
    }
    let parse_coordinate = |index: usize, name: &str| -> Result<f64, String> {
        args[index].trim().parse::<f64>().map_err(|_| {
            format!("Некорректное значение координаты «{name}» области веб-плеера.")
        })
    };
    let x = parse_coordinate(2, "x")?;
    let y = parse_coordinate(3, "y")?;
    let width = parse_coordinate(4, "width")?;
    let height = parse_coordinate(5, "height")?;
    let bounds = WebBounds::new(x, y, width, height)
        .ok_or_else(|| "Недопустимые координаты или размеры области веб-плеера.".to_string())?;
    let url = match args.get(6) {
        Some(raw) => service.normalize_url(raw)?,
        None => service.default_url().to_string(),
    };
    let parse_extension_flag = |index: usize| -> Result<bool, String> {
        match args.get(index).map(|raw| raw.trim().to_ascii_lowercase()) {
            None => Ok(true),
            Some(value) if matches!(value.as_str(), "1" | "true" | "on" | "yes") => Ok(true),
            Some(value) if matches!(value.as_str(), "0" | "false" | "off" | "no") => Ok(false),
            Some(other) => Err(format!("Некорректное значение флага расширения: {other}.")),
        }
    };
    let enable_adguard = parse_extension_flag(7)?;
    let enable_vkstyles = parse_extension_flag(8)?;
    run_browser_window(
        service,
        &url,
        hwnd,
        bounds,
        enable_adguard,
        enable_vkstyles,
    )
}

/// На других платформах встроенный WebView2 недоступен.
#[cfg(not(target_os = "windows"))]
pub fn run_web_player_process(_args: &[String]) -> Result<(), String> {
    Err("Встроенный веб-плеер доступен только в Windows (WebView2).".to_string())
}

/// Идентификатор тега `<style>` с пользовательским CSS веб-плеера.
#[cfg(target_os = "windows")]
const CUSTOM_CSS_STYLE_ID: &str = "sib-mrs-custom-css";

/// Читает пользовательский CSS из `themes/custom_web.css`.
/// При ошибке чтения возвращает пустую строку — плеер продолжает работать без стилей.
#[cfg(target_os = "windows")]
fn read_custom_web_css() -> String {
    let path = crate::config::custom_web_css_path(crate::config::themes_dir());
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Экранирует произвольную строку для безопасной вставки в JS-литерал в двойных кавычках.
#[cfg(target_os = "windows")]
fn js_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Начальный скрипт пользовательского CSS: создаёт (или обновляет) тег
/// `<style id="sib-mrs-custom-css">` и публикует функцию его обновления
/// `window.__sibMRSApplyCustomCss` для последующих живых команд `CSS:<base64>`.
/// Скрипт запускается до построения DOM, поэтому при отсутствии корня
/// откладывает применение до `DOMContentLoaded`.
#[cfg(target_os = "windows")]
fn custom_css_init_script(css: &str) -> String {
    format!(
        "(function() {{\n\
         var apply = function(text) {{\n\
           try {{\n\
             var el = document.getElementById('{id}');\n\
             if (!el) {{\n\
               var root = document.head || document.documentElement;\n\
               if (!root) {{\n\
                 document.addEventListener('DOMContentLoaded', function() {{ apply(text); }}, {{ once: true }});\n\
                 return;\n\
               }}\n\
               el = document.createElement('style');\n\
               el.id = '{id}';\n\
               root.appendChild(el);\n\
             }}\n\
             el.textContent = text;\n\
           }} catch (e) {{}}\n\
         }};\n\
         window.__sibMRSApplyCustomCss = apply;\n\
         apply({css});\n\
         }})();",
        id = CUSTOM_CSS_STYLE_ID,
        css = js_string_literal(css),
    )
}

/// Скрипт живого обновления пользовательского CSS на уже открытой странице.
#[cfg(target_os = "windows")]
fn custom_css_update_script(css: &str) -> String {
    format!(
        "(function() {{\n\
         var text = {css};\n\
         if (typeof window.__sibMRSApplyCustomCss === 'function') {{\n\
           window.__sibMRSApplyCustomCss(text);\n\
           return;\n\
         }}\n\
         try {{\n\
           var el = document.getElementById('{id}');\n\
           if (!el) {{\n\
             el = document.createElement('style');\n\
             el.id = '{id}';\n\
             var root = document.head || document.documentElement;\n\
             if (root) {{ root.appendChild(el); }}\n\
           }}\n\
           el.textContent = text;\n\
         }} catch (e) {{}}\n\
         }})();",
        id = CUSTOM_CSS_STYLE_ID,
        css = js_string_literal(css),
    )
}

/// Скрипт очистки страниц онлайн-сервисов от рекламы и промо-заглушек.
///
/// Инжектится до загрузки страницы, поэтому стиль и наблюдатель DOM
/// устанавливаются раньше основных скриптов сайта. Кнопки входа (пароль,
/// логин, iframe паспорта) и элементы плеера никогда не скрываются.
#[cfg(target_os = "windows")]
const ANTI_AD_SCRIPT: &str = r##"
(function () {
    "use strict";

    var host = (window.location && window.location.hostname ? window.location.hostname : "").toLowerCase();
    var isYandex =
        host === "yandex.ru" || host.indexOf(".yandex.ru") >= 0 ||
        host === "yandex.com" || host.indexOf(".yandex.com") >= 0 ||
        host === "yandex.by" || host.indexOf(".yandex.by") >= 0 ||
        host === "yandex.kz" || host.indexOf(".yandex.kz") >= 0;
    var isVk =
        host === "vk.ru" || host.indexOf(".vk.ru") >= 0 ||
        host === "vk.com" || host.indexOf(".vk.com") >= 0;
    var isSpotify = host === "spotify.com" || host.indexOf(".spotify.com") >= 0;
    if (!isYandex && !isVk && !isSpotify) {
        return;
    }
    if (window.__sibMrsAdCleanupInstalled) {
        return;
    }
    window.__sibMrsAdCleanupInstalled = true;

    var STYLE_ID = "sib-mrs-ad-cleanup-style";
    var HIDDEN_ATTR = "data-sib-mrs-hidden";
    var CSS = `
        html body iframe[src*="an.yandex.ru"],
        html body iframe[src*="yandex.ru/an"],
        html body [id^="yandex_rtb"],
        html body [class*="AdBanner"],
        html body [class*="ad-banner"],
        html body [class*="adBanner"],
        html body [data-testid*="ad-banner" i],
        html body [data-testid*="advert" i],
        html body [data-testid^="ad-" i],
        html body [data-testid$="-ad" i],
        html body [data-testid*="-ad-" i],
        html body [class*="direct" i]:not([class*="direction" i]):not([class*="directory" i]):not([class*="redirect" i]):not([class*="director" i]):not([class*="directive" i]),
        html body [data-testid*="ad" i]:not([data-testid*="header" i]):not([data-testid*="gradient" i]):not([data-testid*="shadow" i]):not([data-testid*="badge" i]):not([data-testid*="radio" i]):not([data-testid*="load" i]):not([data-testid*="read" i]):not([data-testid*="thread" i]):not([data-testid*="breadcrumb" i]):not([data-testid*="already" i]),
        html body [class*="Paywall" i],
        html body [class*="paywall" i],
        html body [class*="PlusPromo" i],
        html body [class*="plus-promo" i],
        html body [class*="plusPromo" i],
        html body [class*="Subscription" i],
        html body aside [class*="Banner" i],
        html body [class*="promo-banner" i],
        html body [class*="promoBanner" i],
        html body [class*="PromoBanner" i],
        html body [data-test-id*="PLUS_PROMO" i],
        html body [data-test-id*="PLUS_PAYWALL" i],
        html body [data-test-id*="PAYWALL" i],
        html body [data-test-id*="plus-promo" i],
        html body [data-sib-mrs-hidden="true"] {
            display: none !important;
            visibility: hidden !important;
            pointer-events: none !important;
        }
    `;

    function injectStyle() {
        if (document.getElementById(STYLE_ID)) {
            return true;
        }
        var container = document.head || document.documentElement;
        if (!container) {
            return false;
        }
        var style = document.createElement("style");
        style.id = STYLE_ID;
        style.textContent = CSS;
        container.appendChild(style);
        return true;
    }

    var PROMO_PATTERNS = [
        /оформите\s+яндекс\s*плюс/i,
        /оформить\s+яндекс\s*плюс/i,
        /оформить\s+плюс/i,
        /оформите\s+плюс/i,
        /подключите\s+плюс/i,
        /подключить\s+плюс/i,
        /попробовать\s+плюс/i,
        /получите\s+плюс/i,
        /плюс\s+бесплатно/i,
        /яндекс\s*плюс\s+бесплатно/i,
        /подписка\s+яндекс\s*плюс/i,
        /подписка\s+плюс/i,
        /plus\s+подписк/i,
        /откройте\s+для\s+себя\s+яндекс\s*плюс/i,
        /первый\s+месяц\s+плюс/i
    ];

    var PROTECTED_SELECTOR = [
        "input[type='password']",
        "input[name='login']",
        "input[name='username']",
        "input[autocomplete='username']",
        "input[autocomplete='current-password']",
        "iframe[src*='passport.yandex']",
        "iframe[src*='passport.yandex.ru']",
        "[data-test-id*='player']",
        "[data-testid*='player']",
        "[data-test-id*='Player']",
        "[class*='PlayerBar']",
        "[class*='player-controls']",
        "[class*='PlayerControls']",
        "audio",
        "video"
    ].join(",");

    function hasProtectedContent(node) {
        if (!node || !node.querySelector) {
            return true;
        }
        try {
            return !!node.querySelector(PROTECTED_SELECTOR);
        } catch (error) {
            return true;
        }
    }

    function isLoginContainer(node) {
        if (!node || !node.querySelector) {
            return false;
        }
        try {
            return !!node.querySelector(
                "input[type='password'], input[name='login'], input[name='username'], input[autocomplete='username'], iframe[src*='passport.yandex']"
            );
        } catch (error) {
            return true;
        }
    }

    function hasPromoText(text) {
        if (!/(плюс|plus)/i.test(text)) {
            return false;
        }
        for (var i = 0; i < PROMO_PATTERNS.length; i++) {
            if (PROMO_PATTERNS[i].test(text)) {
                return true;
            }
        }
        return false;
    }

    function isOverlayLike(node, style) {
        if (!style) {
            return false;
        }
        if (style.position === "fixed" || style.position === "absolute") {
            return true;
        }
        if (node.tagName === "DIALOG") {
            return true;
        }
        if (node.getAttribute("role") === "dialog" || node.getAttribute("aria-modal") === "true") {
            return true;
        }
        return false;
    }

    function hidePromoOverlays() {
        var root = document.body;
        if (!root) {
            return;
        }
        var viewportWidth = Math.max(1, window.innerWidth || 1);
        var viewportHeight = Math.max(1, window.innerHeight || 1);
        var viewportArea = viewportWidth * viewportHeight;
        var candidates;
        try {
            candidates = root.querySelectorAll("div, section, aside, dialog, [role='dialog']");
        } catch (error) {
            return;
        }
        for (var i = 0; i < candidates.length; i++) {
            var node = candidates[i];
            if (!node || node === root || node === document.documentElement) {
                continue;
            }
            if (node.getAttribute(HIDDEN_ATTR) === "true") {
                continue;
            }
            var text = (node.textContent || "").replace(/\s+/g, " ").trim();
            if (!text || text.length > 900 || !hasPromoText(text)) {
                continue;
            }
            var style;
            var rect;
            try {
                style = window.getComputedStyle(node);
                rect = node.getBoundingClientRect();
            } catch (error) {
                continue;
            }
            if (!style || !rect || rect.width < 1 || rect.height < 1) {
                continue;
            }
            if (style.display === "none" || style.visibility === "hidden") {
                continue;
            }
            // Скрываем только крупные промо-блоки и всплывающие оверлеи,
            // чтобы не задеть обычные карточки и элементы управления.
            if (!isOverlayLike(node, style)) {
                continue;
            }
            var area = rect.width * rect.height;
            var largeEnough =
                area >= viewportArea * 0.35 ||
                (rect.width >= viewportWidth * 0.6 && rect.height >= viewportHeight * 0.35);
            if (!largeEnough) {
                continue;
            }
            if (isLoginContainer(node) || hasProtectedContent(node)) {
                continue;
            }
            // Поднимаемся к fixed-предку, чтобы скрыть оверлей целиком вместе с подложкой.
            var target = node;
            var parent = node.parentElement;
            while (parent && parent !== root && parent !== document.documentElement) {
                var parentStyle = null;
                try {
                    parentStyle = window.getComputedStyle(parent);
                } catch (error) {
                    parentStyle = null;
                }
                if (parentStyle && parentStyle.position === "fixed") {
                    target = parent;
                }
                parent = parent.parentElement;
            }
            if (!target || target === root || target === document.documentElement || target === document.body) {
                continue;
            }
            if (isLoginContainer(target) || hasProtectedContent(target)) {
                continue;
            }
            try {
                target.setAttribute(HIDDEN_ATTR, "true");
            } catch (error) {
                // Игнорируем узлы, которые больше не принадлежат документу.
            }
        }
    }

    // Проверяет, является ли узел контейнером видеорекламы: атрибуты
    // data-testid*="adv" / class*="Adv" или текст «Реклама» внутри.
    function isAdContainer(node) {
        if (!node || node.nodeType !== 1) {
            return false;
        }
        var testId = "";
        var className = "";
        var ariaLabel = "";
        try {
            testId = node.getAttribute("data-testid") || node.getAttribute("data-test-id") || "";
            if (/adv/i.test(testId)) {
                return true;
            }
            className = typeof node.className === "string" ? node.className : "";
            if (className.indexOf("Adv") >= 0) {
                return true;
            }
            ariaLabel = node.getAttribute("aria-label") || "";
            if (/реклам/i.test(ariaLabel)) {
                return true;
            }
        } catch (error) {
            // Узел может быть уже удалён из документа — просто пропускаем.
        }
        var text = node.textContent || "";
        if (text.length > 4000) {
            return false;
        }
        return /(^|[^а-яёa-z])реклама([^а-яёa-z]|$)/i.test(text);
    }

    function findAdContainer(video) {
        var node = video ? video.parentElement : null;
        var depth = 0;
        while (node && node !== document.body && node !== document.documentElement && depth < 12) {
            if (isAdContainer(node)) {
                return node;
            }
            node = node.parentElement;
            depth++;
        }
        return null;
    }

    function isSkipButtonActive(button) {
        if (!button || button.disabled) {
            return false;
        }
        try {
            if (button.hasAttribute("disabled")) {
                return false;
            }
            var ariaDisabled = (button.getAttribute("aria-disabled") || "").toLowerCase();
            if (ariaDisabled === "true") {
                return false;
            }
            var style = window.getComputedStyle(button);
            if (!style || style.display === "none" || style.visibility === "hidden") {
                return false;
            }
            if (style.pointerEvents === "none" || parseFloat(style.opacity || "1") === 0) {
                return false;
            }
            var rect = button.getBoundingClientRect();
            if (!rect || rect.width < 1 || rect.height < 1) {
                return false;
            }
            var className = typeof button.className === "string" ? button.className.toLowerCase() : "";
            if (className.indexOf("disabled") >= 0) {
                return false;
            }
        } catch (error) {
            return false;
        }
        return true;
    }

    function clickSkipButton(container) {
        var buttons;
        try {
            buttons = container.querySelectorAll("button");
        } catch (error) {
            return false;
        }
        for (var i = 0; i < buttons.length; i++) {
            var button = buttons[i];
            var label = (button.textContent || "").replace(/\s+/g, " ").trim().toLowerCase();
            if (label.indexOf("пропустить") === -1) {
                continue;
            }
            if (!isSkipButtonActive(button)) {
                continue;
            }
            try {
                button.click();
                return true;
            } catch (error) {
                // Кнопка могла исчезнуть между проверкой и кликом.
            }
        }
        return false;
    }

    // Ускоряет и заглушает видеорекламу, а также нажимает активную кнопку «Пропустить».
    function processAdVideos() {
        var videos;
        try {
            videos = document.querySelectorAll("video");
        } catch (error) {
            return;
        }
        for (var i = 0; i < videos.length; i++) {
            var video = videos[i];
            var container = findAdContainer(video);
            if (!container) {
                continue;
            }
            try {
                if (!video.muted) {
                    video.muted = true;
                }
            } catch (error) {
                // Некоторые браузеры запрещают менять громкость до старта воспроизведения.
            }
            try {
                if (video.playbackRate !== 16.0) {
                    video.playbackRate = 16.0;
                }
            } catch (error) {
                // Игнорируем ограничения текущего видеопотока.
            }
            clickSkipButton(container);
        }
    }

    var cleanupScheduled = false;
    function cleanupNow() {
        cleanupScheduled = false;
        injectStyle();
        hidePromoOverlays();
        processAdVideos();
    }
    function scheduleCleanup() {
        if (cleanupScheduled) {
            return;
        }
        cleanupScheduled = true;
        window.setTimeout(cleanupNow, 300);
    }

    function start() {
        injectStyle();
        cleanupNow();
        var target = document.documentElement || document.body;
        if (target && window.MutationObserver) {
            try {
                var observer = new MutationObserver(scheduleCleanup);
                observer.observe(target, {
                    childList: true,
                    subtree: true,
                    attributes: true,
                    attributeFilter: ["style", "class", "hidden", "aria-hidden"]
                });
            } catch (error) {
                // Наблюдатель не критичен: ниже остаётся периодическая проверка.
            }
        }
        window.addEventListener("resize", scheduleCleanup, { passive: true });
        window.addEventListener("popstate", scheduleCleanup);
        // Страховка для поздно отрисованных SPA-блоков и промо-модалок.
        window.setTimeout(cleanupNow, 700);
        window.setTimeout(cleanupNow, 1800);
        window.setTimeout(cleanupNow, 4000);
        // Постоянная проверка видеорекламы: ускорение, звук и кнопка «Пропустить».
        window.setInterval(function () {
            injectStyle();
            processAdVideos();
        }, 400);
    }

    if (document.documentElement) {
        start();
    } else {
        document.addEventListener("DOMContentLoaded", start, { once: true });
    }
})();
"##;

/// Скрипт-заглушка, запрещающий странице и расширениям открывать новые окна
/// на служебные адреса AdGuard и `chrome-extension://` (например, приветственную
/// страницу AdGuard при первой установке расширения).
#[cfg(target_os = "windows")]
const POPUP_GUARD_SCRIPT: &str = r#"
(function () {
    "use strict";
    if (window.__sibMrsPopupGuardInstalled) {
        return;
    }
    window.__sibMrsPopupGuardInstalled = true;

    function isBlocked(raw) {
        try {
            var value = String(raw || "").trim().toLowerCase();
            if (!value) {
                return false;
            }
            if (value.indexOf("chrome-extension:") === 0 || value.indexOf("chrome:") === 0) {
                return true;
            }
            // Прощальные и приветственные страницы расширений (включая
            // vk.ru/@2style-uninstall) не должны открываться даже через window.open.
            if (value.indexOf("2style-uninstall") !== -1
                || value.indexOf("uninstall") !== -1
                || value.indexOf("thankyou") !== -1
                || value.indexOf("welcome") !== -1) {
                return true;
            }
            var parsed = new URL(value, window.location.href);
            var protocol = String(parsed.protocol || "").toLowerCase();
            if (protocol === "chrome-extension:" || protocol === "chrome:") {
                return true;
            }
            var host = String(parsed.hostname || "").toLowerCase();
            return host === "adguard.com" || host.endsWith(".adguard.com");
        } catch (error) {
            return false;
        }
    }

    var originalOpen = window.open;
    if (typeof originalOpen === "function") {
        window.open = function (url) {
            if (isBlocked(url)) {
                return null;
            }
            return originalOpen.apply(window, arguments);
        };
    }

    document.addEventListener("click", function (event) {
        var node = event.target;
        var anchor = node && node.closest ? node.closest("a[href]") : null;
        if (!anchor) {
            return;
        }
        var target = String(anchor.getAttribute("target") || "").toLowerCase();
        if (target && target !== "_self" && isBlocked(anchor.href)) {
            event.preventDefault();
            event.stopPropagation();
        }
    }, true);
})();
"#;

/// Признаки служебных страниц расширений: прощальные и приветственные страницы
/// VK Styles и других расширений не должны открываться в веб-плеере.
#[cfg(target_os = "windows")]
const BLOCKED_EXTENSION_PAGE_MARKERS: [&str; 4] = [
    "2style-uninstall",
    "uninstall",
    "thankyou",
    "welcome",
];

/// Проверяет, относится ли адрес к служебным страницам AdGuard,
/// внутренним страницам Chromium или страницам установки/удаления расширений.
#[cfg(target_os = "windows")]
fn is_blocked_popup_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Блокируем в том числе `vk.ru/@2style-uninstall`, который открывает
    // VK Styles при выключении расширения в настройках.
    if BLOCKED_EXTENSION_PAGE_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    if lower.starts_with("chrome-extension://") || lower.starts_with("chrome://") {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(&lower) {
        if matches!(parsed.scheme(), "chrome-extension" | "chrome") {
            return true;
        }
        return parsed.host_str().is_some_and(|host| {
            host == "adguard.com" || host.ends_with(".adguard.com")
        });
    }
    // Адрес без корректной схемы: проверяем домен вручную.
    let host = lower
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(lower.as_str())
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default();
    host == "adguard.com" || host.ends_with(".adguard.com")
}

/// Проверяет, относится ли адрес к доменам основного активного сервиса.
#[cfg(target_os = "windows")]
fn is_main_player_url(service: WebService, raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed
            .host_str()
            .is_some_and(|host| service.domain_allowed(&host.to_ascii_lowercase()))
}

/// Регистрирует нативный перехват `NewWindowRequested` в `ICoreWebView2`:
/// любые новые окна, включая прощальные/приветственные страницы расширений,
/// немедленно помечаются как обработанные (`SetHandled(true)`).
#[cfg(target_os = "windows")]
fn install_new_window_handler(webview: &wry::WebView, service: WebService) -> Result<(), String> {
    use webview2_com::{take_pwstr, NewWindowRequestedEventHandler};
    use windows::core::{HSTRING, PWSTR};
    use wry::WebViewExtWindows;

    let controller = webview.controller();
    let core_webview2 = unsafe { controller.CoreWebView2() }
        .map_err(|error| format!("Не удалось получить CoreWebView2: {error}"))?;

    let handler = NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // Сначала всегда запрещаем отдельное системное окно: даже ошибка чтения
        // адреса не должна приводить к появлению нового окна Chromium.
        let _ = unsafe { args.SetHandled(true) };
        let mut raw_uri = PWSTR::null();
        if unsafe { args.Uri(&mut raw_uri) }.is_err() {
            return Ok(());
        }
        let uri = take_pwstr(raw_uri);
        // Страницы удаления/приветствия расширений и ссылки чужих доменов
        // блокируем; обычные внешние ссылки не открываем в новых окнах.
        if is_blocked_popup_url(&uri) || !is_main_player_url(service, &uri) {
            return Ok(());
        }
        // Ссылку самого сервиса, запрошенную через target=_blank или window.open,
        // открываем в текущем встроенном плеере вместо нового окна Chromium.
        if let Some(sender) = sender {
            let _ = unsafe { sender.Navigate(&HSTRING::from(uri)) };
        }
        Ok(())
    }));
    // Тип токена регистрации выводится из сигнатуры add_NewWindowRequested.
    let mut token = Default::default();
    unsafe { core_webview2.add_NewWindowRequested(&handler, &mut token) }.map_err(|error| {
        format!("Не удалось установить обработчик новых окон WebView2: {error}")
    })?;
    Ok(())
}

/// Ищет директорию с `manifest.json` внутри распакованного расширения.
/// Обычно манифест лежит в корне, но архив может содержать одну обёрточную подпапку.
fn find_extension_dir(dir: &Path, depth: usize) -> Option<PathBuf> {
    if dir.join("manifest.json").is_file() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if let Some(found) = find_extension_dir(&entry.path(), depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

/// Рекурсивно обезвреживает вызовы `setUninstallURL` в JS-файлах распакованного
/// расширения: при выключении VK Styles расширение больше не сможет открыть
/// прощальную страницу `vk.ru/@2style-uninstall`.
fn neutralize_uninstall_urls(dir: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|error| {
        format!(
            "Не удалось прочитать каталог распакованного расширения «{}»: {error}",
            dir.display()
        )
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            neutralize_uninstall_urls(&path)?;
            continue;
        }
        if !file_type.is_file()
            || !path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("js"))
        {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            format!(
                "Не удалось прочитать JS-файл расширения «{}»: {error}",
                path.display()
            )
        })?;
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains("setUninstallURL") {
            continue;
        }
        // Заменяем сам вызов на пустую функцию-заглушку, сохраняя корректный JS.
        let patched = text
            .replace("chrome.runtime.setUninstallURL", "(() => {})")
            .replace("browser.runtime.setUninstallURL", "(() => {})");
        // Если точных выражений для замены не нашлось, файл не трогаем.
        if patched.as_str() == text.as_ref() {
            continue;
        }
        std::fs::write(&path, patched.as_bytes()).map_err(|error| {
            format!(
                "Не удалось перезаписать JS-файл расширения «{}»: {error}",
                path.display()
            )
        })?;
    }
    Ok(())
}

/// Распаковывает встроенный архив расширения в `%TEMP%\sib-mrs-extensions\<name>`,
/// если манифест ещё не распакован, и возвращает путь к каталогу с `manifest.json`.
fn ensure_extension_extracted(name: &str, zip_bytes: &[u8]) -> Result<PathBuf, String> {
    if name.is_empty()
        || name
            .chars()
            .any(|character| !character.is_ascii_alphanumeric() && character != '-' && character != '_')
    {
        return Err(format!("Недопустимое имя расширения: {name}"));
    }
    let root = std::env::temp_dir()
        .join("sib-mrs-extensions")
        .join(name);
    if let Some(manifest_dir) = find_extension_dir(&root, 4) {
        // Патчим и ранее распакованную копию, чтобы заглушка применилась
        // без ручной очистки кэша расширений.
        neutralize_uninstall_urls(&manifest_dir)?;
        return Ok(manifest_dir);
    }
    // Повреждённую или устаревшую распаковку пересоздаём с нуля.
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|error| {
            format!(
                "Не удалось очистить старую распаковку расширения «{name}»: {error}"
            )
        })?;
    }
    std::fs::create_dir_all(&root).map_err(|error| {
        format!(
            "Не удалось создать каталог для расширения «{name}» ({}): {error}",
            root.display()
        )
    })?;
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|error| format!("Не удалось открыть архив расширения «{name}»: {error}"))?;
    archive
        .extract(&root)
        .map_err(|error| format!("Не удалось распаковать расширение «{name}»: {error}"))?;
    let manifest_dir = find_extension_dir(&root, 4)
        .ok_or_else(|| format!("В архиве расширения «{name}» не найден manifest.json."))?;
    // После распаковки нейтрализуем setUninstallURL во всех JS-файлах расширения.
    neutralize_uninstall_urls(&manifest_dir)?;
    Ok(manifest_dir)
}

/// Включает поддержку расширений Chromium и подключает только включённые
/// в настройках встроенные расширения к профилю WebView2 активного сервиса.
#[cfg(target_os = "windows")]
fn load_bundled_extensions(
    webview: &wry::WebView,
    service: WebService,
    enable_adguard: bool,
    enable_vkstyles: bool,
) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Profile7, ICoreWebView2_13,
    };
    use webview2_com::{
        BrowserExtensionRemoveCompletedHandler, ProfileAddBrowserExtensionCompletedHandler,
        ProfileGetBrowserExtensionsCompletedHandler,
    };
    use windows::core::{HSTRING, Interface, PWSTR};
    use wry::WebViewExtWindows;

    let mut extensions: Vec<(&str, &[u8])> = Vec::new();
    if enable_adguard {
        extensions.push(("adguard", ADGUARD_ZIP));
    }
    // VK Styles предназначен только для оформления VK Музыки.
    if enable_vkstyles && service == WebService::Vk {
        extensions.push(("vkstyles", VKSTYLES_ZIP));
    }

    let controller = webview.controller();
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|error| format!("Не удалось получить CoreWebView2: {error}"))?;
    let profile = core
        .cast::<ICoreWebView2_13>()
        .and_then(|core| unsafe { core.Profile() })
        .and_then(|profile| profile.cast::<ICoreWebView2Profile7>())
        .map_err(|error| format!("WebView2 не поддерживает расширения браузера: {error}"))?;

    // Профиль WebView2 хранит ранее установленные расширения между запусками.
    // Удаляем отключённые в настройках расширения, иначе они продолжат работать.
    let get_handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
        move |result, list| {
            if let Err(error) = result {
                eprintln!("WEB_PLAYER_ERR:не удалось получить список расширений: {error}");
                return Ok(());
            }
            let Some(list) = list else {
                return Ok(());
            };
            let mut count = 0u32;
            if let Err(error) = unsafe { list.Count(&mut count) } {
                eprintln!("WEB_PLAYER_ERR:не удалось определить число расширений: {error}");
                return Ok(());
            }
            for index in 0..count {
                let extension = match unsafe { list.GetValueAtIndex(index) } {
                    Ok(extension) => extension,
                    Err(error) => {
                        eprintln!("WEB_PLAYER_ERR:не удалось прочитать расширение: {error}");
                        continue;
                    }
                };
                let mut raw_name = PWSTR::null();
                if let Err(error) = unsafe { extension.Name(&mut raw_name) } {
                    eprintln!("WEB_PLAYER_ERR:не удалось получить имя расширения: {error}");
                    continue;
                }
                let name = webview2_com::take_pwstr(raw_name);
                // Имена из манифестов могут различаться регистром и пробелами.
                let compact: String = name
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
                    .flat_map(char::to_lowercase)
                    .collect();
                let remove_adguard = compact.contains("adguard") && !enable_adguard;
                let remove_vkstyles = compact.contains("vkstyles") && !enable_vkstyles;
                if !remove_adguard && !remove_vkstyles {
                    continue;
                }
                let extension_name = name.clone();
                let remove_handler =
                    BrowserExtensionRemoveCompletedHandler::create(Box::new(move |result| {
                        if let Err(error) = result {
                            eprintln!(
                                "WEB_PLAYER_ERR:не удалось удалить расширение «{extension_name}»: {error}"
                            );
                        }
                        Ok(())
                    }));
                // В webview2-com 0.33 этот асинхронный метод называется Remove.
                if let Err(error) = unsafe { extension.Remove(&remove_handler) } {
                    eprintln!(
                        "WEB_PLAYER_ERR:не удалось запустить удаление расширения «{name}»: {error}"
                    );
                }
            }
            Ok(())
        },
    ));
    if let Err(error) = unsafe { profile.GetBrowserExtensions(&get_handler) } {
        // Ошибка очистки не должна мешать открытию веб-плеера.
        eprintln!("WEB_PLAYER_ERR:не удалось запросить список расширений: {error}");
    }

    for (name, bytes) in extensions {
        let extension_dir = ensure_extension_extracted(name, bytes)?;
        let path = HSTRING::from(extension_dir.as_path());
        let extension_name = name.to_string();
        let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
            move |result, _extension| {
                if let Err(error) = result {
                    // Ошибка загрузки не должна ронять уже открытый веб-плеер.
                    eprintln!(
                        "WEB_PLAYER_ERR:не удалось подключить расширение «{extension_name}»: {error}"
                    );
                }
                Ok(())
            },
        ));
        // В webview2-com 0.33 этот асинхронный метод называется AddBrowserExtension.
        unsafe { profile.AddBrowserExtension(&path, &handler) }.map_err(|error| {
            format!(
                "Не удалось загрузить расширение «{name}» из {}: {error}",
                extension_dir.display()
            )
        })?;
    }
    Ok(())
}

/// Возвращает масштаб DPI окна (`GetDpiForWindow / 96`) для перевода
/// физических пикселей в логические при расчёте масштаба страницы.
#[cfg(target_os = "windows")]
fn window_dpi_scale(hwnd: isize) -> f32 {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
    }

    // Безопасность: hwnd принадлежит живому окну владельца.
    let dpi = unsafe { GetDpiForWindow(hwnd as *mut c_void) };
    if dpi >= 48 {
        dpi as f32 / 96.0
    } else {
        1.0
    }
}

/// Растягивает внутренний документ WebView2 на всю площадь дочернего окна
/// и подбирает масштаб страницы, чтобы сайты с шириной вёрстки ~1080 px
/// помещались в узком окне без горизонтальных ползунков.
#[cfg(target_os = "windows")]
fn apply_webview_bounds(webview: &wry::WebView, owner_hwnd: isize, width: f64, height: f64) {
    let pixel_width = width.round().max(1.0) as u32;
    let pixel_height = height.round().max(1.0) as u32;
    let _ = webview.set_bounds(wry::Rect {
        position: wry::dpi::PhysicalPosition::new(0, 0).into(),
        size: wry::dpi::PhysicalSize::new(pixel_width, pixel_height).into(),
    });

    let scale = window_dpi_scale(owner_hwnd).max(0.25);
    let logical_width = width as f32 / scale;
    let zoom = if logical_width < 1080.0 {
        (logical_width / 1080.0).clamp(0.65, 1.0)
    } else {
        1.0
    };
    if let Err(error) = webview.zoom(f64::from(zoom)) {
        println!("ERR:не удалось применить масштаб страницы: {error}");
        let _ = std::io::stdout().flush();
    }
}

/// Перемещает и изменяет размер дочернего окна WebView2 напрямую через
/// `SetWindowPos` в физических пикселях и синхронизирует внутренние границы.
#[cfg(target_os = "windows")]
fn apply_web_player_bounds(
    window: &tao::window::Window,
    webview: &wry::WebView,
    owner_hwnd: isize,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    use std::ffi::c_void;
    use tao::platform::windows::WindowExtWindows;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(
            hwnd: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    const HWND_TOP: *mut c_void = std::ptr::null_mut();
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;

    let pixel_x = x.round() as i32;
    let pixel_y = y.round() as i32;
    let pixel_width = width.round().max(1.0) as i32;
    let pixel_height = height.round().max(1.0) as i32;
    let window_hwnd = window.hwnd() as *mut c_void;
    // Безопасность: window_hwnd принадлежит живому окну tao, координаты
    // и размеры конечны и проверены при разборе BOUNDS.
    unsafe {
        SetWindowPos(
            window_hwnd,
            HWND_TOP,
            pixel_x,
            pixel_y,
            pixel_width,
            pixel_height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    apply_webview_bounds(
        webview,
        owner_hwnd,
        f64::from(pixel_width),
        f64::from(pixel_height),
    );
}

/// Создаёт безрамочное дочернее окно `tao`, привязанное к главному окну SiB-MRS,
/// и размещает в нём WebView2. Окно-владелец гарантирует, что браузер всегда
/// находится поверх окна iced и не появляется отдельно на панели задач.
#[cfg(target_os = "windows")]
fn run_browser_window(
    service: WebService,
    url: &str,
    hwnd: isize,
    bounds: WebBounds,
    enable_adguard: bool,
    enable_vkstyles: bool,
) -> Result<(), String> {
    use std::collections::VecDeque;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use tao::dpi::{PhysicalPosition, PhysicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::platform::windows::WindowBuilderExtWindows;
    use tao::window::WindowBuilder;
    use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

    let mut event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title(service.window_title())
        .with_decorations(false)
        .with_resizable(false)
        .with_skip_taskbar(true)
        .with_owner_window(hwnd)
        // Размеры и позиция задаются в физических пикселях, чтобы Windows
        // не применяла повторное DPI-масштабирование к дочернему окну WebView2.
        .with_inner_size(PhysicalSize::new(
            bounds.width.round().max(1.0) as u32,
            bounds.height.round().max(1.0) as u32,
        ))
        .build(&event_loop)
        .map_err(|error| format!("Не удалось создать окно веб-плеера: {error}"))?;
    window.set_outer_position(PhysicalPosition::new(
        bounds.x.round() as i32,
        bounds.y.round() as i32,
    ));

    // Команды родителя складываются в очередь из потока stdin, а цикл событий
    // tao просыпается по таймеру и применяет их в главном потоке окна.
    let commands: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stdin_commands = Arc::clone(&commands);
    std::thread::Builder::new()
        .name("web-player-stdin".to_string())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let command = line.trim().to_string();
                if command.is_empty() {
                    continue;
                }
                let is_close = command == "CLOSE";
                let pushed = match stdin_commands.lock() {
                    Ok(mut queue) => {
                        queue.push_back(command);
                        true
                    }
                    Err(_) => false,
                };
                if !pushed || is_close {
                    break;
                }
            }
            // Родитель закрыл stdin или запросил закрытие окна.
            if let Ok(mut queue) = stdin_commands.lock() {
                queue.push_back("CLOSE".to_string());
            }
        })
        .map_err(|error| format!("Не удалось запустить поток команд веб-плеера: {error}"))?;

    // Постоянный профиль WebView2: вход в сервис выполняется один раз,
    // куки и localStorage сохраняются в `%TEMP%\sib-mrs-<сервис>-web`.
    let profile_dir = std::env::temp_dir().join(service.profile_dir_name());
    let mut web_context = WebContext::new(Some(profile_dir));

    // Пользовательский CSS из themes/custom_web.css внедряется до загрузки
    // страницы в тег <style id="sib-mrs-custom-css">. Файл читается заново
    // при каждом запуске подпроцесса, а живые правки приходят командой CSS:<base64>.
    let custom_css_script = custom_css_init_script(&read_custom_web_css());

    // Явно задаём состояние подсистемы расширений: при обоих выключенных
    // тумблерах WebView2 получает SetAreBrowserExtensionsEnabled(false).
    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_url(url)
        .with_background_color((11, 11, 13, 255))
        .with_initialization_script(POPUP_GUARD_SCRIPT)
        .with_initialization_script(ANTI_AD_SCRIPT)
        .with_initialization_script(&custom_css_script)
        // Закрываем всплывающие окна AdGuard и служебные страницы расширений
        // (включая vk.ru/@2style-uninstall) без открытия новых окон.
        // false в обработчике окна означает SetHandled(true) для NewWindowRequested,
        // false в навигационном обработчике запрещает сам переход.
        .with_new_window_req_handler(|target| !is_blocked_popup_url(&target))
        .with_navigation_handler(|target| !is_blocked_popup_url(&target))
        .with_browser_extensions_enabled(enable_adguard || enable_vkstyles)
        .build(&window)
        .map_err(|error| format!("Не удалось создать встроенный WebView2: {error}"))?;

    // Нативно перехватываем новые окна WebView2 до загрузки расширений,
    // чтобы ни одно всплывающее окно не успело открыться.
    install_new_window_handler(&webview, service)?;

    // Удаляем выключенные расширения из профиля и подключаем только включённые.
    load_bundled_extensions(&webview, service, enable_adguard, enable_vkstyles)?;

    // Сразу синхронизируем внутреннюю область WebView2 и масштаб страницы
    // с начальными физическими размерами дочернего окна.
    apply_web_player_bounds(
        &window,
        &webview,
        hwnd,
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
    );

    let mut last_reported_url = String::new();
    let mut last_url_check = Instant::now();

    event_loop.run_return(|event, _, control_flow| {
        // Короткий период пробуждения: плавно применяем BOUNDS и VISIBLE.
        *control_flow = ControlFlow::WaitUntil(Instant::now() + PUMP_INTERVAL);

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                // При любом изменении размера окна растягиваем документ WebView2
                // на всю площадь и пересчитываем адаптивный масштаб страницы.
                apply_webview_bounds(
                    &webview,
                    hwnd,
                    f64::from(size.width),
                    f64::from(size.height),
                );
            }
            Event::MainEventsCleared => {
                // Забираем накопленные команды родителя и применяем в главном потоке.
                let pending: Vec<String> = match commands.lock() {
                    Ok(mut queue) => queue.drain(..).collect(),
                    Err(_) => Vec::new(),
                };
                for command in pending {
                    match command.as_str() {
                        "NAV_BACK" => {
                            let _ = webview.evaluate_script("history.back()");
                        }
                        "NAV_FORWARD" => {
                            let _ = webview.evaluate_script("history.forward()");
                        }
                        "RELOAD" => {
                            let _ = webview.evaluate_script("location.reload()");
                        }
                        "CLOSE" => {
                            *control_flow = ControlFlow::Exit;
                            break;
                        }
                        other => {
                            if let Some(raw) = other.strip_prefix("BOUNDS:") {
                                match WebBounds::parse(raw) {
                                    Ok(next) => {
                                        // Применяем физические координаты напрямую через WinAPI,
                                        // чтобы исключить погрешности tao при DPI-масштабировании.
                                        apply_web_player_bounds(
                                            &window,
                                            &webview,
                                            hwnd,
                                            next.x,
                                            next.y,
                                            next.width,
                                            next.height,
                                        );
                                    }
                                    Err(error) => {
                                        println!("ERR:{error}");
                                        let _ = std::io::stdout().flush();
                                    }
                                }
                            } else if let Some(raw) = other.strip_prefix("VISIBLE:") {
                                match raw.trim() {
                                    "true" => window.set_visible(true),
                                    "false" => window.set_visible(false),
                                    _ => {
                                        println!("ERR:некорректное значение видимости веб-плеера");
                                        let _ = std::io::stdout().flush();
                                    }
                                }
                            } else if let Some(raw) = other.strip_prefix("GOTO:") {
                                match service.normalize_url(raw) {
                                    Ok(target) => {
                                        if let Err(error) = webview.load_url(&target) {
                                            println!("ERR:не удалось открыть адрес: {error}");
                                            let _ = std::io::stdout().flush();
                                        }
                                    }
                                    Err(error) => {
                                        println!("ERR:{error}");
                                        let _ = std::io::stdout().flush();
                                    }
                                }
                            } else if let Some(raw) = other.strip_prefix("CSS:") {
                                // Живое обновление пользовательского CSS без перезагрузки страницы.
                                let decoded = BASE64
                                    .decode(raw.trim())
                                    .ok()
                                    .and_then(|bytes| String::from_utf8(bytes).ok());
                                match decoded {
                                    Some(css) => {
                                        let script = custom_css_update_script(&css);
                                        if let Err(error) = webview.evaluate_script(&script) {
                                            // Не отправляем ERR в stdout: ошибка применения CSS не
                                            // должна показываться пользователю как сбой плеера.
                                            eprintln!(
                                                "Не удалось применить пользовательский CSS: {error}"
                                            );
                                        }
                                    }
                                    None => {
                                        eprintln!("Некорректные данные пользовательского CSS");
                                    }
                                }
                            }
                        }
                    }
                }

                if last_url_check.elapsed() < POLL_INTERVAL {
                    return;
                }
                last_url_check = Instant::now();
                if let Ok(current) = webview.url() {
                    let navigable =
                        current.starts_with("https://") || current.starts_with("http://");
                    if navigable && current != last_reported_url {
                        last_reported_url = current.clone();
                        println!("URL:{current}");
                        let _ = std::io::stdout().flush();
                    }
                }
            }
            _ => {}
        }
    });

    // Явно освобождаем WebView2, окно и контекст профиля до выхода из процесса.
    drop(webview);
    drop(window);
    drop(web_context);
    Ok(())
}
