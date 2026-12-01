//! Focus recovery in the real DOM, including notifications during host patches.
#![cfg(target_arch = "wasm32")]
use refract_core::prelude::*;
use refract_web::{Mount, MountOptions};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct FocusFixture(Mount);

#[wasm_bindgen]
impl FocusFixture {
    pub fn hydrated(&self) -> bool {
        self.0.hydrated()
    }

    pub fn last_error(&self) -> Option<String> {
        self.0.last_error()
    }
}

#[wasm_bindgen]
pub fn start_focus_fixture(host: web_sys::Element) -> Result<FocusFixture, JsValue> {
    let app = view_fn(|cx| {
        let flags = cx.state("flags", || 0_u8);
        let log = cx.state("log", String::new);
        let bits = cx.read(&flags);
        let mut content = v_stack();
        for name in ["a", "b", "c"] {
            if bits & 8 != 0 || (name == "b" && bits & 1 != 0) {
                continue;
            }
            if name == "c" {
                content = content.child(view().height(100.0).key("gap"));
            }
            let log = log.clone();
            content = content.child(
                text(name)
                    .label(name)
                    .focusable(!(name == "a" && bits & 4 != 0))
                    .disabled(name == "c" && bits & 2 != 0)
                    .height(40.0)
                    .on_focus_change(move |cx, focused| {
                        log.update(cx.runtime(), |log| {
                            log.push_str(&format!("{name}:{focused};"))
                        });
                    })
                    .key(name),
            );
        }
        let mut root = v_stack().child(scroll_view(content).height(70.0).width(200.0));
        for (name, bits) in [
            ("remove-b", 1),
            ("disable-c", 3),
            ("skip-a", 7),
            ("clear", 8),
            ("reset", 0),
        ] {
            let flags = flags.clone();
            root = root.child(
                text(name)
                    .label(name)
                    .on_press(move |cx| flags.set(cx.runtime(), bits))
                    .focusable(false),
            );
        }
        Ok(root.child(text(cx.read(&log)).label("log")))
    });
    refract_web::mount(host, app, MountOptions::default()).map(FocusFixture)
}

#[wasm_bindgen]
pub fn start_binding_fixture(host: web_sys::Element) -> Result<FocusFixture, JsValue> {
    let app = view_fn(|cx| {
        let focus = cx.state("focus", || None::<u8>);
        let draft = cx.state("draft", String::new);
        let within = cx.state("within", || false);
        let log = cx.state("log", String::new);
        let disabled = cx.state("disabled", || false);
        let active = cx.read(&within);
        let observed = focus.clone();
        let enter_log = log.clone();
        let group = v_stack()
            .label("group")
            .background(if active { Color::WHITE } else { Color::BLACK })
            .on_focus_within_change(move |cx, active| {
                within.set_if_changed(cx.runtime(), active);
                enter_log.update(cx.runtime(), |log| log.push_str(&format!("{active};")));
            })
            .child(field(draft).label("editor").focused_value(focus.clone(), 1))
            .child(
                text("Custom target")
                    .label("custom")
                    .focused_value(focus.clone(), 2)
                    .disabled(cx.read(&disabled)),
            );
        let mut root = v_stack().child(group);
        for (label, value) in [
            ("focus-editor", Some(1)),
            ("focus-custom", Some(2)),
            ("focus-invalid", Some(99)),
            ("blur", None),
        ] {
            let focus = focus.clone();
            root = root.child(
                text(label)
                    .label(label)
                    .on_press(move |cx| focus.set(cx.runtime(), value))
                    .focusable(false),
            );
        }
        root = root.child(
            text("disable-custom")
                .label("disable-custom")
                .on_press(move |cx| disabled.set(cx.runtime(), true))
                .focusable(false),
        );
        Ok(root
            .child(text(format!("{:?}", cx.read(&observed))).label("selection"))
            .child(text(cx.read(&log)).label("within-log")))
    });
    refract_web::mount(host, app, MountOptions::default()).map(FocusFixture)
}

fn style_application() -> impl View {
    view_fn(|cx| {
        let mode = cx.state("mode", || 0_u8);
        let value = cx.state("value", || "Editable".to_owned());
        let selected = cx.read(&mode);
        let custom = selected == 1;
        let editor = field(value)
            .label("style-editor")
            .style(refract_core::Style {
                focus_ring: match selected {
                    1 => Some(FocusRing::new(Color::BLACK, 4.0, 6.0)),
                    2 => Some(FocusRing::default()),
                    _ => None,
                },
                ..Default::default()
            });
        let mut root = v_stack().child(
            v_stack()
                .label("style-parent")
                .focus_ring(FocusRing::none())
                .focus_within(FocusRing::new(Color::BLACK, 3.0, 4.0))
                .child(editor)
                .child(view().label("style-box").modify(false, move |e| {
                    if custom {
                        e.style.layout = refract_core::Layout::Row;
                        e.style.grow = 2.0;
                        e.style.padding = Insets::all(12.0);
                        e.style.radius = CornerRadii::all(6.0);
                        e.style.z_index = 5;
                    }
                })),
        );
        for (label, value) in [
            ("custom-styles", 1),
            ("explicit-defaults", 2),
            ("reset-styles", 0),
        ] {
            let mode = mode.clone();
            root = root.child(
                text(label)
                    .label(label)
                    .on_press(move |cx| mode.set(cx.runtime(), value)),
            );
        }
        Ok(root)
    })
}

#[wasm_bindgen]
pub fn start_style_fixture(host: web_sys::Element, shadow: bool) -> Result<FocusFixture, JsValue> {
    let html = refract_web::prerender(
        style_application(),
        refract_web::PrerenderOptions {
            shadow,
            ..Default::default()
        },
    )
    .map_err(|error| JsValue::from_str(&error.to_string()))?;
    host.set_inner_html(&html);
    refract_web::hydrate(
        host,
        style_application(),
        MountOptions {
            shadow,
            ..Default::default()
        },
    )
    .map(FocusFixture)
}

#[wasm_bindgen]
pub fn start_recovery_fixture(host: web_sys::Element) -> Result<FocusFixture, JsValue> {
    let app = view_fn(|cx| {
        let removed = cx.state("removed", || false);
        let focus = cx.state("focus", || None::<u8>);
        let log = cx.state("log", String::new);
        let mut content = v_stack();
        for id in 0..3 {
            if id == 1 && cx.read(&removed) {
                continue;
            }
            if id == 2 {
                content = content.child(view().height(400.0).key("spacer"));
            }
            let log = log.clone();
            content = content.child(
                text(format!("target-{id}"))
                    .label(format!("target-{id}"))
                    .focusable(true)
                    .focused_value(focus.clone(), id)
                    .height(40.0)
                    .on_focus_change(move |cx, active| {
                        log.update(cx.runtime(), |log| log.push_str(&format!("{id}:{active};")));
                    })
                    .key(id),
            );
        }
        Ok(v_stack()
            .child(
                scroll_view(content)
                    .height(100.0)
                    .width(200.0)
                    .anchoring(ScrollAnchoring::None)
                    .label("viewport"),
            )
            .child(
                text("Remove and focus first")
                    .label("replace-focus")
                    .focusable(false)
                    .on_press(move |cx| {
                        removed.set(cx.runtime(), true);
                        focus.set(cx.runtime(), Some(0));
                    }),
            )
            .child(text(cx.read(&log)).label("recovery-log")))
    });
    refract_web::mount(host, app, MountOptions::default()).map(FocusFixture)
}
