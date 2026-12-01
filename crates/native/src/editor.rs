//! Host-owned editing state. Parley handles grapheme boundaries, selection and
//! composition; only committed strings travel back through an Refract binding.

mod commands;
mod history;
pub(crate) use commands::EditCommand;
use history::{History, Snapshot};

use crate::{
    platform::Clipboard,
    renderer::{DrawCommand, Frame, Point, Rect},
    text::{glyph_runs, TextBlock, TextSystem, Typography},
};
use parley::{PlainEditor, StyleProperty};
use refract_core::{Color, Event, TextHighlight, TextInputProperties};
use winit::{
    event::Ime,
    keyboard::{Key, ModifiersState, NamedKey},
};

pub(crate) struct TextEditor {
    pub buffer: PlainEditor<()>,
    multiline: bool,
    model_value: String,
    model_spans: Vec<refract_core::TextSpan>,
    span_value: String,
    model_selection: Option<refract_core::TextSelection>,
    selection_color: Option<Color>,
    placeholder_color: Option<Color>,
    selection_visible: bool,
    highlight: Option<TextHighlight>,
    highlights: Vec<TextHighlight>,
    pending_value: Option<String>,
    composition: Option<(String, parley::editing::Selection)>,
    typography: Option<Typography>,
    placeholder: Option<TextBlock>,
    width: Option<f32>,
    bounds: Rect,
    offset: Point,
    history: History,
    reveal_caret: bool,
}

impl TextEditor {
    /// Mark a native observation as already applied before publishing it to the
    /// model. Its binding echo must not rewind the caret after the next edit.
    pub fn observe_selection(&mut self) -> refract_core::TextSelection {
        let selection = self.selection();
        self.model_selection = Some(selection);
        selection
    }

    /// Acknowledge user selection changes before model callbacks can request a
    /// different caret. Programmatic selections and IME preedit are not echoed.
    pub fn observe_selection_change(&mut self) -> Option<refract_core::TextSelection> {
        if self.is_composing() {
            return None;
        }
        let selection = self.selection();
        if self.model_selection == Some(selection) {
            return None;
        }
        Some(self.observe_selection())
    }

    /// Translate Parley's byte offsets to the portable UTF-16 selection contract.
    pub fn selection(&self) -> refract_core::TextSelection {
        let text = self.buffer.raw_text();
        let range = self.buffer.raw_selection();
        let offset = |byte: usize| text[..byte.min(text.len())].encode_utf16().count() as u32;
        refract_core::TextSelection {
            anchor: offset(range.anchor().index()),
            focus: offset(range.focus().index()),
        }
    }

    fn sync_selection(
        &mut self,
        requested: Option<refract_core::TextSelection>,
        text: &mut TextSystem,
    ) {
        if self.buffer.is_composing() || self.model_selection == requested {
            return;
        }
        self.model_selection = requested;
        let Some(requested) = requested else {
            return;
        };
        let value = self.buffer.raw_text();
        let byte_offset = |target: u32| {
            let mut utf16 = 0;
            for (byte, ch) in value.char_indices() {
                if utf16 >= target {
                    return byte;
                }
                utf16 += ch.len_utf16() as u32;
            }
            value.len()
        };
        let (anchor, focus) = (byte_offset(requested.anchor), byte_offset(requested.focus));
        let mut driver = self.buffer.driver(&mut text.fonts, &mut text.context);
        let layout = driver.layout();
        let range = parley::editing::Selection::new(
            parley::editing::Cursor::from_byte_index(
                layout,
                anchor,
                parley::layout::Affinity::Downstream,
            ),
            parley::editing::Cursor::from_byte_index(
                layout,
                focus,
                parley::layout::Affinity::Downstream,
            ),
        );
        driver.set_selection(range);
        self.reveal_caret = true;
    }

    pub fn is_composing(&self) -> bool {
        self.buffer.is_composing()
    }

    pub fn new(input: &TextInputProperties) -> Self {
        let mut buffer = PlainEditor::new(14.0);
        // Match TextBlock's fractional metrics; the renderer applies display
        // scale later. Rounding only editable text shifts its placeholder baseline.
        buffer.set_quantize(false);
        buffer.set_text(&input.value);
        Self {
            buffer,
            multiline: input.multiline,
            model_value: input.value.clone(),
            model_spans: Vec::new(),
            span_value: String::new(),
            model_selection: None,
            selection_color: input.selection_color,
            placeholder_color: input.placeholder_color,
            selection_visible: input.selection_visible,
            highlight: input.highlight,
            highlights: input.highlights.clone(),
            pending_value: None,
            composition: None,
            typography: None,
            placeholder: None,
            width: None,
            bounds: Rect::default(),
            offset: Point::default(),
            history: History::default(),
            reveal_caret: true,
        }
    }

    pub fn sync(
        &mut self,
        input: &TextInputProperties,
        typography: &Typography,
        text: &mut TextSystem,
    ) {
        self.highlight = input.highlight;
        self.highlights.clone_from(&input.highlights);
        self.selection_color = input.selection_color;
        self.placeholder_color = input.placeholder_color;
        self.selection_visible = input.selection_visible;
        if self.model_value != input.value {
            self.model_value.clone_from(&input.value);
            if self.buffer.is_composing() {
                self.pending_value = Some(input.value.clone());
            } else if self.buffer.raw_text() != input.value {
                self.buffer.set_text(&input.value);
                self.history.clear();
                self.reveal_caret = true;
            }
        }
        if self.typography.as_ref() != Some(typography) {
            let styles = self.buffer.edit_styles();
            styles.insert(StyleProperty::FontSize(typography.size));
            styles.insert(StyleProperty::FontFamily(
                parley::FontFamily::from(typography.family.as_str()).into_owned(),
            ));
            styles.insert(StyleProperty::FontWeight(parley::FontWeight::new(
                typography.weight as f32,
            )));
            styles.insert(StyleProperty::FontStyle(typography.font_style()));
            styles.insert(StyleProperty::Underline(typography.underline));
            styles.insert(StyleProperty::FontVariations(typography.font_variations()));
            styles.insert(StyleProperty::LetterSpacing(typography.letter_spacing));
            styles.insert(StyleProperty::WordSpacing(typography.word_spacing));
            styles.insert(StyleProperty::LineHeight(parley::LineHeight::Absolute(
                typography.resolved_line_height(),
            )));
            self.typography = Some(typography.clone());
        }
        if self.model_spans != input.spans || self.span_value != input.value {
            self.model_spans.clone_from(&input.spans);
            self.span_value.clone_from(&input.value);
            let byte = |target: u32| {
                let mut units = 0;
                for (index, ch) in input.value.char_indices() {
                    if units >= target {
                        return index;
                    }
                    units += ch.len_utf16() as u32;
                }
                input.value.len()
            };
            let mut styles = Vec::new();
            for span in &input.spans {
                let range = byte(span.start)..byte(span.end);
                if span.bold {
                    styles.push((
                        range.clone(),
                        StyleProperty::FontWeight(parley::FontWeight::BOLD),
                    ));
                }
                if span.italic {
                    styles.push((
                        range.clone(),
                        StyleProperty::FontStyle(parley::FontStyle::Italic),
                    ));
                }
                if span.underline {
                    styles.push((range, StyleProperty::Underline(true)));
                }
            }
            self.buffer.set_ranged_styles(styles);
        }
        self.sync_selection(input.selection, text);
        // Placeholder and editable text must share line metrics so the baseline
        // does not jump when the first character replaces the placeholder.
        let mut placeholder_typography = typography.clone();
        placeholder_typography.line_height = Some(typography.resolved_line_height());
        let placeholder = input.placeholder.as_deref().unwrap_or("");
        if self
            .placeholder
            .as_ref()
            .is_none_or(|block| !block.matches(placeholder, &placeholder_typography))
        {
            self.placeholder = Some(text.shape(placeholder, &placeholder_typography));
        }
    }

    pub fn hit_offset(&self, point: Point) -> Option<u32> {
        let origin = self.text_origin();
        let cursor = parley::editing::Cursor::from_point(
            self.buffer.try_layout()?,
            point.x - origin.x,
            point.y - origin.y,
        );
        Some(
            self.buffer.raw_text()[..cursor.index()]
                .encode_utf16()
                .count() as u32,
        )
    }

    /// Pointer coordinates are transformed into the editor's scrolled text space.
    pub fn pointer(&mut self, point: Point, extend: bool, text: &mut TextSystem) {
        self.reveal_caret = true;
        let origin = self.text_origin();
        let x = point.x - origin.x;
        let y = point.y - origin.y;
        let mut driver = self.buffer.driver(&mut text.fonts, &mut text.context);
        if extend {
            driver.extend_selection_to_point(x, y);
        } else {
            driver.move_to_point(x, y);
        }
    }

    /// Restore the committed selection when composition is cancelled. Parley's
    /// preedit replaces selected text, so clearing it alone would lose that text.
    fn restore_composition(&mut self, text: &mut TextSystem) {
        if let Some((value, selection)) = self.composition.take() {
            self.buffer.set_text(&value);
            self.buffer
                .driver(&mut text.fonts, &mut text.context)
                .set_selection(selection);
        }
    }

    pub fn cancel_composition(&mut self, text: &mut TextSystem) {
        self.restore_composition(text);
        if let Some(value) = self.pending_value.take() {
            self.buffer.set_text(&value);
            self.history.clear();
        }
    }

    pub fn ime(&mut self, event: &Ime, text: &mut TextSystem) -> Option<Event> {
        self.reveal_caret = true;
        match event {
            Ime::Preedit(value, cursor) => {
                if value.is_empty() {
                    self.restore_composition(text);
                } else {
                    if self.composition.is_none() {
                        self.composition =
                            Some((self.buffer.raw_text().into(), *self.buffer.raw_selection()));
                    }
                    self.buffer
                        .driver(&mut text.fonts, &mut text.context)
                        .set_compose(value, *cursor);
                }
                None
            }
            Ime::Commit(value) => {
                let value = self.normalize(value);
                self.restore_composition(text);
                let before = Snapshot::capture(&self.buffer);
                let mut driver = self.buffer.driver(&mut text.fonts, &mut text.context);
                driver.clear_compose();
                driver.insert_or_replace_selection(&value);
                if let Some(value) = self.pending_value.take() {
                    self.buffer.set_text(&value);
                    self.history.clear();
                    return Some(Event::Input(self.buffer.raw_text().into()));
                }
                self.finish_edit(before)
            }
            Ime::Disabled => {
                self.cancel_composition(text);
                None
            }
            _ => None,
        }
    }

    fn normalize(&self, value: &str) -> String {
        if self.multiline {
            value.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            value.replace("\r\n", "\n").replace(['\r', '\n'], " ")
        }
    }

    pub fn key(
        &mut self,
        key: &Key,
        value: Option<&str>,
        modifiers: ModifiersState,
        clipboard: &mut dyn Clipboard,
        text: &mut TextSystem,
    ) -> Option<Event> {
        if self.buffer.is_composing() {
            return None;
        }
        self.reveal_caret = true;
        if let Some(command) = EditCommand::from_key(key, modifiers) {
            return self.command(command, clipboard, text);
        }
        let command = if cfg!(target_os = "macos") {
            modifiers.super_key()
        } else {
            modifiers.control_key()
        };
        let line = cfg!(target_os = "macos") && command;
        let word = if cfg!(target_os = "macos") {
            modifiers.alt_key()
        } else {
            modifiers.control_key()
        };
        let shift = modifiers.shift_key();
        let before = Snapshot::capture(&self.buffer);
        let normalized = value.map(|v| self.normalize(v));
        let mut driver = self.buffer.driver(&mut text.fonts, &mut text.context);
        match key {
            Key::Named(NamedKey::Enter)
                if !self.multiline || command || modifiers.control_key() =>
            {
                return Some(Event::Submit)
            }
            Key::Named(NamedKey::Enter) => driver.insert_or_replace_selection("\n"),
            Key::Named(NamedKey::Backspace) if word => driver.backdelete_word(),
            Key::Named(NamedKey::Backspace) => driver.backdelete(),
            Key::Named(NamedKey::Delete) if word => driver.delete_word(),
            Key::Named(NamedKey::Delete) => driver.delete(),
            Key::Named(NamedKey::ArrowLeft) => match (shift, word, line) {
                (true, _, true) => driver.select_to_line_start(),
                (false, _, true) => driver.move_to_line_start(),
                (true, true, _) => driver.select_word_left(),
                (false, true, _) => driver.move_word_left(),
                (true, false, _) => driver.select_left(),
                _ => driver.move_left(),
            },
            Key::Named(NamedKey::ArrowRight) => match (shift, word, line) {
                (true, _, true) => driver.select_to_line_end(),
                (false, _, true) => driver.move_to_line_end(),
                (true, true, _) => driver.select_word_right(),
                (false, true, _) => driver.move_word_right(),
                (true, false, _) => driver.select_right(),
                _ => driver.move_right(),
            },
            Key::Named(NamedKey::ArrowUp) => {
                if shift {
                    driver.select_up();
                } else {
                    driver.move_up();
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if shift {
                    driver.select_down();
                } else {
                    driver.move_down();
                }
            }
            Key::Named(NamedKey::Home) => {
                if shift {
                    driver.select_to_text_start();
                } else {
                    driver.move_to_text_start();
                }
            }
            Key::Named(NamedKey::End) => {
                if shift {
                    driver.select_to_text_end();
                } else {
                    driver.move_to_text_end();
                }
            }
            _ if !command && !modifiers.control_key() => {
                if let Some(value) = normalized.filter(|v| !v.chars().any(char::is_control)) {
                    driver.insert_or_replace_selection(&value);
                }
            }
            _ => {}
        }
        self.finish_edit(before)
    }

    pub fn measured_height(&mut self, width: f32, text: &mut TextSystem) -> f32 {
        let width = self.multiline.then_some(width);
        if self.width != width {
            self.width = width;
            self.buffer.set_width(width);
            self.reveal_caret = true;
        }
        self.buffer.refresh_layout(&mut text.fonts, &mut text.context);
        self.buffer.try_layout().map_or(0.0, |layout| layout.height())
    }

    pub fn paint(&mut self, bounds: Rect, focused: bool, text: &mut TextSystem, frame: &mut Frame) {
        self.bounds = bounds;
        let width = self.multiline.then_some(bounds.width);
        if self.width != width {
            self.width = width;
            self.buffer.set_width(width);
            self.reveal_caret = true;
        }
        self.buffer
            .refresh_layout(&mut text.fonts, &mut text.context);
        // Keep the active caret visible without changing application scroll state.
        if focused && self.reveal_caret {
            self.reveal_caret = false;
            if let Some(caret) = self.buffer.cursor_geometry(1.5) {
                self.offset.x = self
                    .offset
                    .x
                    .min(caret.x0 as f32)
                    .max(caret.x1 as f32 - bounds.width)
                    .max(0.0);
                self.offset.y = self
                    .offset
                    .y
                    .min(caret.y0 as f32)
                    .max(caret.y1 as f32 - bounds.height)
                    .max(0.0);
            }
        }
        let (_, _, max) = self.scroll_geometry();
        self.offset.x = self.offset.x.clamp(0.0, max.x);
        self.offset.y = self.offset.y.clamp(0.0, max.y);
        let origin = self.text_origin();
        frame.commands.push(DrawCommand::PushLayer {
            clip: bounds,
            radius: 0.0.into(),
            opacity: 1.0,
        });
        let rect = |b: parley::BoundingBox| Rect {
            x: origin.x + b.x0 as f32,
            y: origin.y + b.y0 as f32,
            width: b.x1 as f32 - b.x0 as f32,
            height: b.y1 as f32 - b.y0 as f32,
        };
        for highlight in self.highlights.iter().chain(self.highlight.iter()) {
            let Some(layout) = self.buffer.try_layout() else {
                continue;
            };
            let cursor = |target: u32| {
                let mut offset = 0;
                let byte = self
                    .buffer
                    .raw_text()
                    .char_indices()
                    .find_map(|(byte, ch)| {
                        if offset >= target {
                            return Some(byte);
                        }
                        offset += ch.len_utf16() as u32;
                        None
                    })
                    .unwrap_or(self.buffer.raw_text().len());
                parley::editing::Cursor::from_byte_index(
                    layout,
                    byte,
                    parley::layout::Affinity::Downstream,
                )
            };
            let range = parley::editing::Selection::new(
                cursor(highlight.range.anchor),
                cursor(highlight.range.focus),
            );
            for (selection, _) in range.geometry(layout) {
                frame.commands.push(DrawCommand::Fill {
                    rect: rect(selection),
                    radius: 0.0.into(),
                    color: highlight.color,
                });
            }
        }
        if focused && self.selection_visible {
            for (selection, _) in self.buffer.selection_geometry() {
                frame.commands.push(DrawCommand::Fill {
                    rect: rect(selection),
                    radius: 0.0.into(),
                    color: self.selection_color.unwrap_or(Color::rgb(220, 232, 251)),
                });
            }
        }
        let color = self.typography.as_ref().map_or(Color::BLACK, |t| t.color);
        if self.buffer.raw_text().is_empty() {
            if let Some(placeholder) = &mut self.placeholder {
                placeholder.measure(width, refract_core::Alignment::Start);
                for run in placeholder.glyph_runs() {
                    frame.commands.push(DrawCommand::Glyphs {
                        origin,
                        color: self.placeholder_color.unwrap_or(Color::rgb(125, 125, 120)),
                        run: run.clone(),
                    });
                }
            }
        } else {
            for run in glyph_runs(self.buffer.try_layout().expect("refreshed editor layout")) {
                frame
                    .commands
                    .push(DrawCommand::Glyphs { origin, color, run });
            }
        }
        // Decorations use the same shaped runs as glyphs and selection geometry.
        if let Some(layout) = self.buffer.try_layout() {
            for line in layout.lines() {
                for item in line.items() {
                    if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                        if let Some(decoration) = &run.style().underline {
                            let size = decoration
                                .size
                                .unwrap_or((run.run().font_size() / 14.0).max(1.0));
                            frame.commands.push(DrawCommand::Fill {
                                rect: Rect {
                                    x: origin.x + run.offset(),
                                    y: origin.y + run.baseline() + decoration.offset.unwrap_or(2.0),
                                    width: run.advance(),
                                    height: size,
                                },
                                radius: 0.0.into(),
                                color,
                            });
                        }
                    }
                }
            }
        }
        if focused && self.selection_visible {
            if let Some(caret) = self.buffer.cursor_geometry(1.5) {
                frame.commands.push(DrawCommand::Fill {
                    rect: rect(caret),
                    radius: 0.0.into(),
                    color,
                });
            }
        }
        frame.commands.push(DrawCommand::PopLayer);
    }

    /// Editor scrolling shares host gesture routing and scrollbar painting.
    /// A wheel/drag must not snap back to the caret on the next expose frame.
    pub fn scroll_geometry(&self) -> (Rect, Point, Point) {
        let max = self
            .buffer
            .try_layout()
            .map_or(Point::default(), |layout| Point {
                // Wrapped lines can hang whitespace beyond their line box.
                // It must not create a scrollbar or shift every line left.
                // Single-line fields still scroll trailing spaces and the caret.
                x: (if self.multiline {
                    layout.width()
                } else {
                    layout.full_width() + 2.0
                } - self.bounds.width)
                    .max(0.0),
                y: (layout.height() - self.bounds.height).max(0.0),
            });
        (self.bounds, self.offset, max)
    }

    pub fn set_scroll(&mut self, offset: Point) {
        self.offset = offset;
        self.reveal_caret = false;
    }

    /// One transform for paint, pointer hit testing, selection, and IME geometry.
    /// Center the line box within the already inset content bounds. Oversized
    /// lines retain the normal clipped/scrollable origin; text areas stay at top.
    fn text_origin(&self) -> Point {
        let inset = if self.multiline {
            0.0
        } else {
            self.buffer.try_layout().map_or(0.0, |layout| {
                ((self.bounds.height - layout.height()) / 2.0).max(0.0)
            })
        };
        Point {
            x: self.bounds.x - self.offset.x,
            y: self.bounds.y + inset - self.offset.y,
        }
    }

    pub fn ime_area(&self) -> Rect {
        let b = self.buffer.ime_cursor_area();
        let origin = self.text_origin();
        Rect {
            x: origin.x + b.x0 as f32,
            y: origin.y + b.y0 as f32,
            width: b.x1 as f32 - b.x0 as f32,
            height: b.y1 as f32 - b.y0 as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(multiline: bool) -> (TextEditor, TextSystem, TextInputProperties) {
        let input = TextInputProperties {
            value: "café 👩‍💻".into(),
            multiline,
            ..Default::default()
        };
        let mut editor = TextEditor::new(&input);
        let mut text = TextSystem::default();
        editor.sync(&input, &Typography::default(), &mut text);
        editor
            .buffer
            .driver(&mut text.fonts, &mut text.context)
            .move_to_text_end();
        (editor, text, input)
    }

    #[test]
    fn selection_observation_tracks_user_moves_without_echoing_requests_or_composition() {
        let (mut editor, mut text, mut input) = setup(true);
        let end = editor.observe_selection_change().unwrap();
        assert_eq!(end.anchor, input.value.encode_utf16().count() as u32);
        assert_eq!(editor.observe_selection_change(), None);
        input.selection = Some(refract_core::TextSelection::caret(2));
        editor.sync(&input, &Typography::default(), &mut text);
        assert_eq!(editor.observe_selection_change(), None);
        editor.key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::empty(),
            &mut None,
            &mut text,
        );
        assert_eq!(
            editor.observe_selection_change(),
            Some(refract_core::TextSelection::caret(1))
        );
        assert_eq!(editor.observe_selection_change(), None);
        editor.ime(&Ime::Preedit("未".into(), Some((0, 3))), &mut text);
        assert_eq!(editor.observe_selection_change(), None);
        editor.ime(&Ime::Commit("未".into()), &mut text);
        assert!(editor.observe_selection_change().is_some());
    }

    #[test]
    fn placeholder_color_updates_and_resets_without_editing_the_buffer() {
        let (mut editor, mut text, mut input) = setup(false);
        input.value.clear();
        input.placeholder = Some("A hint".into());
        input.selection = Some(refract_core::TextSelection::caret(0));
        editor.sync(&input, &Typography::default(), &mut text);
        editor.observe_selection_change();
        for color in [Some(Color::WHITE), Some(Color::rgb(160, 161, 164)), None] {
            input.placeholder_color = color;
            editor.sync(&input, &Typography::default(), &mut text);
            let mut frame = Frame {
                commands: vec![],
                background: Color::BLACK,
                scale_factor: 1.0,
            };
            editor.paint(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 40.0,
                },
                true,
                &mut text,
                &mut frame,
            );
            assert!(frame.commands.iter().any(|command| matches!(command,
                crate::renderer::DrawCommand::Glyphs { color: actual, .. } if *actual == color.unwrap_or(Color::rgb(125, 125, 120)))));
            assert!(editor.buffer.raw_text().is_empty());
            assert_eq!(editor.observe_selection_change(), None);
        }
    }

    #[test]
    fn highlights_preserve_selection_and_host_presentation_is_explicit() {
        let (mut editor, mut text, mut input) = setup(true);
        let range = refract_core::TextSelection {
            anchor: 0,
            focus: 2,
        };
        input.selection = Some(range);
        input.highlight = Some(TextHighlight {
            range,
            color: Color::rgb(255, 200, 0),
        });
        input.highlights = vec![
            TextHighlight {
                range: refract_core::TextSelection {
                    anchor: 0,
                    focus: 4,
                },
                color: Color::rgb(255, 225, 225),
            },
            TextHighlight {
                range: refract_core::TextSelection {
                    anchor: 5,
                    focus: 10,
                },
                color: Color::rgb(219, 244, 224),
            },
        ];
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 40.0,
        };
        for (color, visible) in [
            (None, true),
            (Some(Color::BLACK), true),
            (Some(Color::BLACK), false),
            (None, true),
        ] {
            input.selection_color = color;
            input.selection_visible = visible;
            editor.sync(&input, &Typography::default(), &mut text);
            let mut frame = Frame {
                commands: vec![],
                background: Color::WHITE,
                scale_factor: 1.0,
            };
            editor.paint(bounds, true, &mut text, &mut frame);
            assert_eq!(editor.selection(), range);
            let filled = |color| {
                frame.commands.iter().any(|c| matches!(c, crate::renderer::DrawCommand::Fill { color: c, .. } if *c == color))
            };
            assert!(filled(input.highlight.unwrap().color));
            for highlight in &input.highlights {
                assert!(filled(highlight.color));
            }
            assert_eq!(filled(color.unwrap_or(Color::rgb(220, 232, 251))), visible);
            if color.is_some() {
                assert!(!filled(Color::rgb(220, 232, 251)));
            }
            assert_eq!(editor.observe_selection_change(), None);
        }
    }

    #[test]
    fn edits_preserve_unicode_and_bound_values_do_not_reset_selection() {
        let (mut editor, mut text, mut input) = setup(true);
        let message = editor.key(
            &Key::Named(NamedKey::Backspace),
            None,
            ModifiersState::empty(),
            &mut None,
            &mut text,
        );
        assert!(matches!(message, Some(Event::Input(ref value)) if value == "café "));
        input.value = "café ".into();
        editor.sync(&input, &Typography::default(), &mut text);
        editor.key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::empty(),
            &mut None,
            &mut text,
        );
        editor.key(
            &Key::Character("!".into()),
            Some("!"),
            ModifiersState::empty(),
            &mut None,
            &mut text,
        );
        assert_eq!(editor.buffer.raw_text(), "café! ");
        editor
            .buffer
            .driver(&mut text.fonts, &mut text.context)
            .select_all();
        editor.key(
            &Key::Character("水".into()),
            Some("水"),
            ModifiersState::empty(),
            &mut None,
            &mut text,
        );
        assert_eq!(editor.buffer.raw_text(), "水");
    }

    #[test]
    fn preedit_is_local_commit_is_an_input_and_external_updates_are_deferred() {
        let (mut editor, mut text, mut input) = setup(true);
        assert!(editor
            .ime(&Ime::Preedit("に".into(), Some((3, 3))), &mut text)
            .is_none());
        assert!(editor.buffer.is_composing());
        assert!(editor
            .key(
                &Key::Named(NamedKey::Enter),
                None,
                ModifiersState::SUPER,
                &mut None,
                &mut text
            )
            .is_none());
        let message = editor.ime(&Ime::Commit("日本".into()), &mut text);
        assert!(matches!(message, Some(Event::Input(ref value)) if value == "café 👩‍💻日本"));
        editor.ime(&Ime::Preedit("語".into(), Some((3, 3))), &mut text);
        input.value = "external".into();
        editor.sync(&input, &Typography::default(), &mut text);
        assert!(editor.buffer.is_composing());
        let message = editor.ime(&Ime::Commit("語".into()), &mut text);
        assert!(matches!(message, Some(Event::Input(ref value)) if value == "external"));
        assert!(!editor.buffer.is_composing());
        editor
            .buffer
            .driver(&mut text.fonts, &mut text.context)
            .select_all();
        editor.ime(&Ime::Preedit("語".into(), Some((3, 3))), &mut text);
        editor.ime(&Ime::Disabled, &mut text);
        assert_eq!(
            editor.buffer.raw_text(),
            "external",
            "cancelling preedit restores the selected committed text"
        );
        assert_eq!(editor.buffer.selected_text(), Some("external"));
    }

    #[test]
    fn multiline_enter_and_submit_have_distinct_semantics() {
        let (mut editor, mut text, _) = setup(true);
        assert!(matches!(
            editor.key(
                &Key::Named(NamedKey::Enter),
                None,
                ModifiersState::empty(),
                &mut None,
                &mut text
            ),
            Some(Event::Input(_))
        ));
        assert!(editor.buffer.raw_text().ends_with('\n'));
        assert!(matches!(
            editor.key(
                &Key::Named(NamedKey::Enter),
                None,
                ModifiersState::CONTROL,
                &mut None,
                &mut text
            ),
            Some(Event::Submit)
        ));
        let (mut editor, mut text, _) = setup(false);
        assert!(matches!(
            editor.key(
                &Key::Named(NamedKey::Enter),
                None,
                ModifiersState::empty(),
                &mut None,
                &mut text
            ),
            Some(Event::Submit)
        ));
        editor.ime(&Ime::Commit("a\r\nb".into()), &mut text);
        assert!(
            editor.buffer.raw_text().ends_with("a  b") || editor.buffer.raw_text().ends_with("a b")
        );
    }

    #[derive(Default)]
    struct MemoryClipboard {
        value: Option<String>,
        fail_write: bool,
    }
    impl Clipboard for MemoryClipboard {
        fn read(&mut self) -> Option<String> {
            self.value.clone()
        }
        fn write(&mut self, value: String) -> bool {
            if self.fail_write {
                return false;
            }
            self.value = Some(value);
            true
        }
    }

    #[test]
    fn commands_preserve_selection_and_echoes_but_external_values_reset_history() {
        let (mut editor, mut text, mut input) = setup(true);
        let original = editor.buffer.raw_text().to_owned();
        let mut clipboard = MemoryClipboard::default();
        editor.command(EditCommand::SelectAll, &mut clipboard, &mut text);
        clipboard.fail_write = true;
        assert!(editor
            .command(EditCommand::Cut, &mut clipboard, &mut text)
            .is_none());
        assert_eq!(editor.buffer.raw_text(), original);
        clipboard.fail_write = false;
        assert!(
            matches!(editor.command(EditCommand::Cut, &mut clipboard, &mut text), Some(Event::Input(v)) if v.is_empty())
        );
        input.value.clear();
        editor.sync(&input, &Typography::default(), &mut text);
        editor.command(EditCommand::Undo, &mut clipboard, &mut text);
        assert_eq!(editor.buffer.raw_text(), original);
        assert_eq!(editor.buffer.selected_text(), Some(original.as_str()));
        editor.command(EditCommand::Redo, &mut clipboard, &mut text);
        assert_eq!(editor.buffer.raw_text(), "");
        editor.command(EditCommand::Paste, &mut clipboard, &mut text);
        assert_eq!(editor.buffer.raw_text(), original);
        assert!(!editor.can_command(EditCommand::Redo));
        input.value = "replacement".into();
        editor.sync(&input, &Typography::default(), &mut text);
        assert!(!editor.can_command(EditCommand::Undo));
    }

    #[test]
    fn composition_is_one_undo_step_and_preedit_never_enters_history() {
        let (mut editor, mut text, _) = setup(true);
        let original = editor.buffer.raw_text().to_owned();
        let mut clipboard = MemoryClipboard::default();
        editor.ime(&Ime::Preedit("に".into(), Some((3, 3))), &mut text);
        assert!(!editor.can_command(EditCommand::Undo));
        editor.ime(&Ime::Preedit("日本".into(), Some((6, 6))), &mut text);
        editor.ime(&Ime::Commit("日本".into()), &mut text);
        editor.command(EditCommand::Undo, &mut clipboard, &mut text);
        assert_eq!(editor.buffer.raw_text(), original);
        assert!(!editor.can_command(EditCommand::Undo));
        editor.command(EditCommand::Redo, &mut clipboard, &mut text);
        assert_eq!(editor.buffer.raw_text(), format!("{original}日本"));
    }

    #[test]
    fn wrapped_diff_text_does_not_scroll_hanging_whitespace_horizontally() {
        let (mut editor, mut text, mut input) = setup(true);
        input.value =
            "Here we have a simple planning boardcat based on all the things we know".into();
        input.highlights = vec![
            TextHighlight {
                range: refract_core::TextSelection {
                    anchor: 30,
                    focus: 35,
                },
                color: Color::rgb(255, 225, 225),
            },
            TextHighlight {
                range: refract_core::TextSelection {
                    anchor: 35,
                    focus: 38,
                },
                color: Color::rgb(219, 244, 224),
            },
        ];
        editor.sync(
            &input,
            &Typography {
                size: 30.0,
                weight: 650,
                line_height: Some(46.5),
                ..Default::default()
            },
            &mut text,
        );
        let mut frame = Frame {
            commands: vec![],
            background: Color::WHITE,
            scale_factor: 1.0,
        };
        // Exercise wrapping boundaries, where hanging spaces can extend beyond
        // the viewport even though every visible glyph fits on its line.
        for width in 300..900 {
            frame.commands.clear();
            editor.set_scroll(Point { x: 8.0, y: 0.0 });
            editor.paint(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: width as f32,
                    height: 500.0,
                },
                false,
                &mut text,
                &mut frame,
            );
            assert!(editor.buffer.try_layout().unwrap().width() <= width as f32);
            let (_, offset, max) = editor.scroll_geometry();
            assert_eq!(max.x, 0.0, "wrapped text overflow at width {width}");
            assert_eq!(offset.x, 0.0, "stale horizontal scroll must be clamped");
        }
    }

    #[test]
    fn manual_editor_scroll_survives_paint_until_caret_moves() {
        let (mut editor, mut text, _) = setup(true);
        editor.buffer.set_text(&"line\n".repeat(30));
        editor
            .buffer
            .driver(&mut text.fonts, &mut text.context)
            .move_to_text_end();
        let mut frame = Frame {
            commands: vec![],
            background: Color::WHITE,
            scale_factor: 1.0,
        };
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 80.0,
        };
        editor.paint(bounds, true, &mut text, &mut frame);
        assert!(editor.offset.y > 0.0);
        editor.set_scroll(Point::default());
        editor.paint(bounds, true, &mut text, &mut frame);
        assert_eq!(editor.offset.y, 0.0);
        editor.key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::empty(),
            &mut MemoryClipboard::default(),
            &mut text,
        );
        editor.paint(bounds, true, &mut text, &mut frame);
        assert!(editor.offset.y > 0.0);
    }

    #[test]
    fn single_line_centering_keeps_placeholder_caret_selection_and_ime_aligned() {
        let (mut editor, mut text, mut input) = setup(false);
        input.value.clear();
        input.placeholder = Some("Search conversations".into());
        let typography = Typography {
            size: 12.0,
            italic: true,
            letter_spacing: 0.75,
            word_spacing: 2.0,
            ..Typography::default()
        };
        editor.sync(&input, &typography, &mut text);
        let mut frame = Frame {
            commands: vec![],
            background: Color::WHITE,
            scale_factor: 2.0,
        };
        let bounds = Rect {
            x: 20.0,
            y: 30.0,
            width: 200.0,
            height: 40.0,
        };
        editor.paint(bounds, true, &mut text, &mut frame);
        let glyph_position = |frame: &Frame| {
            frame
                .commands
                .iter()
                .find_map(|command| {
                    if let DrawCommand::Glyphs { origin, run, .. } = command {
                        Some((origin.x, origin.y, run.glyphs[0].y))
                    } else {
                        None
                    }
                })
                .expect("glyphs")
        };
        let placeholder = glyph_position(&frame);
        let line_height = editor.buffer.try_layout().unwrap().height();
        assert!(line_height < bounds.height);
        assert!((placeholder.1 - (bounds.y + (bounds.height - line_height) / 2.0)).abs() < 0.001);

        input.value = "Search conversations".into();
        editor.sync(&input, &typography, &mut text);
        frame.commands.clear();
        editor.paint(bounds, true, &mut text, &mut frame);
        let value = glyph_position(&frame);
        assert!(
            (editor.buffer.try_layout().unwrap().width()
                - editor.placeholder.as_ref().unwrap().content_widths().1)
                .abs()
                < 0.001
        );
        assert_eq!(
            placeholder, value,
            "typing must preserve the placeholder baseline"
        );
        let caret = editor.buffer.cursor_geometry(1.5).unwrap();
        let area = editor.ime_area();
        assert!((area.y - (value.1 + caret.y0 as f32)).abs() < 0.001);
        assert!(frame.commands.iter().any(|command| matches!(command,
            DrawCommand::Fill { rect, color: Color::BLACK, .. }
            if (rect.y - area.y).abs() < 0.001)));

        // Hit testing uses the same translated coordinates as the rendered line.
        editor.pointer(
            Point {
                x: bounds.x,
                y: bounds.y + bounds.height / 2.0,
            },
            false,
            &mut text,
        );
        editor.pointer(
            Point {
                x: bounds.x + bounds.width,
                y: bounds.y + bounds.height / 2.0,
            },
            true,
            &mut text,
        );
        assert_eq!(editor.buffer.selected_text(), Some("Search conversations"));
        frame.commands.clear();
        editor.paint(bounds, true, &mut text, &mut frame);
        let selection = editor.buffer.selection_geometry()[0].0;
        assert!(frame.commands.iter().any(|command| matches!(command,
            DrawCommand::Fill { rect, color, .. }
            if *color == Color::rgb(220, 232, 251)
                && (rect.y - (value.1 + selection.y0 as f32)).abs() < 0.001)));

        // Height changes recompute centering without reshaping the placeholder.
        let shapes = text.shapes;
        let taller = Rect {
            height: 60.0,
            ..bounds
        };
        frame.commands.clear();
        editor.paint(taller, true, &mut text, &mut frame);
        assert!((glyph_position(&frame).1 - value.1 - 10.0).abs() < 0.001);
        assert_eq!(text.shapes, shapes);
        editor.multiline = true;
        frame.commands.clear();
        editor.paint(taller, false, &mut text, &mut frame);
        assert_eq!(
            glyph_position(&frame).1,
            bounds.y,
            "text areas remain top-aligned"
        );
        let spaced_width = editor.buffer.try_layout().unwrap().width();
        editor.sync(
            &input,
            &Typography {
                size: 12.0,
                ..Default::default()
            },
            &mut text,
        );
        frame.commands.clear();
        editor.paint(taller, false, &mut text, &mut frame);
        assert!(editor.buffer.try_layout().unwrap().width() < spaced_width);
        assert_eq!(editor.buffer.selected_text(), Some("Search conversations"));
        assert_eq!(editor.buffer.raw_text(), "Search conversations");
    }
    #[test]
    fn italic_spans_shape_utf16_ranges_and_reset_without_changing_text() {
        let (mut editor, mut text, mut properties) = setup(false);
        properties.value = "😀italic plain".into();
        properties.spans = vec![refract_core::TextSpan {
            start: 2,
            end: 8,
            italic: true,
            ..Default::default()
        }];
        editor.sync(&properties, &Typography::default(), &mut text);
        {
            let mut driver = editor.buffer.driver(&mut text.fonts, &mut text.context);
            let runs: Vec<_> = driver
                .layout()
                .lines()
                .flat_map(|line| line.runs())
                .map(|run| (run.text_range(), run.font_attrs().style))
                .collect();
            let italic: Vec<_> = runs
                .iter()
                .filter(|(_, style)| *style == parley::FontStyle::Italic)
                .map(|(range, _)| range.clone())
                .collect();
            assert_eq!(italic, [4..10]);
            assert!(runs
                .iter()
                .filter(|(range, _)| range.end <= 4 || range.start >= 10)
                .all(|(_, style)| *style == parley::FontStyle::Normal));
        }
        let selection = editor.selection();
        properties.spans.clear();
        editor.sync(&properties, &Typography::default(), &mut text);
        assert_eq!(editor.buffer.raw_text(), "😀italic plain");
        assert_eq!(editor.selection(), selection);
        let mut driver = editor.buffer.driver(&mut text.fonts, &mut text.context);
        assert!(driver
            .layout()
            .lines()
            .flat_map(|line| line.runs())
            .all(|run| run.font_attrs().style == parley::FontStyle::Normal));
    }
}
