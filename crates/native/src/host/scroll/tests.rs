use super::*;
use crate::renderer::Point;
use refract::prelude::*;
use refract_core::App;

fn setup(view: impl View) -> (App, Host) {
    let mut app = App::new(view);
    let mut host = Host::new().unwrap();
    let pending = app.prepare().unwrap().unwrap();
    host.apply(&pending.update).unwrap();
    app.commit(pending).unwrap();
    paint(&mut host);
    (app, host)
}

fn paint(host: &mut Host) {
    host.frame(600.0, 400.0, 2.0, Color::WHITE).unwrap();
}

fn pane() -> impl View {
    v_stack()
        .children((0..12).map(|i| text(format!("row {i}")).height(40.0)))
        .width(180.0)
        .height(100.0)
        .scrollable()
}

#[test]
fn field_event_geometry_tracks_overflow_and_current_scroll_offset() {
    let (mut app, mut host) = setup(view_fn(|cx| {
        let value = cx.state("value", || "A long line of text ".repeat(30));
        Ok(field(value).width(180.0).height(38.0))
    }));
    let id = host.roots[0];
    let metrics = host.geometry(id).unwrap().scroll.unwrap();
    assert!(metrics.max_offset().x > 0.0);
    let rect = host.entries[&id].rect;
    assert!(host.scroll(
        Point {
            x: rect.x + 10.0,
            y: rect.y + 10.0
        },
        Point { x: -50.0, y: 0.0 },
    ));
    assert_eq!(host.geometry(id).unwrap().scroll.unwrap().offset.x, 50.0);
    app.set_view(
        view_fn(|cx| {
            let value = cx.state("value", || "Fits".to_owned());
            Ok(field(value).width(180.0).height(38.0))
        })
        .key("short"),
    );
    let pending = app.prepare().unwrap().unwrap();
    host.apply(&pending.update).unwrap();
    app.commit(pending).unwrap();
    paint(&mut host);
    assert_eq!(
        host.geometry(host.roots[0])
            .unwrap()
            .scroll
            .unwrap()
            .max_offset()
            .x,
        0.0
    );
}

#[test]
fn precise_deltas_capture_a_pane_and_do_not_create_graph_or_layout_work() {
    let (mut app, mut host) = setup(h_stack().child(pane()).child(pane()));
    let bars = host.scrolling.bars.clone();
    assert_eq!(bars.len(), 2);
    let point = |bar: Scrollbar| Point {
        x: bar.track.x - 40.0,
        y: bar.track.y + 20.0,
    };
    let delta = Point { x: 0.0, y: -17.25 };
    let stats = host.stats();
    assert!(host.scroll_event(point(bars[0]), delta, TouchPhase::Started, true));
    assert!(host.scroll_event(point(bars[1]), delta, TouchPhase::Moved, true));
    assert_eq!(host.entries[&bars[0].target].scroll.y, 34.5);
    assert_eq!(
        host.geometry(bars[0].target)
            .unwrap()
            .scroll
            .unwrap()
            .offset
            .y,
        34.5
    );
    assert_eq!(host.entries[&bars[1].target].scroll.y, 0.0);
    host.scroll_event(point(bars[1]), Point::default(), TouchPhase::Ended, true);
    assert!(host.scroll_event(point(bars[1]), delta, TouchPhase::Started, true));
    assert_eq!(host.entries[&bars[1].target].scroll.y, 17.25);
    // Devices without phase-end events must not retain capture forever.
    host.scrolling.last_event = Some(Instant::now() - Duration::from_secs(1));
    assert!(host.scroll_event(point(bars[0]), delta, TouchPhase::Moved, true));
    assert_eq!(host.entries[&bars[0].target].scroll.y, 51.75);
    paint(&mut host);
    assert_eq!(host.stats().layout_passes, stats.layout_passes);
    assert_eq!(host.stats().text_shapes, stats.text_shapes);
    assert!(app.prepare().unwrap().is_none());
}

#[test]
fn scrollbar_capture_clamps_outside_window_and_survives_resize() {
    let (_, mut host) = setup(pane());
    let bar = host.scrolling.bars[0];
    assert!(host.scrollbar_press(Point {
        x: bar.thumb.x + 4.0,
        y: bar.thumb.y + 4.0
    }));
    host.frame(400.0, 300.0, 1.0, Color::WHITE).unwrap();
    assert!(host.scrollbar_drag(Point {
        x: -500.0,
        y: 10000.0
    }));
    assert_eq!(host.entries[&bar.target].scroll.y, bar.max);
    assert!(host.scrollbar_release());
    assert!(!host.scrollbar_drag(Point::default()));
    assert!(!host.scroll_event(
        Point::default(),
        Point {
            x: f32::NAN,
            y: 1.0
        },
        TouchPhase::Moved,
        true
    ));
}

#[test]
fn discrete_wheels_chain_at_boundaries_and_covered_bars_do_not_capture() {
    let (_, mut host) = setup(
        v_stack()
            .child(pane())
            .child(text("tail").height(300.0))
            .width(200.0)
            .height(120.0)
            .scrollable(),
    );
    let inner = host.scrolling.bars[0];
    let outer = host.scrolling.bars[1];
    let point = Point {
        x: inner.track.x - 40.0,
        y: inner.track.y + 10.0,
    };
    host.entries.get_mut(&inner.target).unwrap().scroll.y = inner.max;
    assert!(host.scroll(point, Point { x: 0.0, y: -20.0 }));
    assert_eq!(host.entries[&outer.target].scroll.y, 20.0);
    let (_, mut host) = setup(
        z_stack()
            .child(pane())
            .child(text("cover").width(180.0).height(100.0)),
    );
    let bar = host.scrolling.bars[0];
    assert!(!host.scrollbar_press(Point {
        x: bar.thumb.x + 4.0,
        y: bar.thumb.y + 4.0
    }));
}

#[test]
fn no_overflow_means_no_scrollbar_and_removed_capture_is_safe() {
    let (_, host) = setup(
        text("fits")
            .width(180.0)
            .height(100.0)
            .scrollable()
            .axis(Axis::Both),
    );
    assert!(host.scrolling.bars.is_empty());
    let (_, mut host) = setup(pane());
    let bar = host.scrolling.bars[0];
    let point = Point {
        x: bar.thumb.x + 4.0,
        y: bar.thumb.y + 4.0,
    };
    assert!(host.scrollbar_press(point));
    host.entries.remove(&bar.target);
    assert!(!host.scrollbar_drag(point));
    assert!(!host.scrollbar_hit(point));
}

#[test]
fn zero_delta_trackpad_phases_do_not_reveal_scrollbars() {
    let (_, mut host) = setup(pane());
    let bar = host.scrolling.bars[0];
    let point = Point {
        x: bar.track.x - 20.0,
        y: bar.track.y + 10.0,
    };
    for phase in [
        TouchPhase::Started,
        TouchPhase::Moved,
        TouchPhase::Ended,
        TouchPhase::Cancelled,
    ] {
        // A zero-delta notification can also arrive during a captured gesture.
        host.scrolling.target = Some(bar.target);
        assert!(!host.scroll_event(point, Point::default(), phase, true));
        paint(&mut host);
        assert!(host.scrollbar_deadline().is_none());
        assert_eq!(host.entries[&bar.target].scroll, Point::default());
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            assert!(host.scrolling.target.is_none());
        }
    }
    assert!(host.scroll_event(point, Point { x: 0.0, y: -10.0 }, TouchPhase::Started, true));
    paint(&mut host);
    assert!(
        host.scrollbar_deadline().is_some(),
        "real movement still reveals the bars"
    );
}

#[test]
fn auto_hide_is_paint_only_and_removed_scrollbars_drop_their_deadlines() {
    let (mut app, mut host) = setup(pane());
    let bar = host.scrolling.bars[0];
    let point = Point {
        x: bar.track.x - 20.0,
        y: bar.track.y + 10.0,
    };
    let stats = host.stats();
    assert!(host.scrollbar_deadline().is_none(), "hidden at rest");
    assert!(host.scroll(point, Point { x: 0.0, y: -20.0 }));
    let now = Instant::now();
    host.frame_at(600.0, 400.0, 2.0, Color::WHITE, now).unwrap();
    assert!(host.scrollbar_deadline().unwrap() > now);
    host.frame_at(
        600.0,
        400.0,
        2.0,
        Color::WHITE,
        now + Duration::from_secs(2),
    )
    .unwrap();
    assert!(
        host.scrollbar_deadline().is_none(),
        "no continuous redraw once faded"
    );
    assert_eq!(host.stats().layout_passes, stats.layout_passes);
    assert_eq!(host.stats().text_shapes, stats.text_shapes);
    assert!(app.prepare().unwrap().is_none());
    // Hidden edges remain discoverable. Hover and capture suspend auto-hide.
    let edge = Point {
        x: bar.track.x + 4.0,
        y: bar.track.y + 10.0,
    };
    assert!(host.scrollbar_pointer(Some(edge)));
    assert!(host.scrollbar_press(edge));
    host.frame_at(
        600.0,
        400.0,
        2.0,
        Color::WHITE,
        now + Duration::from_secs(3),
    )
    .unwrap();
    let presentation = &host.scrolling.presentation[&(bar.target, true)];
    assert_eq!(presentation.opacity(now + Duration::from_secs(30)), 1.0);
    host.scrollbar_release();
    host.scrollbar_pointer(None);
    paint(&mut host);
    assert!(host.scrollbar_deadline().is_some());
    app.set_view(text("removed"));
    let pending = app.prepare().unwrap().unwrap();
    host.apply(&pending.update).unwrap();
    app.commit(pending).unwrap();
    paint(&mut host);
    assert!(host.scrolling.presentation.is_empty());
    assert!(host.scrollbar_deadline().is_none());
}

#[test]
fn resize_keeps_hidden_scrollbars_hidden_after_clamping_or_following() {
    for follow in [ScrollFollow::None, ScrollFollow::EndWhenPinned] {
        let (_, mut host) = setup(
            v_stack()
                .children((0..20).map(|i| text(format!("line {i}")).height(40.0)))
                .scrollable()
                .initial_position(ScrollPosition::End)
                .follow(follow)
                .width(180.0)
                .fill_height()
                .grow(1.0)
                .min_height(0.0),
        );
        let id = host.scrolling.bars[0].target;
        let now = Instant::now();
        host.scrolling.reveal(id, now);
        let hidden = now + Duration::from_secs(2);
        host.frame_at(600.0, 400.0, 2.0, Color::WHITE, hidden)
            .unwrap();
        assert!(host.scrollbar_deadline().is_none());
        let previous_offset = host.entries[&id].scroll.y;

        // Enlarging clamps the offset; shrinking follows the end only when
        // requested. Neither adjustment is user scroll activity.
        for height in [500.0, 300.0] {
            host.frame_at(600.0, height, 2.0, Color::WHITE, hidden)
                .unwrap();
            assert_ne!(host.entries[&id].scroll.y, previous_offset);
            assert_eq!(
                host.scrolling.presentation[&(id, true)].opacity(hidden),
                0.0
            );
            assert!(host.scrollbar_deadline().is_none());
            // The new offset is recorded, so the following paint stays quiet.
            host.frame_at(600.0, height, 2.0, Color::WHITE, hidden)
                .unwrap();
            assert!(host.scrollbar_deadline().is_none());
        }

        let bar = host.scrolling.bars[0];
        let edge = Point {
            x: bar.track.x + 4.0,
            y: bar.track.y + 10.0,
        };
        assert!(!host.reconcile_scrollbar_hover(Some(edge)));
        assert_eq!(
            host.scrolling.presentation[&(id, true)].opacity(hidden),
            0.0
        );

        // Real pointer movement still discovers the hidden edge, and layout
        // reconciliation can release it when the edge moves away.
        assert!(host.scrollbar_pointer(Some(edge)));
        assert_eq!(
            host.scrolling.presentation[&(id, true)].opacity(hidden),
            1.0
        );
        assert!(host.reconcile_scrollbar_hover(None));

        // Actual scrolling remains an explicit reveal even on a resize frame.
        let point = Point {
            x: bar.track.x - 20.0,
            y: bar.track.y + 10.0,
        };
        assert!(host.scroll(point, Point { x: 0.0, y: 20.0 }));
        let activity = Instant::now();
        host.frame_at(600.0, 350.0, 2.0, Color::WHITE, activity)
            .unwrap();
        assert_eq!(
            host.scrolling.presentation[&(id, true)].opacity(activity),
            1.0
        );
    }
}

#[test]
fn resize_and_thumb_animation_rebase_capture_without_moving_content() {
    let (_, mut host) = setup(
        v_stack()
            .children((0..20).map(|i| text(format!("line {i}")).height(40.0)))
            .scrollable()
            .width(180.0)
            .fill_height()
            .grow(1.0)
            .min_height(0.0),
    );
    let id = host.scrolling.bars[0].target;
    host.entries.get_mut(&id).unwrap().scroll.y = 100.0;
    paint(&mut host);
    let bar = host.scrolling.bars[0];
    let point = Point {
        x: bar.thumb.x + 4.0,
        y: bar.thumb.y + bar.thumb.height * 0.75,
    };
    host.scrollbar_press(point);
    let offset = host.entries[&bar.target].scroll.y;
    let now = Instant::now();
    host.frame_at(600.0, 300.0, 2.0, Color::WHITE, now).unwrap();
    host.scrollbar_drag(point);
    assert!((host.entries[&bar.target].scroll.y - offset).abs() < 0.001);
    host.frame_at(
        600.0,
        300.0,
        2.0,
        Color::WHITE,
        now + Duration::from_millis(70),
    )
    .unwrap();
    host.scrollbar_drag(point);
    assert!((host.entries[&bar.target].scroll.y - offset).abs() < 0.001);
    host.frame_at(
        600.0,
        300.0,
        2.0,
        Color::WHITE,
        now + Duration::from_millis(200),
    )
    .unwrap();
    host.scrollbar_drag(point);
    assert!((host.entries[&bar.target].scroll.y - offset).abs() < 0.001);
    let final_bar = host.scrolling.bars[0];
    let expected = final_bar.track.height * 300.0 / (300.0 + final_bar.max);
    assert!((final_bar.thumb.height - expected).abs() < 0.001);
}

#[test]
fn document_shell_scrolls_over_inline_fields_and_page_margins() {
    let document = refract::view_fn(|cx| {
        let value = cx.state("text", || "An inline block".to_string());
        Ok(v_stack()
            .child(text("Page title").height(80.0))
            .children((0..30).map(|i| field(value.clone()).multiline(true).height(30.0).key(i)))
            .padding(40.0)
            .scrollable()
            .label("Document viewport")
            .fill_width()
            .fill_height())
    });
    let (_, mut host) = setup(
        z_stack()
            .alignment(Alignment::Start, Alignment::Start)
            .child(
                h_stack()
                    .child(v_stack().width(150.0).fill_height())
                    .child(
                        v_stack()
                            .child(text("Toolbar").height(48.0))
                            .child(document.grow(1.0).min_height(0.0))
                            .grow(1.0)
                            .min_width(0.0)
                            .fill_height(),
                    )
                    .fill_width()
                    .fill_height(),
            )
            .fill_width()
            .fill_height()
            .focusable(true),
    );
    let viewport = *host
        .entries
        .iter()
        .find(|(_, e)| e.element.label.as_deref() == Some("Document viewport"))
        .unwrap()
        .0;
    assert!(
        host.entries[&viewport].scroll_max.y > 400.0,
        "document should overflow: {:?}",
        host.entries[&viewport].scroll_max
    );
    assert!(host.scroll(Point { x: 170.0, y: 250.0 }, Point { x: 0.0, y: -50.0 }));
    assert_eq!(host.entries[&viewport].scroll.y, 50.0);
    assert!(host.scroll(Point { x: 250.0, y: 250.0 }, Point { x: 0.0, y: -50.0 }));
    assert!(host.entries[&viewport].scroll.y >= 50.0);
}

#[test]
fn content_fields_follow_wrapped_content_height() {
    for rich in [false, true] {
        let (mut app, mut host) = setup(view_fn(move |cx| {
            let value = cx.state("value", || {
                "A rich field should measure its wrapped text instead of estimating height \
             from character count. The editor layout determines how many lines fit \
             across the available width, including styled spans and newlines."
                    .to_owned()
            });
            let editor = field(value);
            let editor = if rich {
                editor.text_spans(vec![])
            } else {
                editor
            };
            Ok(editor
                .multiline(true)
                .sizing(FieldSizing::Content)
                .width(420.0)
                .font_size(16.0)
                .line_height(24.0)
                .min_height(24.0))
        }));
        let id = host.roots[0];
        let initial = host.entries[&id].rect.height;
        assert!(initial > 24.0);
        assert_eq!(
            host.geometry(id).unwrap().scroll.unwrap().max_offset().y,
            0.0
        );
        app.dispatch(id, refract_core::Event::Input("Short\nsecond line".into()));
        let pending = app.prepare().unwrap().unwrap();
        host.apply(&pending.update).unwrap();
        app.commit(pending).unwrap();
        paint(&mut host);
        let short = host.entries[&id].rect.height;
        assert!(short < initial);
        assert!(
            (short - 48.0).abs() < 1.0,
            "two lines should occupy 48px, got {short}"
        );
        assert_eq!(
            host.geometry(id).unwrap().scroll.unwrap().max_offset().y,
            0.0
        );
    }
}

#[test]
fn rich_field_measurement_tracks_inherited_typography_and_explicit_height() {
    let content = |line_height, height| {
        v_stack()
            .child(view_fn(move |cx| {
                let value = cx.state("value", || "First\nsecond".to_owned());
                let editor = field(value)
                    .multiline(true)
                    .text_spans(vec![])
                    .sizing(FieldSizing::Content)
                    .width(420.0);
                Ok(if let Some(height) = height {
                    editor.height(height)
                } else {
                    editor
                })
            }))
            .modify(false, move |e| e.style.line_height = Some(line_height))
    };
    let (mut app, mut host) = setup(content(24.0, None));
    let id = host.entries[&host.roots[0]].children[0];
    for (line_height, height, expected) in [
        (24.0, None, 48.0),
        (32.0, None, 64.0),
        (32.0, Some(40.0), 40.0),
        (24.0, None, 48.0),
    ] {
        app.set_view(content(line_height, height));
        if let Some(pending) = app.prepare().unwrap() {
            host.apply(&pending.update).unwrap();
            app.commit(pending).unwrap();
        }
        paint(&mut host);
        let measured = host.entries[&id].rect.height;
        assert!(
            (measured - expected).abs() < 1.0,
            "expected {expected}, got {measured}"
        );
    }
}

#[test]
fn field_sizing_retains_identity_and_respects_constraints() {
    for rich in [false, true] {
        for multiline in [false, true] {
            let content = move |sizing, min, max, height, fill| {
                view_fn(move |cx| {
                    let value = cx.state("value", || {
                        if multiline {
                            "First\nsecond\nthird"
                        } else {
                            "Short"
                        }
                        .to_owned()
                    });
                    let editor = field(value).multiline(multiline).sizing(sizing);
                    let editor = if rich {
                        editor.text_spans(vec![])
                    } else {
                        editor
                    };
                    Ok(v_stack()
                        .height(160.0)
                        .child(editor.style(refract_core::Style {
                            width: Some(200.0),
                            line_height: Some(24.0),
                            min_height: min,
                            max_height: max,
                            height,
                            fill_height: fill,
                            ..Default::default()
                        })))
                })
            };
            let (mut app, mut host) = setup(content(FieldSizing::Fixed, None, None, None, false));
            let id = host.entries[&host.roots[0]].children[0];
            assert_eq!(
                host.entries[&id].rect.height,
                if multiline { 96.0 } else { 36.0 }
            );
            for (min, max, height, fill, expected) in [
                (None, None, None, false, if multiline { 72.0 } else { 24.0 }),
                (Some(90.0), None, None, false, 90.0),
                (
                    None,
                    Some(40.0),
                    None,
                    false,
                    if multiline { 40.0 } else { 24.0 },
                ),
                (None, None, Some(50.0), false, 50.0),
                (None, None, None, true, 160.0),
            ] {
                app.set_view(content(FieldSizing::Content, min, max, height, fill));
                let pending = app.prepare().unwrap().unwrap();
                host.apply(&pending.update).unwrap();
                app.commit(pending).unwrap();
                paint(&mut host);
                assert_eq!(host.entries[&host.roots[0]].children[0], id);
                assert!(
                    (host.entries[&id].rect.height - expected).abs() < 1.0,
                    "rich={rich} multiline={multiline}: expected {expected}, got {}",
                    host.entries[&id].rect.height
                );
                if multiline && max.is_some() {
                    assert!(host.geometry(id).unwrap().scroll.unwrap().max_offset().y > 0.0);
                }
            }
        }
    }
}
