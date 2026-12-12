// Draws instanced quads: solid fills, mask glyphs, colour glyphs, and
// rounded rectangles (filled or stroked) for the UI layer.
//DUAL enable dual_source_blending;

// text = (gamma, contrast) for blending glyph coverage.
struct Globals { screen: vec2<f32>, text: vec2<f32> };
@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct Instance {
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    // Glyph kinds: atlas rectangle. Rounded kinds: uv_pos = (radius, stroke width).
    @location(2) uv_pos: vec2<f32>,
    @location(3) uv_size: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) kind: u32,
    // Left, top, right, bottom of the pixels this quad may draw.
    @location(6) bounds: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) kind: u32,
    @location(3) local: vec2<f32>,
    @location(4) @interpolate(flat) size: vec2<f32>,
    @location(5) @interpolate(flat) params: vec2<f32>,
    @location(6) @interpolate(flat) bounds: vec4<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32, inst: Instance) -> VsOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let px = inst.pos + corner * inst.size;
    var out: VsOut;
    out.clip = vec4<f32>(px.x / globals.screen.x * 2.0 - 1.0, 1.0 - px.y / globals.screen.y * 2.0, 0.0, 1.0);
    out.uv = inst.uv_pos + corner * inst.uv_size;
    out.color = inst.color;
    out.kind = inst.kind;
    out.local = corner * inst.size;
    out.size = inst.size;
    out.params = inst.uv_pos;
    out.bounds = inst.bounds;
    return out;
}

fn rounded_distance(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half + vec2<f32>(radius);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

struct FsOut {
//DUAL     @location(0) @blend_src(0) color: vec4<f32>,
//DUAL     @location(0) @blend_src(1) mask: vec4<f32>,
//MONO     @location(0) color: vec4<f32>,
};

// `color` is premultiplied; `mask` is how much of what is underneath
// each channel hides, which differs per channel only for sub-pixel text.
fn emit(color: vec4<f32>, mask: vec4<f32>) -> FsOut {
    var o: FsOut;
    o.color = color;
//DUAL     o.mask = mask;
    return o;
}

fn plain(rgb: vec3<f32>, a: f32) -> FsOut {
    return emit(vec4<f32>(rgb * a, a), vec4<f32>(a));
}

// Glyph coverage is a fraction of a pixel's area, which is only right to
// use as an alpha when colours are blended as light. Ours are blended as
// encoded values, so the coverage is adjusted to give the same result:
// light text is strengthened and dark text thinned, by the system's text
// gamma. The contrast boost is the one DirectWrite applies, eased off
// for light text as Windows Terminal does.
fn coverage(c: vec3<f32>, color: vec3<f32>) -> vec3<f32> {
    let lightness = dot(color, vec3<f32>(0.30, 0.59, 0.11));
    let k = globals.text.y * clamp(4.0 * (0.75 - lightness), 0.0, 1.0);
    // Full coverage can come out a hair over 1 here, depending on the
    // colour, and a power of the negative number left below is not a
    // number: the pixel would not be drawn at all.
    let a = clamp(c * (k + 1.0) / (c * k + 1.0), vec3<f32>(0.0), vec3<f32>(1.0));
    let inv = vec3<f32>(1.0 / globals.text.x);
    let light = pow(a, inv);
    let dark = vec3<f32>(1.0) - pow(vec3<f32>(1.0) - a, inv);
    return mix(dark, light, lightness);
}

@fragment
fn fs(in: VsOut) -> FsOut {
    if in.clip.x < in.bounds.x || in.clip.y < in.bounds.y || in.clip.x >= in.bounds.z || in.clip.y >= in.bounds.w {
        discard;
    }
    // Output is premultiplied alpha.
    if in.kind == 0u {
        return plain(in.color.rgb, in.color.a);
    }
    if in.kind == 3u || in.kind == 4u {
        let half = in.size * 0.5;
        let d = rounded_distance(in.local - half, half, min(in.params.x, min(half.x, half.y)));
        var a = clamp(0.5 - d, 0.0, 1.0);
        if in.kind == 4u {
            a *= clamp(0.5 + d + in.params.y, 0.0, 1.0);
        }
        return plain(in.color.rgb, a * in.color.a);
    }
    let t = textureSampleLevel(atlas, atlas_sampler, in.uv, 0.0);
    if in.kind == 1u {
        return plain(in.color.rgb, coverage(vec3<f32>(t.a), in.color.rgb).g * in.color.a);
    }
    if in.kind == 5u {
        let c = coverage(t.rgb, in.color.rgb) * in.color.a;
        return emit(vec4<f32>(in.color.rgb * c, c.g), vec4<f32>(c, c.g));
    }
    return emit(vec4<f32>(t.rgb * t.a, t.a), vec4<f32>(t.a));
}
