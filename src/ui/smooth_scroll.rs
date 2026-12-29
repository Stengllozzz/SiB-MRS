//! Плавный инерционный вертикальный скролл для основных областей прокрутки.
//!
//! Содержит состояние анимации одной области и обёртку-Widget, которая
//! перехватывает колесо мыши до внутреннего `scrollable`, чтобы исключить
//! резкий штатный прыжок прокрутки.

use std::time::Instant;

use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget};
use iced::event;
use iced::mouse;
use iced::widget::scrollable::{self, AbsoluteOffset};
use iced::{Element, Event, Length, Rectangle, Size, Task, Theme};

use super::{Message, SmoothScrollArea};

/// Шаг прокрутки в пикселях для построчного режима колеса.
const WHEEL_LINE_PX: f32 = 70.0;
/// Постоянная экспоненциального сглаживания (полное затухание ~250–300 мс).
const SMOOTH_TAU: f32 = 0.08;
/// Порог остановки анимации в пикселях.
const STOP_EPSILON: f32 = 0.5;
/// Минимальный и максимальный шаг времени между кадрами.
const MIN_DT: f32 = 0.001;
const MAX_DT: f32 = 0.05;

/// Состояние плавного скролла одной области прокрутки.
#[derive(Debug, Clone)]
pub struct SmoothScrollState {
    /// Стабильный идентификатор соответствующего `scrollable`.
    pub id: scrollable::Id,
    /// Целевое положение прокрутки по вертикали.
    pub target_y: f32,
    /// Текущее анимационное положение прокрутки по вертикали.
    pub current_y: f32,
    /// Максимально допустимое положение прокрутки по вертикали.
    pub max_scroll_y: f32,
    /// Идёт ли сейчас инерционная анимация.
    pub active: bool,
    /// Время последнего обработанного кадра.
    pub last_tick: Option<Instant>,
}

impl SmoothScrollState {
    /// Создаёт состояние для `scrollable` со стабильным строковым идентификатором.
    pub fn new(id: &'static str) -> Self {
        Self {
            id: scrollable::Id::new(id),
            target_y: 0.0,
            current_y: 0.0,
            max_scroll_y: 0.0,
            active: false,
            last_tick: None,
        }
    }

    /// Синхронизирует состояние с текущим вьюпортом `scrollable`.
    ///
    /// Пока анимация не идёт, внешние изменения (перетаскивание ползунка,
    /// программный `scroll_to`) полностью перенимаются как новая цель.
    /// Во время анимации собственные `scroll_to` не должны сбрасывать цель,
    /// поэтому обновляется только предел прокрутки.
    pub fn sync_from_viewport(&mut self, y: f32, max_scroll_y: f32) {
        self.max_scroll_y = max_scroll_y.max(0.0);
        if self.active {
            self.target_y = self.target_y.clamp(0.0, self.max_scroll_y);
        } else {
            let clamped = y.clamp(0.0, self.max_scroll_y);
            self.current_y = clamped;
            self.target_y = clamped;
            self.last_tick = None;
        }
    }

    /// Применяет прокрутку колеса: сдвигает цель и запускает анимацию.
    pub fn scroll_by_wheel(&mut self, delta_y: f32, now: Instant) {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return;
        }
        let target = (self.target_y + delta_y).clamp(0.0, self.max_scroll_y.max(0.0));
        self.target_y = target;
        if (self.target_y - self.current_y).abs() < STOP_EPSILON {
            // Упёрлись в край: анимация не нужна, лишние кадры не запрашиваем.
            self.target_y = self.current_y;
            self.active = false;
            self.last_tick = None;
            return;
        }
        self.active = true;
        if self.last_tick.is_none() {
            self.last_tick = Some(now);
        }
    }

    /// Немедленно останавливает инерцию, например при захвате ползунка.
    pub fn stop(&mut self) {
        self.target_y = self.current_y;
        self.active = false;
        self.last_tick = None;
    }

    /// Продвигает анимацию на один кадр; возвращает новое положение,
    /// пока анимация активна.
    pub fn tick(&mut self, now: Instant) -> Option<f32> {
        if !self.active {
            return None;
        }
        let last = match self.last_tick {
            Some(last) => last,
            None => now,
        };
        self.last_tick = Some(now);
        let dt = now
            .saturating_duration_since(last)
            .as_secs_f32()
            .clamp(MIN_DT, MAX_DT);
        let factor = 1.0 - (-dt / SMOOTH_TAU).exp();
        self.current_y += (self.target_y - self.current_y) * factor;
        if (self.target_y - self.current_y).abs() < STOP_EPSILON {
            self.current_y = self.target_y;
            self.active = false;
            self.last_tick = None;
        }
        Some(self.current_y)
    }

    /// Задача прокрутки `scrollable` к текущему анимационному положению.
    pub fn scroll_task(&self) -> Task<Message> {
        scrollable::scroll_to(
            self.id.clone(),
            AbsoluteOffset {
                x: 0.0,
                y: self.current_y.max(0.0),
            },
        )
    }
}

/// Обёртка, перехватывающая колесо мыши до внутреннего `scrollable`.
pub struct WheelCapture<'a> {
    content: Element<'a, Message>,
    area: SmoothScrollArea,
}

impl<'a> WheelCapture<'a> {
    /// Оборачивает содержимое области прокрутки.
    pub fn new(content: Element<'a, Message>, area: SmoothScrollArea) -> Self {
        Self { content, area }
    }
}

impl<'a> From<WheelCapture<'a>> for Element<'a, Message> {
    fn from(widget: WheelCapture<'a>) -> Self {
        Element::new(widget)
    }
}

impl<'a> Widget<Message, Theme, iced::Renderer> for WheelCapture<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        let child = self.content.as_widget().layout(tree, renderer, limits);
        let size = child.size();
        iced::advanced::layout::Node::with_children(size, vec![child])
    }

    fn operate(
        &self,
        state: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content
                .as_widget()
                .operate(state, child_layout, renderer, operation);
        }
    }

    fn on_event(
        &mut self,
        state: &mut Tree,
        event: Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        if cursor.position_over(layout.bounds()).is_some() {
            match &event {
                Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                    // Та же ориентация знака, что и во внутреннем scrollable:
                    // положительное значение увеличивает offset_y (скролл вниз).
                    let delta_y = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -*y * WHEEL_LINE_PX,
                        mouse::ScrollDelta::Pixels { y, .. } => -*y,
                    };
                    if delta_y.is_finite() && delta_y != 0.0 {
                        shell.publish(Message::SmoothScrollWheel {
                            area: self.area,
                            delta_y,
                        });
                        return event::Status::Captured;
                    }
                }
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    // Нажатие внутри области (например, по ползунку) сразу
                    // останавливает инерцию, не мешая дальнейшему перетаскиванию.
                    shell.publish(Message::SmoothScrollStop { area: self.area });
                }
                _ => {}
            }
        }

        match layout.children().next() {
            Some(child_layout) => self.content.as_widget_mut().on_event(
                state, event, child_layout, cursor, renderer, clipboard, shell, viewport,
            ),
            None => event::Status::Ignored,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Tree,
        layout: Layout<'_>,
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
        state: &'b mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let child_layout = layout.children().next()?;
        self.content
            .as_widget_mut()
            .overlay(state, child_layout, renderer, translation)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        self.content.as_widget().draw(
            tree,
            renderer,
            theme,
            style,
            child_layout,
            cursor,
            viewport,
        );
    }
}
