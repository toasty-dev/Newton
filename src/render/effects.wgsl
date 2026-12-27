// Both passes cover their whole target with one triangle and work in canvas pixels.
struct Settings {
    // Where the target starts and where the source starts.
    origin: vec2f,
    source_origin: vec2f,
    // Texture: canvas pixels to the layer's own units, as columns, then the way back.
    inward: mat2x2f,
    outward: mat2x2f,
    shift: vec2f,
    // Texture: grain size and reach. Glass: depth and shift at the edge. Blur: its sigma.
    first: vec2f,
    // Glass: towards the light, its strength, dispersion. Blur: its direction, then 1 to draw in
    // the color kept in `outward`.
    light: vec2f,
    strength: f32,
    dispersion: f32,
    // Glass: width of the bright rim, number of edges.
    rim: f32,
    edges: u32,
}

@group(0) @binding(0) var<uniform> settings: Settings;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var smoothly: sampler;
@group(0) @binding(3) var<storage, read> edges: array<vec4f>;

@vertex
fn cover(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    let corner = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}

fn pick(at: vec2f) -> vec4f {
    return textureSampleLevel(source, smoothly, (at - settings.source_origin) / vec2f(textureDimensions(source)), 0.0);
}

fn hash(cell: vec2i, seed: u32) -> f32 {
    var h = bitcast<u32>(cell.x) * 0x9e3779b1u ^ bitcast<u32>(cell.y) * 0x85ebca77u ^ seed * 0xc2b2ae3du;
    h = (h ^ (h >> 15u)) * 0x2c1b3c6du;
    h = (h ^ (h >> 12u)) * 0x297a2d39u;
    return f32((h ^ (h >> 15u)) >> 8u) / 16777215.0;
}

fn grain(at: vec2f, seed: u32) -> f32 {
    let cell = floor(at);
    let part = at - cell;
    let ease = part * part * (3.0 - 2.0 * part);
    let c = vec2i(cell);
    let top = mix(hash(c, seed), hash(c + vec2i(1, 0), seed), ease.x);
    let bottom = mix(hash(c + vec2i(0, 1), seed), hash(c + vec2i(1, 1), seed), ease.x);
    return mix(top, bottom, ease.y) * 2.0 - 1.0;
}

@fragment
fn roughen(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = position.xy + settings.origin;
    let own = (settings.inward * at + settings.shift) / settings.first.x;
    let push = vec2f(
        grain(own, 1u) + 0.5 * grain(own * 2.03, 2u),
        grain(own, 3u) + 0.5 * grain(own * 2.03, 4u),
    );
    let spot = at + settings.outward * (clamp(push, vec2f(-1.0), vec2f(1.0)) * settings.first.y);
    let inside = (spot - settings.source_origin) / vec2f(textureDimensions(source));
    // Past the edge there is nothing, not a smear of the last pixel.
    if any(inside < vec2f(0.0)) || any(inside > vec2f(1.0)) {
        return vec4f(0.0);
    }
    return pick(spot);
}

@fragment
fn glass(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = position.xy + settings.origin;
    var nearest = 1e12;
    var away = vec2f(0.0);
    for (var i = 0u; i < settings.edges; i++) {
        let edge = edges[i];
        let along = edge.zw - edge.xy;
        let part = clamp(dot(at - edge.xy, along) / max(dot(along, along), 1e-6), 0.0, 1.0);
        let to = edge.xy + along * part - at;
        let far = dot(to, to);
        if far < nearest {
            nearest = far;
            away = to;
        }
    }
    let gap = sqrt(nearest);
    let normal = away / max(gap, 1e-3);
    // A slab with a rounded edge: flat in the middle, steeper and steeper towards the rim.
    let rise = 1.0 - clamp(gap / settings.first.x, 0.0, 1.0);
    let bend = (1.0 - sqrt(max(1.0 - rise * rise, 0.0))) * settings.first.y;
    let split = 0.2 * settings.dispersion;
    let green = pick(at - normal * bend);
    let red = pick(at - normal * bend * (1.0 - split));
    let blue = pick(at - normal * bend * (1.0 + split));
    let seen = vec4f(red.r, green.g, blue.b, max(green.a, max(red.a, blue.a)));

    // Light catches the edge facing it and the one across from it.
    let facing = dot(normal, settings.light);
    let rim = 1.0 - smoothstep(0.0, settings.rim, gap);
    let shine = rim * (0.12 + 0.88 * facing * facing) + 0.22 * rise * rise * rise * max(facing, 0.0);
    return mix(seen, vec4f(1.0), clamp(shine * settings.strength, 0.0, 1.0));
}

/// Half the size, each pixel the average of four.
@fragment
fn halve(@builtin(position) position: vec4f) -> @location(0) vec4f {
    return textureSampleLevel(source, smoothly, (position.xy * 2.0 + settings.origin) / vec2f(textureDimensions(source)), 0.0);
}

@fragment
fn blur(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let sigma = settings.first.x;
    let reach = i32(ceil(sigma * 3.0));
    let size = vec2f(textureDimensions(source));
    var sum = vec4f(0.0);
    var total = 0.0;
    for (var i = -reach; i <= reach; i++) {
        let weight = exp(-f32(i * i) / (2.0 * sigma * sigma));
        sum += weight * textureSampleLevel(source, smoothly, (position.xy + settings.light * f32(i)) / size, 0.0);
        total += weight;
    }
    let soft = sum / total;
    if settings.strength > 0.0 {
        return vec4f(settings.outward[0], settings.outward[1]) * soft.a;
    }
    return soft;
}

/// Down to 8 bits. A little noise hides the steps, too little to touch flat colors.
@fragment
fn settle(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let noise = fract(52.9829189 * fract(dot(position.xy, vec2f(0.06711056, 0.00583715)))) - 0.5;
    return textureLoad(source, vec2i(position.xy), 0) + noise * 0.74 / 255.0;
}
