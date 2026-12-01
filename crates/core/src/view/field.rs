//! Bound text input and its native control configuration.

use crate::{
    view::Described, ActionContext, Binding, Description, Element, ElementKind, Event, Handler,
    Style, View, ViewContext, ViewError,
};

/// How an editable control chooses its height when no height is specified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FieldSizing {
    /// Use a stable control height (36 pixels, or 96 for multiline fields).
    #[default]
    Fixed,
    /// Grow and shrink with the text at the available width.
    /// Minimum and maximum heights still apply; overflow scrolls internally.
    Content,
}

/// A bound text control. These builders set native control properties directly.
pub struct Field {
    binding: Binding<String>,
    selection: Option<Binding<Option<crate::TextSelection>>>,
    handler: Option<Handler>,
    element: Element,
}

impl crate::view::modifiers::ElementBuilder for Field {
    fn element_mut(&mut self) -> &mut crate::Element {
        &mut self.element
    }
    fn handler_mut(&mut self) -> &mut Option<Handler> {
        &mut self.handler
    }
}

impl Field {
    crate::view::modifiers::element_modifiers!(pub Self, crate::view::modifiers::configure);
    crate::view::modifiers::event_modifiers!(pub Self, crate::view::modifiers::configure_handler);
    crate::view::modifiers::focus_modifiers!(pub Self, crate::view::modifiers::configure_focus);
    crate::view::modifiers::text_modifiers!(pub Self, crate::view::modifiers::configure);

    /// Allow multiple lines. Defaults to false.
    ///
    /// Multiline fields insert a newline on Enter and submit on Command/Ctrl+Enter.
    /// Changing modes remounts the host control while retaining the bound value;
    /// focus, selection, undo history, and active composition are reset.
    pub fn multiline(mut self, value: bool) -> Self {
        self.element.input.as_mut().expect("field input").multiline = value;
        self
    }

    /// Choose height sizing independently of plain or styled editing.
    /// Explicit height and fill height take precedence. Changing sizing retains
    /// the editor, including focus, selection, and active composition.
    pub fn sizing(mut self, sizing: FieldSizing) -> Self {
        self.element.input.as_mut().expect("field input").sizing = sizing;
        self
    }

    /// Replace the style of the editable control.
    pub fn style(mut self, style: Style) -> Self {
        self.element.style = style;
        self
    }

    /// Submit without inserting a newline. IME composition never submits.
    pub fn on_submit(mut self, action: impl Fn(&mut ActionContext<'_>) + 'static) -> Self {
        crate::view::modifiers::append_handler(
            &mut self.handler,
            Handler::new(move |cx, event| {
                if matches!(event, Event::Submit) {
                    action(cx);
                }
            }),
        );
        self
    }

    /// Observe user edits after the binding updates; programmatic writes do not emit input.
    pub fn on_input(mut self, action: impl Fn(&mut ActionContext<'_>, &str) + 'static) -> Self {
        crate::view::modifiers::append_handler(
            &mut self.handler,
            Handler::new(move |cx, event| {
                if let Event::Input(value) = event {
                    action(cx, value);
                }
            }),
        );
        self
    }

    /// Set the hint displayed when the editable value is empty.
    pub fn placeholder(mut self, value: impl Into<String>) -> Self {
        self.element
            .input
            .as_mut()
            .expect("field input")
            .placeholder = Some(value.into());
        self
    }

    /// Override placeholder text color on both native and web hosts.
    pub fn placeholder_color(mut self, color: impl Into<Option<crate::Color>>) -> Self {
        self.element
            .input
            .as_mut()
            .expect("field input")
            .placeholder_color = color.into();
        self
    }

    /// Bind the caret or directional selection without remounting the editor.
    /// `None` leaves selection under host control. Hosts observe user selection
    /// changes and publish the current range before editing commands.
    pub fn selection(mut self, value: Binding<Option<crate::TextSelection>>) -> Self {
        self.selection = Some(value);
        self
    }

    /// Set the host selection background without changing its range or caret.
    /// Pass `None` to restore the host default. Applies to plain and styled fields.
    pub fn selection_color(mut self, color: impl Into<Option<crate::Color>>) -> Self {
        self.element
            .input
            .as_mut()
            .expect("field input")
            .selection_color = color.into();
        self
    }

    /// Show the host caret and selection by default. Disable their presentation
    /// when the application paints its own selection. The logical range, focus,
    /// selection observations, and editing behavior remain under host control.
    pub fn selection_visible(mut self, visible: bool) -> Self {
        self.element
            .input
            .as_mut()
            .expect("field input")
            .selection_visible = visible;
        self
    }

    /// Opt into styled editing with application-owned UTF-16 formatting spans.
    /// Supply an empty vector for an unformatted rich field; mode stays stable.
    pub fn text_spans(mut self, spans: Vec<crate::TextSpan>) -> Self {
        let input = self.element.input.as_mut().expect("field input");
        input.rich_text = true;
        input.spans = spans;
        self
    }

    /// Decorate multiple UTF-16 ranges without changing selection or formatting.
    /// Opts into styled editing even when empty, so clearing decorations retains
    /// the editor, focus, selection, and active composition.
    pub fn text_highlights(mut self, highlights: Vec<crate::TextHighlight>) -> Self {
        let input = self.element.input.as_mut().expect("field input");
        input.rich_text = true;
        input.highlights = highlights;
        self
    }

    /// Decorate a text range with an explicit color without moving or hiding the
    /// host selection. On web, this requires a styled field enabled with `text_spans`.
    pub fn text_highlight(mut self, highlight: Option<crate::TextHighlight>) -> Self {
        self.element.input.as_mut().expect("field input").highlight = highlight;
        self
    }
}

impl View for Field {
    fn body(&self, cx: &mut ViewContext<'_>) -> Result<impl View, ViewError> {
        let mut element = self.element.clone();
        // Reading during body evaluation subscribes this control to model changes.
        let input = element.input.as_mut().expect("field input");
        input.value = cx.read(&self.binding);
        input.selection = self
            .selection
            .as_ref()
            .and_then(|selection| cx.read(selection));

        // Native edits travel back through the same binding. Equal values do not
        // trigger another graph invalidation.
        let value = self.binding.clone();
        let selection = self.selection.clone();
        let callbacks = self.handler.clone();
        let focus = callbacks.as_ref().and_then(|h| h.focus.clone());
        let mut handler = Handler::new(move |cx, e| {
            if let (Some(binding), Event::TextSelection(range)) = (&selection, e) {
                binding.set_if_changed(cx.runtime(), Some(*range));
            }
            if let Event::Input(v) = e {
                value.set_if_changed(cx.runtime(), v.clone())
            }
            if let Some(callbacks) = &callbacks {
                callbacks(cx, e);
            }
        });
        handler.focus = focus;
        Ok(Described(Description::Element(
            Box::new(element),
            Vec::new(),
            Some(handler),
        )))
    }
}

/// Edit a bound string. Use `.multiline(true)` to allow line breaks.
pub fn field(value: Binding<String>) -> Field {
    Field {
        binding: value,
        selection: None,
        handler: None,
        element: Element::new(ElementKind::TextInput),
    }
}
