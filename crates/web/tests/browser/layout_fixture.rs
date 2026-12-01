//! Alignment, sibling stacking, live updates, and prerender adoption in a browser.
#![cfg(target_arch = "wasm32")]
use refract_core::prelude::*;
use refract_web::{Mount, MountOptions, PrerenderOptions};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct LayoutFixture(Mount);

#[wasm_bindgen]
impl LayoutFixture {
    pub fn hydrated(&self) -> bool {
        self.0.hydrated()
    }

    pub fn last_error(&self) -> Option<String> {
        self.0.last_error()
    }

    pub fn dispose(&self) {
        self.0.dispose();
    }
}

fn application() -> impl View {
    view_fn(|cx| {
        let step = cx.state("step", || 0_usize);
        let stacking = cx.state("stacking", || 0_usize);
        let z_index = [2, -2, 0][cx.read(&stacking) % 3];
        let alignments = [Alignment::Start, Alignment::Center, Alignment::End];
        let index = cx.read(&step) % 9;
        Ok(v_stack()
            .gap(20.0)
            .child(
                z_stack()
                    .alignment(alignments[index / 3], alignments[index % 3])
                    .width(200.0)
                    .height(100.0)
                    .label("aligned")
                    .child(
                        view()
                            .width(40.0)
                            .height(20.0)
                            .background(Color::BLUE)
                            .label("back")
                            .on_press(|_| {}),
                    )
                    .child(
                        view()
                            .width(40.0)
                            .height(20.0)
                            .background(Color::WHITE)
                            .label("front")
                            .on_press(|_| {}),
                    )
                    .modify(false, |element| {
                        element.style.padding = Insets::all(10.0);
                        element.style.border = Some(Border::all(2.0, Color::BLACK));
                    }),
            )
            .child(
                z_stack()
                    .width(200.0)
                    .height(100.0)
                    .label("default")
                    .child(view().background(Color::BLUE).label("stretched"))
                    .child(
                        view()
                            .width(40.0)
                            .height(20.0)
                            .background(Color::WHITE)
                            .label("sized"),
                    ),
            )
            .child(
                h_stack()
                    .label("stacking")
                    .child(
                        view()
                            .width(40.0)
                            .height(40.0)
                            .background(Color::BLUE)
                            .label("stack-first")
                            .z_index(z_index)
                            .on_press(|_| {}),
                    )
                    .child(
                        view()
                            .width(40.0)
                            .height(40.0)
                            .background(Color::WHITE)
                            .label("stack-second")
                            .offset(-40.0, 0.0)
                            .on_press(|_| {}),
                    ),
            )
            .child(
                h_stack()
                    .child(
                        view()
                            .width(80.0)
                            .height(40.0)
                            .background(Color::BLACK)
                            .child(
                                view()
                                    .width(80.0)
                                    .height(40.0)
                                    .background(Color::BLUE)
                                    .label("nested-child")
                                    .z_index(z_index * 100)
                                    .on_press(|_| {}),
                            ),
                    )
                    .child(
                        view()
                            .width(40.0)
                            .height(40.0)
                            .background(Color::WHITE)
                            .label("nested-front")
                            .offset(-40.0, 0.0)
                            .z_index(1)
                            .on_press(|_| {}),
                    ),
            )
            .child(
                text("Next stacking order")
                    .label("next-stacking")
                    .on_press(move |cx| stacking.update(cx.runtime(), |n| *n += 1)),
            )
            .child(
                text("Next alignment")
                    .label("next")
                    .on_press(move |cx| step.update(cx.runtime(), |n| *n += 1)),
            ))
    })
}

#[wasm_bindgen]
pub fn start_layout_fixture(host: web_sys::Element) -> Result<LayoutFixture, JsValue> {
    let html = refract_web::prerender(application(), PrerenderOptions::default())
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    host.set_inner_html(&html);
    refract_web::hydrate(host, application(), MountOptions::default()).map(LayoutFixture)
}

#[wasm_bindgen]
pub struct FieldFixture(refract_web::InputMount<(State<String>, State<u8>)>);

#[wasm_bindgen]
impl FieldFixture {
    pub fn configure(&self, value: String, mode: u8) -> Result<(), JsValue> {
        self.0.update_inputs(move |(text, sizing), rt| {
            text.set(rt, value);
            sizing.set(rt, mode);
        })
    }
    pub fn last_error(&self) -> Option<String> {
        self.0.mount().last_error()
    }
    pub fn dispose(&self) {
        self.0.mount().dispose();
    }
}

#[wasm_bindgen]
pub fn start_field_fixture(host: web_sys::Element, shadow: bool) -> Result<FieldFixture, JsValue> {
    refract_web::mount_with_inputs(
        host,
        MountOptions {
            shadow,
            ..Default::default()
        },
        |rt| {
            let text = State::new(rt, "First\nsecond\nthird".to_string());
            let mode = State::new(rt, 0_u8);
            let handles = (text.clone(), mode.clone());
            let view = view_fn(move |cx| {
                let mode = cx.read_state(&mode);
                let single = cx.state("single", || "Short".to_owned());
                let mut content = v_stack();
                for rich in [false, true] {
                    for multiline in [false, true] {
                        let editor = field(if multiline {
                            text.binding()
                        } else {
                            single.clone()
                        })
                        .multiline(multiline)
                        .sizing(if mode == 0 {
                            FieldSizing::Fixed
                        } else {
                            FieldSizing::Content
                        })
                        .label(format!("{rich}-{multiline}"))
                        .style(refract_core::Style {
                            width: if mode == 6 { None } else { Some(200.0) },
                            fill_width: mode == 6,
                            line_height: Some(24.0),
                            min_height: (mode == 2).then_some(90.0),
                            max_height: (mode == 3).then_some(40.0),
                            height: (mode == 4).then_some(50.0),
                            fill_height: mode == 5,
                            ..Default::default()
                        });
                        let editor = if rich {
                            editor.text_spans(vec![])
                        } else {
                            editor
                        };
                        content = content.child(v_stack().height(160.0).child(editor));
                    }
                }
                Ok(content)
            });
            (view, handles)
        },
    )
    .map(FieldFixture)
}
