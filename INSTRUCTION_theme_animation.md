# Инструкция: плавная анимация смены оформления в SiB-MRS (iced 0.13)

Документ полностью описывает задачу и решение, чтобы другая нейросеть (или разработчик) смогла
воспроизвести те же изменения в исходном репозитории с нуля.

---

## 1. Цель

В музыкальном плеере **SiB-MRS** (Rust, GUI на `iced 0.13`, аудио на `rodio`) при выборе темы,
акцентного цвета, переключении эффекта окна «Обычный»/«Градиент», а также при hot-reload тем
интерфейс должен **плавно** менять цвета, а не переключать их мгновенно:

- плавно перетекают **все цвета палитры**: фон (`bg`), панели (`surface`), основной текст (`text`),
  приглушённый текст (`muted`), акцент (`accent`), границы (`border`, `border_color`),
  а также альфа-канал подложек (`window_opacity`);
- плавно перетекают **цвета фонового градиента** (3 стопа: свечение → середина → глубина);
- при переключении эффекта окна градиент **плавно проявляется / растворяется**, а панели
  одновременно меняют прозрачность;
- длительность ≈ 0.4 с (в эталоне **420 мс**), easing — ease-in-out (`smoothstep`);
- **быстрые клики подряд**: новая анимация стартует с текущего промежуточного кадра, без рывка;
- кадры запрашиваются у окна (`iced::window::frames()`) **только пока анимация активна** —
  в состоянии покоя подписка снята, лишней нагрузки на CPU нет;
- звук (rodio), WebView2, логика библиотеки не затрагиваются;
- архитектура — чистая Elm-архитектура iced (Model → Message → update → view → subscription).

---

## 2. Исходные данные

- Репозиторий: `https://github.com/Stengllozzz/SiB-MRS` (ветка `main`, релиз v1.0.0, коммит `37a2eef0`).
- Почти все изменения — в одном файле **`src/ui/mod.rs`** (в оригинале ~6089 строк).
- `Cargo.toml`: `iced = { version = "0.13", features = ["tokio", "svg", "image", "advanced", "canvas", ...] }`
  (фактически скачиваются `iced 0.13.1`, `iced_runtime 0.13.2`, `iced_wgpu 0.13.5`).
- Новые зависимости **не добавляются**.
- В проекте нет юнит-тестов; проверка — `cargo check` / `cargo build --release` + ручной/визуальный тест.

### Что уже есть в оригинале (на что опирается решение)

| Сущность в `src/ui/mod.rs` | Назначение |
|---|---|
| `struct Palette` (~строка 144) | Все цвета и параметры темы: `bg, surface, text, muted, accent, border, border_color, border_width, radius, font_size, density, glass: bool`. `Palette::from_theme(theme, custom_accent, density)` строит палитру; `is_light()` = `relative_luminance(bg) > 0.5`; `glass` включает полупрозрачные панели и «стеклянные» рамки. |
| `fn mix(a, b, t)` | Линейная интерполяция `iced::Color` (включая альфу). |
| `fn opaque(color)` | Тот же цвет с `a = 1.0`. |
| `fn smoothstep(t)` | Ease-in-out сглаживание `t ∈ [0,1]`. |
| `fn glass_gradient(p: Palette) -> Gradient` (в конце файла, ~строка 6010) | Старая мгновенная сборка диагонального `Gradient::Linear` (angle 0.7, offsets 0.0 / 0.42 / 1.0). **Будет удалена**, её логика переезжает в `GradientColors::from_palette` + `GradientFrame::to_gradient`. |
| `struct HexPaletteAnim` + `Message::HexPaletteAnimTick` | Образец существующей анимации в проекте (палитра цветов). Можно ориентироваться на стиль. |
| `struct App` | Модель приложения. |
| `App::palette(&self) -> Palette` | В оригинале каждый раз собирает палитру из `self.config`/`self.themes`; в режиме glass выставляет `palette.glass = true`, `bg.a = surface.a = window_opacity()`. Используется в `App::style()` и в начале `App::view()`. |
| `App::style(&self, ...)` | `iced::application(...).style(App::style)`: возвращает `background_color: opaque(p.bg)`, `text_color: p.text`. |
| `App::view(&self)` | В начале `let p = self.palette();`; в конце строит `root_style`: при `window_effect == WINDOW_EFFECT_GLASS` — `Background::Gradient(glass_gradient(p))`, иначе `Background::Color(opaque(p.bg))`. |
| `App::subscription(&self)` | Набор `Subscription<Message>` (таймеры, события окна, hot-reload тем и т.д.). |
| `App::update(&mut self, Message)` | Обработка сообщений. |
| `App::reload_themes()` | Перечитывает `themes/*.toml` (hot-reload), при необходимости меняет `config.theme` на fallback. |
| Константы путей | `CONFIG_PATH = "config.toml"`, `THEMES_DIR = "themes"` — **относительно рабочей директории процесса**. |
| `WINDOW_EFFECT_GLASS = "glass"`, `WINDOW_EFFECT_NONE = "none"` | Константы в `src/config.rs`. |

### Сообщения, меняющие оформление (все точки входа)

1. `Message::SelectTheme(name)` — выбор темы в настройках.
2. `Message::SelectAccent(accent)` — клик по пресету акцента, «По теме», гекс-палитра.
3. `Message::ApplyCustomAccent` — применение ручного HEX (две ветки: пустое значение → `None`, валидный цвет → `Some`).
4. `Message::SelectWindowEffect(effect)` — переключатель «Обычный» / «Градиент».
5. `Message::SelectUiDensity(density)` — плотность интерфейса (влияет на `font_size`, `density`, отступы; цвета не меняются).
6. `Message::WindowOpacityChanged(opacity)` — ползунок прозрачности подложки (только в режиме glass; должен применяться мгновенно).
7. `Message::ReloadConfig` — перечитывание `config.toml`.
8. `reload_themes()` (вызывается из `Message::ThemesChanged` по hot-reload `themes/`).

Других мест, меняющих `config.theme`, `config.custom_accent`, `config.window_effect`,
`config.window_opacity`, `config.ui_density` или `self.themes`, в коде нет.

---

## 3. Архитектура решения (кратко)

1. **`Palette`** получает `PartialEq`, метод `lerp(self, other, t)` (интерполируются только цвета;
   `border_width`, `radius`, `font_size`, `density` берутся из целевой палитры сразу) и
   `colors_eq(&self, other)` (сравнение только цветов).
2. **`GradientColors`** — три опорных цвета (`glow`, `middle`, `deep`) + `from_palette(Palette)` (бывшая
   логика `glass_gradient`, но без создания `Gradient`) + `lerp`.
   **`GradientFrame`** — `{ colors: GradientColors, opacity: f32 }`, методы `hidden()`, `lerp(self, other, t)`,
   `to_gradient(self) -> Gradient` (умножает альфу стопов на `opacity.clamp(0,1)`).
3. **`ThemeAnim`** — единая активная анимация:
   `{ from_palette: Palette, to_palette: Palette, from_gradient: GradientFrame, to_gradient: GradientFrame, started_at: std::time::Instant }`.
   Методы: `progress(now)` (0..1 за `THEME_ANIM_DURATION`), `eased_progress(now) = smoothstep(progress)`,
   `palette_at(now)`, `gradient_at(now)`, `is_finished(now)`.
4. **Состояние `App`**:
   - `theme_anim: Option<ThemeAnim>` — активная анимация (`None` в покое);
   - `palette_shown: Palette` — последняя показанная палитра (точка старта следующего перехода и значение в покое);
   - `gradient_shown: GradientFrame` — последний показанный кадр градиента.
5. **`sync_theme_transition(&mut self)`** — вызвать после любого изменения оформления:
   - считает целевую палитру и целевой кадр градиента;
   - если активная анимация уже ведёт к этой же цели — ничего не делает (кроме фиксации, если она уже завершена);
   - стартовая точка = `palette_at(now)` / `gradient_frame_at(now)` — при активной анимации это
     **текущий промежуточный кадр** (плавное прерывание);
   - если цвета и градиент уже совпадают с целью (например, изменилась только плотность) — мгновенно
     фиксирует новую палитру без анимации;
   - иначе запускает `ThemeAnim` с `started_at = now`.
6. **`window::frames()`** в `subscription()` добавляется **только если `self.theme_anim.is_some()`**.
   Каждый кадр приходит как `Message::ThemeAnimTick`; в `update` на каждом тике обновляются
   `palette_shown` / `gradient_shown` (или анимация завершается и фиксирует `to_*`, после чего подписка
   автоматически исчезает).
7. **`view()`** и **`App::style()`** берут палитру через `palette_at(now)` / `palette()` (анимированную),
   `view()` дополнительно берёт `gradient_frame_at(now)` и `glass_layer_visible_at(now)`.
   Так как все дочерние элементы получают уже интерполированную `Palette` (`p`), плавно меняются
   текст, панели, кнопки, границы, акцент и т.д. — без правки каждой функции отрисовки.
8. **Видимость слоя «Стекло»**: `glass_layer_visible_at(now) = glass_target() || gradient_frame_at(now).opacity > 0.0`.
   - `glass_target() = self.config.window_effect == WINDOW_EFFECT_GLASS`;
   - при выключении эффекта целевая непрозрачность градиента = 0, но слой остаётся видимым
     (панели полупрозрачны, рисуется градиент), пока его opacity > 0 — затем кадр фиксируется,
     `theme_anim = None`, и интерфейс становится обычным.
9. **Почему градиент интерполируется отдельными кадрами `GradientFrame`, а не выводится из промежуточной
   палитры**: `GradientColors::from_palette` использует ветвление по `is_light()` (при переходе
   тёмная↔светлая тема яркость `bg` пересекает порог 0.5, и формулы `deep`/`glow`/`middle` меняются
   скачком). Поэтому старый и новый кадры считаются от соответствующих палитр, а между собой
   линейно интерполируются.
10. **В обычном режиме (не glass)** цвета палитры тоже анимируются (фон, панели, текст), а градиент
    остаётся невидимым (opacity 0 → 0). Старое условие «пропускать анимацию, если обе непрозрачности 0»
    не используется.
11. **Время**: `iced::window::frames()` выдаёт `web_time::Instant` (реэкспорт `iced_core`), несовместимый
    с `std::time::Instant`. Поэтому в подписке время отбрасывается: `.map(|_| Message::ThemeAnimTick)`,
    а в `update` берётся `std::time::Instant::now()`.
12. **Прозрачность подложки** (`WindowOpacityChanged`) применяется мгновенно (`apply_theme_immediately`),
    чтобы ползунок не отставал. **Плотность** (`SelectUiDensity`) вызывает `sync_theme_transition()`,
    но благодаря проверке `colors_eq` анимация не запускается — обновляются только числовые поля.
13. **`App::new()`**: после создания `app` выставляются `app.palette_shown = app.target_palette()` и
    `app.gradient_shown = app.target_gradient_frame()` — при старте никакой анимации нет.

---

## 4. Пошаговые правки в `src/ui/mod.rs`

> Номера строк — ориентир по оригинальному файлу v1.0.0; после вставок они сдвигаются, поэтому
> ищите по приведённым именам/фрагментам. Весь код ниже — итоговый, его можно вставлять как есть.

### Шаг 1. `Palette`: `PartialEq` + `lerp` + `colors_eq`

Заменить `#[derive(Debug, Clone, Copy)]` у `struct Palette` на `#[derive(Debug, Clone, Copy, PartialEq)]`
и добавить в `impl Palette` (например, сразу после `from_theme`) методы:

```rust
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
```

### Шаг 2. Константа, типы градиента и `ThemeAnim`

Вставить после `impl HexPaletteAnim { ... }` (перед `enum BannerKind`):

```rust
/// Длительность плавной смены палитры (фон, панели, текст, акцент, границы)
/// и цветов градиента при выборе темы, акцента или переключении эффекта окна.
const THEME_ANIM_DURATION: Duration = Duration::from_millis(420);

/// Три опорных цвета фонового градиента (свечение, середина и глубина).
#[derive(Debug, Clone, Copy, PartialEq)]
struct GradientColors {
    /// Верхний левый угол: мягкое свечение акцентного цвета.
    glow: Color,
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
            // Диагональный угол: градиент идёт от верхнего левого угла к нижнему правому.
            angle: 0.7_f32.into(),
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
```

### Шаг 3. Удалить старую функцию `glass_gradient`

В конце файла (перед `fn sidebar_style`) удалить целиком:

```rust
fn glass_gradient(p: Palette) -> Gradient { ... }
```

Её формулы уже перенесены в `GradientColors::from_palette` и `GradientFrame::to_gradient`,
иначе будет предупреждение `dead_code`. Импорты `use iced::gradient::{ColorStop, Linear};` и
`Gradient` остаются нужны. Импорт `window` (`use iced::window;` или аналог) уже есть в файле —
используется для `window::close_requests()`.

### Шаг 4. `Message`

Рядом с `HexPaletteAnimTick` добавить вариант:

```rust
    /// Кадр анимации смены оформления: цвета палитры и градиент (запрашивается у окна).
    ThemeAnimTick,
```

### Шаг 5. Поля `App`

После `hex_palette_anim: Option<HexPaletteAnim>,` добавить:

```rust
    /// Активная анимация смены оформления: палитра и градиент (`None` в покое).
    theme_anim: Option<ThemeAnim>,
    /// Последняя показанная палитра — стартовая точка для следующего перехода.
    palette_shown: Palette,
    /// Последний показанный кадр градиента — стартовая точка для следующего перехода.
    gradient_shown: GradientFrame,
```

### Шаг 6. `App::new()`

В списке инициализации структуры (рядом с `hex_palette_anim: None,`) добавить:

```rust
            theme_anim: None,
            // Временные значения: сразу после сборки заменяются палитрой из конфига.
            palette_shown: Palette::from_theme(&ThemeConfig::default(), None, 1.0),
            gradient_shown: GradientFrame::hidden(),
```

А сразу после `};` (перед `app.poll_audio();`) добавить:

```rust
        // Начальные палитра и градиент сразу соответствуют теме из конфига (без анимации).
        app.palette_shown = app.target_palette();
        app.gradient_shown = app.target_gradient_frame();
```

### Шаг 7. `App::subscription()`

В конце `subscription()` (после блока `hex_palette_anim`, перед `Subscription::batch(subscriptions)`):

```rust
        // Плавная смена оформления (палитра и градиент): кадры берём у окна
        // (частота обновления экрана) только пока идёт анимация — в покое
        // подписка не создаётся и процессор не нагружается.
        if self.theme_anim.is_some() {
            subscriptions.push(window::frames().map(|_| Message::ThemeAnimTick));
        }
```

### Шаг 8. `App::update()`

**8.1.** Расставить вызовы `self.sync_theme_transition();`:

- `Message::SelectTheme`: после `self.save_config();` (внутри `if self.themes.contains_key(&name)`).
- `Message::SelectAccent`: после `self.save_config();`.
- `Message::ApplyCustomAccent`: в ветке `if value.is_empty()` — после `self.save_config();`;
  в ветке `else if let Some(color) = normalize_hex_color(value)` — после `self.save_config();`.
- `Message::SelectUiDensity`: после `self.save_config();` (до `self.dismiss_banner();`).
- `Message::SelectWindowEffect`: после `self.save_config();` (до `self.dismiss_banner();`).
- `Message::ReloadConfig`: после `self.config = config; self.accent_input = ...;` (до комментария
  «Если после перечитывания активный источник оказался выключен…»).
- в самом конце `App::reload_themes()` (после возможной замены `self.config.theme` на fallback и `save_config()`).

**8.2.** В `Message::WindowOpacityChanged` после `self.save_config();` добавить:

```rust
                    // Прозрачность подложки меняется мгновенно вслед за ползунком.
                    self.apply_theme_immediately();
```

**8.3.** Рядом с `Message::HexPaletteAnimTick` добавить обработчик:

```rust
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
```

### Шаг 9. Методы `App`: заменить `palette()` и добавить новые

В `impl App` найти старую `fn palette(&self) -> Palette { ... }` (она собирала палитру из
`self.config`/`self.themes` и проверяла `self.config.window_effect == WINDOW_EFFECT_GLASS`) и
**заменить её целиком** на блок методов ниже. Также поправить комментарий в конце `reload_themes()`.

```rust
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
```

`App::style()` менять не нужно: он уже вызывает `self.palette()`, который теперь возвращает
анимированную палитру (`background_color: opaque(p.bg)`, `text_color: p.text`).

### Шаг 10. `App::view()`

В начале `view()` заменить `let p = self.palette();` на:

```rust
        // Единая точка отсчёта для палитры и градиента на этот кадр: во время
        // анимации смены оформления обе величины берутся из промежуточного кадра.
        let now = Instant::now();
        let p = self.palette_at(now);
```

В блоке `root_style` заменить условие и получение градиента:

```rust
        // В обычном режиме корень заливается цветом темы, а в режиме «Стекло» —
        // плавным градиентом из цветов темы с акцентным свечением в углу.
        // Во время анимации и палитра, и кадр градиента интерполируются между
        // старым и новым состоянием (цвета текста, панелей и фона — тоже).
        let root_style = if self.glass_layer_visible_at(now) {
            let frame = self.gradient_frame_at(now);
            container::Style {
                background: Some(Background::Gradient(frame.to_gradient())),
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
```

Остальные вызовы (`view_settings(p)`, `view_library(p)`, `view_sidebar(p)`, `view_player(p)` и т.д.)
не меняются — они уже получают `p`, а значит все цвета текста, панелей, кнопок, границ и акцента
интерполируются автоматически.

### Шаг 11 (необязательно, косметика)

- В настройках подпись к переключателю эффекта окна можно заменить на
  `"Градиент плавно меняет цвета при смене темы или акцента"`.
- В `README.md` в разделе «Возможности» добавить пункт про плавную смену оформления
  (фон, панели, текст, акцент, границы и градиент; ease-in-out ≈ 0.4 с; кадры только во время анимации).

---

## 5. Грабли и типичные ошибки

1. **`web_time::Instant` vs `std::time::Instant`.** `window::frames()` возвращает `Subscription<Instant>`,
   где `Instant` — из `web_time` (реэкспорт `iced_core`). Нельзя сравнивать его с
   `std::time::Instant` из `ThemeAnim::started_at`. Решение: `.map(|_| Message::ThemeAnimTick)` и
   `std::time::Instant::now()` в `update`.
2. **`Palette` возвращается по значению.** `GradientColors::from_palette` принимает `Palette`, поэтому
   писать `GradientColors::from_palette(self.palette())` без `&` (иначе ошибка E0308).
3. **Не вызывать `self.palette()` / `palette_at` внутри `target_palette()`.** Целевая палитра строится
   напрямую из `config`/`themes`; иначе рекурсия/заимствование.
4. **`ThemeAnim` (`Option<ThemeAnim>`) должен быть `Copy`** (как и `Palette`, `GradientFrame`), чтобы в
   `update` можно было сделать `if let Some(anim) = self.theme_anim` и затем менять `self.*`. Если
   убрать `Copy`, придётся копировать/брать `anim` до мутации `self`.
5. **Не выводить цвета градиента из промежуточной палитры во время анимации.** Из-за ветвления
   `is_light()` в `GradientColors::from_palette` при переходе тёмная↔светлая тема `deep`, `glow`,
   `middle` скакнут в момент пересечения порога яркости. Нужны отдельные `from_gradient`/`to_gradient`.
6. **Не пропускать анимацию в обычном режиме по условию `opacity == 0 && opacity == 0`.** Иначе
   текст/фон/панели в обычном режиме будут переключаться мгновенно. Пропускать анимацию можно только
   когда `from_palette.colors_eq(&target_palette) && from_gradient == target_gradient`.
7. **`glass_layer_visible_at` должен учитывать `opacity > 0`.** Если завязать видимость только на
   `theme_anim.is_some()`, то в обычном режиме при анимации цветов включится glass-оформление
   (стеклянные рамки). Если завязать только на `glass_target()`, при выключении эффекта панели
   станут непрозрачными мгновенно, а градиент будет догорать поверх — визуальный рывок.
8. **`WindowOpacityChanged` нельзя пускать через `sync_theme_transition`.** Ползунок должен менять
   альфу мгновенно (`apply_theme_immediately`), иначе будет отставать на 420 мс.
9. **`SelectUiDensity` обязан вызывать `sync_theme_transition()`**, иначе `palette_shown` останется со
   старыми `font_size`/`density`/отступами. Благодаря `colors_eq` анимация не запускается.
10. **`App::new()` не должен запускать анимацию.** `palette_shown`/`gradient_shown` выставляются
    после создания `app` из `target_*`, `theme_anim = None`.
11. **Не использовать `iced::time::every(16 ms)` для этой анимации** (в проекте так сделано для
    баннера/палитры цветов, но по требованию здесь нужен `window::frames()` и только на время анимации).
12. **Не трогать аудио (`rodio`), WebView2, логику библиотеки.** Все изменения — только оформление.
13. **`App::style()`** обязан использовать анимированную `palette()` (он уже её вызывает), иначе
    `background_color` окна будет расходиться с фоном интерфейса во время смены темы.
14. **Первый кадр после смены темы.** `view()` и `App::style()` вызываются iced сразу после `update`,
    где уже запущен `theme_anim`, поэтому первый отрисованный кадр — стартовый (`from`) с прогрессом 0.

---

## 6. Сборка на Windows с нуля

Проверено на: Windows, Rust `1.101.0` (`stable-x86_64-pc-windows-msvc`), MSVC `14.44.35207`,
Windows SDK `10.0.26100`, 4 ядра / 16 ГБ RAM.

1. **Rust**: установить через `rustup` (toolchain по умолчанию — `stable-msvc`).
   При установке на другой диск задать `RUSTUP_HOME` и `CARGO_HOME` (например, `D:\rust\rustup`, `D:\rust\cargo`).
2. **Компилятор C/C++ и Windows SDK**: Visual Studio Build Tools 2022 с workload
   «Desktop development with C++» (`Microsoft.VisualStudio.Workload.VCTools --includeRecommended`).
   Нужны `cl.exe`, `link.exe`, `rc.exe` (resource compiler используется в `build.rs` через `winresource`).
   Пример тихой установки:
   ```
   winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --silent ^
     --accept-package-agreements --accept-source-agreements ^
     --override "--wait --quiet --norestart --nocache --installPath D:\VSBuildTools --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   ```
   Если `setup.exe install --installPath ... --add ...` завершается с кодом 87, вызывать установщик
   с явными параметрами продукта и канала:
   ```
   "C:\Program Files (x86)\Microsoft Visual Studio\Installer\setup.exe" install ^
     --productId Microsoft.VisualStudio.Product.BuildTools ^
     --channelId VisualStudio.17.Release ^
     --channelUri "https://aka.ms/vs/17/release/channel" ^
     --installPath "D:\VSBuildTools" ^
     --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended ^
     --quiet --norestart --nocache --locale en-US
   ```
   (именно этот вариант сработал в эталоне; `winget install ... --override` в нём зависал на загрузке
   установщика).
   При нехватке места на `C:` установщик VS качает пакеты в `C:\ProgramData\Microsoft\VisualStudio\Packages` —
   стоит заранее освободить место или чистить `%TEMP%`.
3. **Сборка** (из папки с `Cargo.toml`; пути и переменные — пример для тулчейна на `D:`):
   ```bat
   set RUSTUP_HOME=D:\rust\rustup
   set CARGO_HOME=D:\rust\cargo
   set CARGO_TARGET_DIR=D:\rust\target-sib
   set PATH=D:\rust\cargo\bin;%PATH%
   call D:\VSBuildTools\VC\Auxiliary\Build\vcvars64.bat
   cargo fetch --locked
   cargo check --locked
   cargo build --release --locked
   ```
   Результат: `D:\rust\target-sib\release\sib-mrs.exe` (~56–59 МБ). Первая сборка на 4 ядрах — ~9–10 минут
   (release-профиль: `opt-level = 3`, `lto = "thin"`, `strip = true`), повторная после правки только
   `src/ui/mod.rs` — ~5 минут (LTO-линковка). `cargo check` после первой проверки зависимостей — секунды.
4. Скопировать `sib-mrs.exe` в удобное место (в эталоне — в корень рабочей папки рядом с исходниками).

> Приложение использует **относительные пути** `config.toml` и `themes/` от рабочей директории
> процесса (`std::env::current_dir`). Для тестового запуска делать отдельную папку, например
> `D:\rust\sibtest\` с `sib-mrs.exe`, `config.toml` и `themes\` (взять из `C:\Users\Admin\Downloads\themes`
> или из репозитория), и запускать `Start-Process -FilePath ... -WorkingDirectory ...`.

Пример `config.toml` для теста (glass + тёмная тема, звук выключен, трей и Discord выключены):

```toml
theme = "dark"
player_position = "bottom"
show_sidebar = true
sidebar_mode = "full"
ui_density = "normal"
enabled_sources = ["local"]
track_format = "{artist} - {title}"
local_music_dir = 'D:\rust\sibtest\music'
last_source = "local"
minimize_to_tray = false
discord_rpc = false
enable_adguard = false
enable_vkstyles = false
web_bar_collapsed = false
volume = 0.0
window_effect = "glass"
window_opacity = 0.75
```

---

## 7. Чек-лист проверки

Автотестов в проекте нет; критерии приёмки:

1. `cargo check --locked` — без ошибок и предупреждений.
2. `cargo build --release --locked` — успешно, exe создан.
3. Запуск в отдельной папке: окно открывается, тема из конфига применяется сразу (без стартовой анимации).
4. **Смена темы** (Настройки → тема, например `dark` → `light` и обратно, или `nord`):
   - плавно (≈0.42 с, ease-in-out) меняются градиент, фон, панели, **цвет текста**, акцент, границы;
   - в обычном режиме (не glass) плавно меняются фон/панели/текст, градиента нет.
5. **Смена акцента** (пресеты, «По теме», HEX-поле, гекс-палитра): свечение градиента и акцентные
   элементы плавно перетекают.
6. **Быстрые клики подряд** (2–4 разные темы/акцента чаще чем раз в 0.4 с): нет вспышек и скачков,
   каждый новый переход стартует с текущего промежуточного состояния.
7. **Эффект окна «Обычный» ↔ «Градиент»**:
   - glass → none: градиент плавно растворяется (альфа стопов → 0), панели плавно становятся
     непрозрачными, по завершении слой glass выключается (стеклянные рамки сменяются обычными);
   - none → glass: градиент плавно проявляется, панели становятся полупрозрачными по `window_opacity`.
8. **Ползунок прозрачности** (только glass): изменения применяются мгновенно, без задержки/анимации.
9. **Плотность интерфейса**: размеры/шрифт применяются сразу, без 0.4-секундной задержки.
10. **Hot-reload темы**: сохранить изменение в `themes/<active>.toml` — цвета плавно перетекают к новым.
11. **Покой**: после завершения анимации `theme_anim == None`, подписка `window::frames()` отсутствует —
    процесс не перерисовывается постоянно (CPU в покое ≈ 0).
12. **Аудио**: воспроизведение/громкость/переключение треков не затронуты.

### Как проверять визуально / автоматизированно

- Удобно запускать тестовый экземпляр в отдельной папке и двигать окно в известную позицию
  (`SetWindowPos`, например `(40, 40)` + размер `1280×860`), тогда скриншот окна = прямоугольник
  экрана с этими координатами (рамка окна включается в `GetWindowRect`, и координаты пикселей
  скриншота = координаты экрана минус `Left/Top`).
- Клик по элементу: `SetCursorPos(left + sx, top + sy)` + `mouse_event` down/up, где `sx, sy` — координаты
  на скриншоте окна.
- Снимать серию кадров сразу после клика (например, 14–16 кадров каждые ~30 мс; `CopyFromScreen`
  на окне 1280×860 занимает ~5–55 мс). По кадрам видно монотонное изменение цвета (градиент в углу,
  текст, панели), а не мгновенный переход от старого к новому.
- **Важно:** GDI `CopyFromScreen` снимает то, что реально на экране. Перед серией кадров окно нужно
  вывести на передний план (`ShowWindow(SW_RESTORE)`, при необходимости `keybd_event(VK_MENU)` +
  `SetForegroundWindow`), иначе в кадры попадёт перекрывающее окно. `Process.MainWindowHandle` может
  указывать на служебное 16×16 окно (`Winit Thread Event Target`) — надёжнее перечислять окна процесса
  через `EnumWindows` и брать видимое окно с заголовком `SiB-MRS`.
- Если в этот же момент в приложении работает живой пользователь (двигает окно, кликает палитру), —
  автоматические клики/скриншоты лучше не запускать, чтобы не конфликтовать за мышь и позицию окна;
  подождать паузу (например, 8–10 с без изменения `config.toml`) или попросить пользователя остановиться.
- Вспомогательные скрипты эталона лежат вне репозитория: `D:\rust\gui.ps1` (Win32-обёртки, скриншоты,
  клики), `D:\rust\burst.ps1` (клик + серия кадров в `OutDir` с таймингом).

---

## 8. Что изменено в эталоне (итог)

| Файл | Изменения |
|---|---|
| `src/ui/mod.rs` | `Palette`: `PartialEq`, `lerp`, `colors_eq`; новые `THEME_ANIM_DURATION`, `GradientColors`, `GradientFrame`, `ThemeAnim`; `Message::ThemeAnimTick`; поля `App` `theme_anim`, `palette_shown`, `gradient_shown`; инициализация в `App::new`; подписка `window::frames()`; вызовы `sync_theme_transition()` / `apply_theme_immediately()` в `update`; обработчик `ThemeAnimTick`; новые методы `target_palette`, `glass_target`, `target_gradient_frame`, `gradient_frame_at`, `glass_layer_visible_at`, `palette_at`, `palette`, `apply_theme_immediately`, `sync_theme_transition`; удалена `glass_gradient`; обновлён `view()`; подпись в настройках. |
| `README.md` | Пункт про плавную смену оформления. |
| Артефакт | `sib-mrs.exe` (release, ~59 МБ) в корне рабочей папки / `D:\rust\target-sib\release\sib-mrs.exe`. |
