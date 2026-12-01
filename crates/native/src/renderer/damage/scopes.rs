//! Resolve ink into surface coordinates without discarding its compositing scope.
//! Matching primitives alone is insufficient: the same ink under a different clip,
//! transform, or opacity group can produce different pixels.
use super::{command_bounds, DrawCommand, GlyphBounds, Rect};
use refract_core::Affine2d;
use std::rc::Rc;

#[derive(Clone, PartialEq)]
struct Scope<'a> {
    command: &'a DrawCommand,
    // Distinguish splitting/joining identical opacity groups. Separate alpha
    // groups do not compose like a single group when their contents overlap.
    group: Option<usize>,
}

pub(super) struct Ink<'a> {
    pub index: usize,
    command: &'a DrawCommand,
    scopes: Rc<Vec<Scope<'a>>>,
    pub bounds: Option<Rect>,
}
impl PartialEq for Ink<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.command == other.command && self.scopes == other.scopes
    }
}

#[derive(Clone)]
struct State<'a> {
    transform: Affine2d,
    clip: Option<Rect>,
    scopes: Rc<Vec<Scope<'a>>>,
}

/// Unknown ink is safe to bound by an ancestor clip (e.g. color emoji inside a
/// field). Without such a clip it stays unknown and forces a full repaint.
pub(super) fn resolve<'a>(
    commands: &'a [DrawCommand],
    cache: &mut GlyphBounds,
) -> Option<Vec<Ink<'a>>> {
    let mut state = State {
        transform: Affine2d::IDENTITY,
        clip: None,
        scopes: Rc::new(vec![]),
    };
    let mut stack = vec![];
    let mut group = 0;
    let mut ink = Vec::with_capacity(commands.len());
    for (index, command) in commands.iter().enumerate() {
        if matches!(command, DrawCommand::PopLayer) {
            state = stack.pop()?;
        } else if super::is_layer(command) {
            stack.push(state.clone());
            let mut scope = Scope {
                command,
                group: None,
            };
            match command {
                DrawCommand::PushTransform(matrix) => {
                    state.transform = state.transform.then(*matrix);
                    if !state.transform.0.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                }
                DrawCommand::PushLayer { clip, opacity, .. } => {
                    let clip = transformed(*clip, state.transform)?;
                    state.clip = Some(state.clip.map_or(clip, |old| old.intersect(clip)));
                    if *opacity != 1.0 {
                        scope.group = Some(group);
                        group += 1;
                    }
                }
                DrawCommand::PushInsetLayer { rect, .. } => {
                    // The outer box conservatively contains the rounded inset.
                    let clip = transformed(*rect, state.transform)?;
                    state.clip = Some(state.clip.map_or(clip, |old| old.intersect(clip)));
                }
                DrawCommand::PushOpacity(_) => {
                    scope.group = Some(group);
                    group += 1;
                }
                // Filters require dependency-aware damage beyond local ink bounds.
                DrawCommand::PushEffects { .. } => return None,
                _ => unreachable!(),
            }
            Rc::make_mut(&mut state.scopes).push(scope);
        } else {
            let bounds = match command_bounds(command, cache) {
                Some(rect) => {
                    let rect = transformed(rect, state.transform)?;
                    Some(state.clip.map_or(rect, |clip| rect.intersect(clip)))
                }
                None => state.clip,
            };
            ink.push(Ink {
                index,
                command,
                scopes: state.scopes.clone(),
                bounds,
            });
        }
    }
    stack.is_empty().then_some(ink)
}

fn transformed(rect: Rect, matrix: Affine2d) -> Option<Rect> {
    if ![rect.x, rect.y, rect.width, rect.height]
        .iter()
        .all(|v| v.is_finite())
    {
        return None;
    }
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Some(Rect::default());
    }
    let points = [
        matrix.point(rect.x, rect.y),
        matrix.point(rect.x + rect.width, rect.y),
        matrix.point(rect.x, rect.y + rect.height),
        matrix.point(rect.x + rect.width, rect.y + rect.height),
    ];
    if !points.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
        return None;
    }
    let x = points.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
    let y = points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let right = points.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
    let bottom = points.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
    Some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}
