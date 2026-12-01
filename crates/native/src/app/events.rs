//! Translate Winit input before native editor, focus, and activation defaults.
use super::*;
use refract_core::{
    Event, EventPoint, Key as LogicalKey, KeyEvent, KeyState, Modifiers, PointerButton,
    PointerButtons, PointerEvent, PointerKind, PointerPhase,
};

/// Keyboard-triggered popovers need the same presented anchor geometry as
/// pointer and editor-input handlers, including the first typed character.
fn dispatch_key(app: &mut App, host: &Host, id: ElementId, key: KeyEvent) -> bool {
    app.dispatch_event_with_geometry(id, Event::Key(key), |id| host.geometry(id))
        .default_prevented
}

impl NativeApp {
    fn event_modifiers(&self) -> Modifiers {
        Modifiers {
            shift: self.modifiers.shift_key(),
            control: self.modifiers.control_key(),
            alt: self.modifiers.alt_key(),
            meta: self.modifiers.super_key(),
        }
    }

    fn send_pointer(&mut self, pointer: PointerEvent) -> bool {
        if pointer.phase == PointerPhase::Down
            && (pointer.button == Some(PointerButton::Secondary)
                || (pointer.button == Some(PointerButton::Primary) && pointer.modifiers.control))
        {
            if let (Some(id), Some(selection)) = (self.host.focus, self.host.editor_selection()) {
                self.app.dispatch(id, Event::TextSelection(selection));
            }
        }
        let mut prevented = false;
        for (id, event) in self.host.pointer_events(pointer) {
            let original = matches!(&event, Event::Pointer(e) if e.phase == pointer.phase);
            let response = self
                .app
                .dispatch_event_with_geometry(id, event, |id| self.host.geometry(id));
            self.host.apply_event_response(response);
            if original {
                prevented |= response.default_prevented;
            }
        }
        self.host.finish_pointer(pointer);
        self.app.observe_focus(self.host.focus);
        for (id, event) in self.host.take_input_events() {
            if !matches!(event, Event::Focus(_)) {
                self.app.dispatch(id, event);
            }
        }
        prevented
    }

    pub(super) fn input_event(&mut self, event: &WindowEvent, scale: f64) -> bool {
        if self.host.menu_is_open() && !matches!(event, WindowEvent::Focused(_)) {
            return false;
        }
        let mouse = |this: &Self, phase, button| PointerEvent {
            id: 0,
            kind: PointerKind::Mouse,
            phase,
            position: EventPoint {
                x: f64::from(this.cursor.x),
                y: f64::from(this.cursor.y),
            },
            button,
            buttons: this.pointer_buttons,
            modifiers: this.event_modifiers(),
            pressure: if this.pointer_buttons.0 == 0 {
                0.0
            } else {
                0.5
            },
        };
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                let Some(id) = self.host.focus else {
                    return false;
                };
                if let Some(selection) = self.host.editor_selection() {
                    self.app.dispatch(id, Event::TextSelection(selection));
                }
                if event.state == ElementState::Pressed && !self.host.editor_composing() {
                    if let Some(command) =
                        crate::editor::EditCommand::from_key(&event.logical_key, self.modifiers)
                    {
                        if self.clipboard_command(id, command) {
                            return true;
                        }
                    }
                }
                let key = match &event.logical_key {
                    Key::Character(value) if value == " " => LogicalKey::Space,
                    Key::Character(value) => LogicalKey::Character(value.to_string()),
                    Key::Named(key) => LogicalKey::from_name(&format!("{key:?}")),
                    Key::Dead(value) => LogicalKey::Named(format!("Dead({value:?})")),
                    Key::Unidentified(_) => LogicalKey::Named("Unidentified".into()),
                };
                let code = match event.physical_key {
                    winit::keyboard::PhysicalKey::Code(code) => format!("{code:?}"),
                    _ => "Unidentified".into(),
                };
                let modifiers = self.event_modifiers();
                dispatch_key(
                    &mut self.app,
                    &self.host,
                    id,
                    KeyEvent {
                        key,
                        code,
                        state: if event.state == ElementState::Pressed {
                            KeyState::Down
                        } else {
                            KeyState::Up
                        },
                        modifiers,
                        repeat: event.repeat,
                        is_composing: self.host.editor_composing(),
                    },
                )
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(scale);
                self.cursor = Point { x: p.x, y: p.y };
                self.cursor_inside = true;
                self.send_pointer(mouse(self, PointerPhase::Move, None))
            }
            WindowEvent::CursorLeft { .. } => {
                self.send_pointer(mouse(self, PointerPhase::Leave, None));
                false
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => PointerButton::Primary,
                    MouseButton::Right => PointerButton::Secondary,
                    MouseButton::Middle => PointerButton::Middle,
                    MouseButton::Back => PointerButton::Back,
                    MouseButton::Forward => PointerButton::Forward,
                    MouseButton::Other(n) => PointerButton::Other(*n),
                };
                let phase = if *state == ElementState::Pressed {
                    self.pointer_buttons.0 |= button.mask();
                    PointerPhase::Down
                } else {
                    self.pointer_buttons.0 &= !button.mask();
                    PointerPhase::Up
                };
                let prevented = self.send_pointer(mouse(self, phase, Some(button)));
                if prevented && button == PointerButton::Primary {
                    self.pressed = None;
                    self.needs_frame |= self.host.set_pressed(None);
                }
                prevented
            }
            WindowEvent::Touch(touch) => {
                let p = touch.location.to_logical::<f64>(scale);
                let point = Point {
                    x: p.x as f32,
                    y: p.y as f32,
                };
                let phase = match touch.phase {
                    winit::event::TouchPhase::Started => PointerPhase::Down,
                    winit::event::TouchPhase::Moved => PointerPhase::Move,
                    winit::event::TouchPhase::Ended => PointerPhase::Up,
                    winit::event::TouchPhase::Cancelled => PointerPhase::Cancel,
                };
                let prevented = self.send_pointer(PointerEvent {
                    id: touch.id.wrapping_add(1),
                    kind: PointerKind::Touch,
                    phase,
                    position: EventPoint { x: p.x, y: p.y },
                    button: Some(PointerButton::Primary),
                    buttons: PointerButtons(
                        if matches!(phase, PointerPhase::Down | PointerPhase::Move) {
                            1
                        } else {
                            0
                        },
                    ),
                    pressure: touch.force.map_or(0.5, |f| f.normalized() as f32),
                    modifiers: self.event_modifiers(),
                });
                match phase {
                    PointerPhase::Down if !prevented => {
                        let target = self.host.hit_test(point);
                        self.touch_presses.insert(touch.id, (target, point));
                        self.host.focus_pointer(target);
                        self.host.editor_pointer(point, false);
                        self.publish_editor_selection();
                    }
                    PointerPhase::Move => {
                        if self.touch_presses.get(&touch.id).is_some_and(|(_, start)| {
                            (point.x - start.x).hypot(point.y - start.y) > 8.0
                        }) {
                            self.touch_presses.remove(&touch.id);
                        }
                    }
                    PointerPhase::Up => {
                        if let Some((Some(id), _)) = self.touch_presses.remove(&touch.id) {
                            if !prevented && self.host.hit_test(point) == Some(id) {
                                self.activate(id);
                            }
                        }
                    }
                    PointerPhase::Cancel => {
                        self.touch_presses.remove(&touch.id);
                    }
                    _ => {}
                }
                self.needs_frame = true;
                true
            }
            WindowEvent::Focused(false) => {
                for (id, event) in self.host.cancel_pointers() {
                    self.app.dispatch(id, event);
                }
                self.send_pointer(mouse(self, PointerPhase::Leave, None));
                self.pointer_buttons = PointerButtons::default();
                self.touch_presses.clear();
                false
            }
            _ => false,
        }
    }

    pub(super) fn publish_editor_selection(&mut self) {
        if let (Some(id), Some(selection)) = (self.host.focus, self.host.editor_selection()) {
            self.app.dispatch(id, Event::TextSelection(selection));
        }
    }

    pub(super) fn wheel_event(
        &mut self,
        delta: Point,
        phase: winit::event::TouchPhase,
        precise: bool,
    ) -> bool {
        use refract_core::{ScrollOffset, WheelEvent, WheelPhase, WheelUnit};
        use winit::event::TouchPhase;
        let Some(id) = self.host.input_hit_test(self.cursor) else {
            return false;
        };
        let unit_scale = if precise { 1.0 } else { 32.0 };
        let event = WheelEvent {
            position: EventPoint {
                x: self.cursor.x.into(),
                y: self.cursor.y.into(),
            },
            // Winit describes content motion; the portable event uses scroll offsets.
            delta: ScrollOffset {
                x: -f64::from(delta.x) / unit_scale,
                y: -f64::from(delta.y) / unit_scale,
            },
            unit: if precise {
                WheelUnit::Pixel
            } else {
                WheelUnit::Line
            },
            phase: Some(match phase {
                TouchPhase::Started => WheelPhase::Started,
                TouchPhase::Moved => WheelPhase::Moved,
                TouchPhase::Ended => WheelPhase::Ended,
                TouchPhase::Cancelled => WheelPhase::Cancelled,
            }),
            modifiers: self.event_modifiers(),
        };
        let response = self
            .app
            .dispatch_event_with_geometry(id, Event::Wheel(event), |id| self.host.geometry(id));
        self.host.apply_event_response(response);
        self.needs_frame |= response.handled;
        response.default_prevented
    }

    /// Give application-owned document selections the same command boundary as
    /// a native field. Unhandled commands continue through the field editor.
    pub(super) fn clipboard_command(
        &mut self,
        id: ElementId,
        command: crate::editor::EditCommand,
    ) -> bool {
        use crate::editor::EditCommand;
        use refract_core::{ClipboardCommand, ClipboardContent, ClipboardEvent};
        let command = match command {
            EditCommand::Copy => ClipboardCommand::Copy,
            EditCommand::Cut => ClipboardCommand::Cut,
            EditCommand::Paste => ClipboardCommand::Paste,
            _ => return false,
        };
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let Some(clipboard) = self.clipboard.as_mut() else {
            return false;
        };
        let content = if command == ClipboardCommand::Paste {
            let Ok(text) = clipboard.get_text() else {
                return false;
            };
            Some(ClipboardContent {
                text,
                html: clipboard.get().html().ok(),
            })
        } else {
            None
        };
        let event = ClipboardEvent::new(command, content);
        let response = self.app.dispatch_event(id, Event::Clipboard(event.clone()));
        if !response.default_prevented {
            return false;
        }
        if command != ClipboardCommand::Paste {
            if let Some(content) = event.content() {
                let clipboard = self.clipboard.as_mut().unwrap();
                let result = if let Some(html) = content.html {
                    clipboard.set_html(html, Some(content.text))
                } else {
                    clipboard.set_text(content.text)
                };
                if let Err(error) = result {
                    eprintln!("clipboard write failed: {error}");
                }
            }
        }
        self.needs_frame = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use refract_core::prelude::*;
    use std::cell::RefCell;

    #[test]
    fn first_character_key_handlers_receive_presented_anchor_geometry() {
        let observed = Rc::new(RefCell::new(None));
        let captured = observed.clone();
        let mut app = App::new(
            view()
                .width(100.0)
                .height(30.0)
                .geometry_tag("cell-anchor")
                .on_key(move |cx, event| {
                    if event.key == LogicalKey::Character("/".into()) {
                        *captured.borrow_mut() = cx
                            .tagged_geometry()
                            .iter()
                            .find(|(tag, _)| tag == "cell-anchor")
                            .map(|(_, geometry)| *geometry);
                        cx.prevent_default();
                    }
                }),
        );
        let mut host = Host::new().unwrap();
        let pending = app.prepare().unwrap().unwrap();
        host.apply(&pending.update).unwrap();
        app.commit(pending).unwrap();
        host.frame(600.0, 400.0, 1.0, Color::WHITE).unwrap();
        let target = app
            .elements()
            .into_iter()
            .find(|(_, element)| element.geometry_tag.as_deref() == Some("cell-anchor"))
            .unwrap()
            .0;
        let expected = host.geometry(target).unwrap();
        assert!(dispatch_key(
            &mut app,
            &host,
            target,
            KeyEvent {
                key: LogicalKey::Character("/".into()),
                code: "Slash".into(),
                state: KeyState::Down,
                modifiers: Modifiers::default(),
                repeat: false,
                is_composing: false,
            }
        ));
        assert_eq!(*observed.borrow(), Some(expected));
    }
}
