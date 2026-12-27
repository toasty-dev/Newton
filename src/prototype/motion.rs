//! Easing curves and the blending behind smart animate.

use std::mem::discriminant;

use crate::document::{Color, Document, Easing, Effect, Kind, Node, NodeId, Paint, Shadow, Stop};

/// Progress along an easing curve. A spring goes slightly past 1 before it lands.
pub fn ease(easing: Easing, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match easing {
        Easing::Linear => t,
        Easing::EaseIn => t.powi(3),
        Easing::EaseOut => 1.0 - (1.0 - t).powi(3),
        Easing::EaseInOut if t < 0.5 => 4.0 * t.powi(3),
        Easing::EaseInOut => 1.0 - 4.0 * (1.0 - t).powi(3),
        Easing::Spring => {
            let left = t - 1.0;
            1.0 + 2.2 * left.powi(3) + 1.2 * left.powi(2)
        }
    }
}

/// The target document with everything under its root blended from the source's matching layers.
/// Positions are written as they are, without running layout again.
pub fn between(from: (&Document, NodeId), to: (&Document, NodeId), t: f64) -> Document {
    let mut result = to.0.clone();
    if (t - 1.0).abs() > 1e-9 {
        pair(&mut result, from.0, (from.1, to.1), t, true);
    }
    result
}

fn pair(
    result: &mut Document,
    source: &Document,
    (old, new): (NodeId, NodeId),
    t: f64,
    root: bool,
) {
    let (Some(old), Some(target)) = (source.node(old), result.node(new).cloned()) else {
        return;
    };
    let mut node = target.clone();
    blend(&mut node, old, source, result, t);
    // Screens sit in different places on the canvas, which is not something to animate.
    if root {
        (node.x, node.y, node.rotation) = (target.x, target.y, target.rotation);
    }
    let mut unused = old.children.clone();
    for child in &target.children {
        let Some(wanted) = result.node(*child) else {
            continue;
        };
        let found = unused.iter().position(|id| {
            source
                .node(*id)
                .is_some_and(|o| o.name == wanted.name && o.kind == wanted.kind)
        });
        if let Some(found) = found {
            let old = unused.remove(found);
            pair(result, source, (old, *child), t, false);
        } else {
            fade(result, *child, t);
        }
    }
    // A leftover inside a boolean would change its shape, so there it just disappears.
    if target.kind != Kind::Boolean {
        for id in unused {
            let place = old.children.iter().position(|c| *c == id).unwrap_or(0);
            if let Some(ghost) = ghost(result, source, id, new) {
                fade(result, ghost, 1.0 - t);
                node.children.insert(place.min(node.children.len()), ghost);
            }
        }
    }
    // Untouched nodes stay shared, which keeps cached shapes valid.
    if node != target {
        result.put(node);
    }
}

fn fade(document: &mut Document, id: NodeId, amount: f64) {
    if let Some(node) = document.raw(id) {
        node.opacity = (node.opacity * amount as f32).clamp(0.0, 1.0);
    }
}

/// A copy of a layer that only the source has, under ids of its own.
fn ghost(result: &mut Document, source: &Document, id: NodeId, parent: NodeId) -> Option<NodeId> {
    let mut node = source.node(id)?.clone();
    let own = result.fresh_id();
    node.id = own;
    node.parent = Some(parent);
    node.children = node
        .children
        .iter()
        .filter_map(|child| ghost(result, source, *child, own))
        .collect();
    result.put(node);
    Some(own)
}

fn mix(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

fn blend(node: &mut Node, old: &Node, source: &Document, target: &Document, t: f64) {
    node.x = mix(old.x, node.x, t);
    node.y = mix(old.y, node.y, t);
    node.width = mix(old.width, node.width, t).max(0.0);
    node.height = mix(old.height, node.height, t).max(0.0);
    let turn = (node.rotation - old.rotation + 180.0).rem_euclid(360.0) - 180.0;
    node.rotation = old.rotation + turn * t;
    let shown = |n: &Node| {
        if n.visible { f64::from(n.opacity) } else { 0.0 }
    };
    node.opacity = mix(shown(old), shown(node), t).clamp(0.0, 1.0) as f32;
    node.visible |= old.visible;
    for (radius, from) in node.radius.iter_mut().zip(old.radius) {
        *radius = mix(from, *radius, t).max(0.0);
    }
    if node.fills.len() == old.fills.len() {
        for (fill, from) in node.fills.iter_mut().zip(&old.fills) {
            paint(fill, from, source, target, t);
        }
    }
    if let (Some(stroke), Some(from)) = (&mut node.stroke, &old.stroke) {
        stroke.width = mix(from.width, stroke.width, t).max(0.0);
        paint(&mut stroke.paint, &from.paint, source, target, t);
    }
    let same_effects = node.effects.len() == old.effects.len()
        && node
            .effects
            .iter()
            .zip(&old.effects)
            .all(|(a, b)| discriminant(a) == discriminant(b));
    if same_effects {
        for (to, from) in node.effects.iter_mut().zip(&old.effects) {
            effect(to, *from, t);
        }
    }
    if let (Some(text), Some(from)) = (&mut node.text, &old.text)
        && text.content == from.content
    {
        let before = source.text_style(from).size;
        let mut style = target.text_style(text).clone();
        if (style.size - before).abs() > 1e-9 {
            style.size = mix(before, style.size, t).max(0.0);
            text.style = style;
            text.saved_style = None;
        }
    }
}

fn color(from: Color, to: Color, t: f64) -> Color {
    Color(std::array::from_fn(|i| {
        mix(f64::from(from.0[i]), f64::from(to.0[i]), t)
            .round()
            .clamp(0.0, 255.0) as u8
    }))
}

fn paint(new: &mut Paint, old: &Paint, source: &Document, target: &Document, t: f64) {
    if let (Some(from), Some(to)) = (source.color(old), target.color(new)) {
        if from != to {
            *new = Paint::Solid {
                color: color(from, to, t),
            };
        }
        return;
    }
    let point = |new: &mut [f64; 2], old: [f64; 2]| {
        *new = [mix(old[0], new[0], t), mix(old[1], new[1], t)];
    };
    match (new, old) {
        (
            Paint::Linear { stops, from, to },
            Paint::Linear {
                stops: old_stops,
                from: old_from,
                to: old_to,
            },
        ) if stops.len() == old_stops.len() => {
            blend_stops(stops, old_stops, t);
            point(from, *old_from);
            point(to, *old_to);
        }
        (
            Paint::Radial {
                stops,
                center,
                radius,
            },
            Paint::Radial {
                stops: old_stops,
                center: old_center,
                radius: old_radius,
            },
        ) if stops.len() == old_stops.len() => {
            blend_stops(stops, old_stops, t);
            point(center, *old_center);
            *radius = mix(*old_radius, *radius, t).max(0.0);
        }
        _ => {}
    }
}

fn blend_stops(new: &mut [Stop], old: &[Stop], t: f64) {
    for (stop, from) in new.iter_mut().zip(old) {
        stop.at = mix(f64::from(from.at), f64::from(stop.at), t) as f32;
        stop.color = color(from.color, stop.color, t);
    }
}

fn effect(new: &mut Effect, old: Effect, t: f64) {
    let shadow = |new: &mut Shadow, old: Shadow| {
        new.x = mix(old.x, new.x, t);
        new.y = mix(old.y, new.y, t);
        new.blur = mix(old.blur, new.blur, t).max(0.0);
        new.spread = mix(old.spread, new.spread, t);
        new.color = color(old.color, new.color, t);
    };
    match (new, old) {
        (Effect::DropShadow(new), Effect::DropShadow(old))
        | (Effect::InnerShadow(new), Effect::InnerShadow(old)) => shadow(new, old),
        (Effect::LayerBlur { radius }, Effect::LayerBlur { radius: old })
        | (Effect::BackgroundBlur { radius }, Effect::BackgroundBlur { radius: old }) => {
            *radius = mix(old, *radius, t).max(0.0);
        }
        (Effect::Noise(new), Effect::Noise(old)) if new.colors == old.colors => {
            new.color = color(old.color, new.color, t);
            new.second_color = color(old.second_color, new.second_color, t);
            new.opacity = mix(old.opacity, new.opacity, t);
            new.size = mix(old.size, new.size, t);
            new.density = mix(old.density, new.density, t);
        }
        (Effect::Texture(new), Effect::Texture(old)) => {
            new.size = mix(old.size, new.size, t);
            new.radius = mix(old.radius, new.radius, t).max(0.0);
        }
        (Effect::Glass(new), Effect::Glass(old)) => {
            new.light_angle = mix(old.light_angle, new.light_angle, t);
            new.light_intensity = mix(old.light_intensity, new.light_intensity, t);
            new.refraction = mix(old.refraction, new.refraction, t);
            new.depth = mix(old.depth, new.depth, t);
            new.dispersion = mix(old.dispersion, new.dispersion, t);
            new.frost = mix(old.frost, new.frost, t);
        }
        _ => {}
    }
}
