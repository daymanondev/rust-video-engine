@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var cb: texture_2d<f32>;
@group(0) @binding(2) var cr: texture_2d<f32>;
@group(0) @binding(3) var linear: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) flags: u32,
}

@vertex
fn vs(@builtin(vertex_index) i: u32, @builtin(instance_index) flags: u32) -> Vertex {
    // Oversized triangle; rotate sampling coordinates clockwise by quarter turns.
    let turns = flags & 3u;
    var uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    let clip = vec4<f32>(uv.x*2.0-1.0, 1.0-uv.y*2.0, 0.0, 1.0);
    for (var n = 0u; n < turns; n++) {
        uv = vec2<f32>(uv.y, 1.0-uv.x);
    }
    return Vertex(clip, uv, flags);
}

fn color(input: Vertex, nv12: bool) -> vec4<f32> {
    let full_range = (input.flags & 4u) != 0u;
    let bt601 = (input.flags & 8u) != 0u;
    let raw_y = textureSample(luma, linear, input.uv).r;
    // Left-sited chroma (MPEG-2 / H.264 / HEVC). Coordinates are in source space.
    let xy = input.uv + vec2<f32>(0.5 / f32(textureDimensions(luma).x), 0.0);
    let raw_u = textureSample(cb, linear, xy).r;
    let chroma = textureSample(cr, linear, xy);
    let raw_v = select(chroma.r, chroma.g, nv12);

    let y = select((raw_y * 255.0 - 16.0) / 219.0, raw_y, full_range);
    let u = select((raw_u * 255.0 - 128.0) / 224.0, (raw_u * 255.0 - 128.0) / 255.0, full_range);
    let v = select((raw_v * 255.0 - 128.0) / 224.0, (raw_v * 255.0 - 128.0) / 255.0, full_range);

    if (bt601) {
        return vec4<f32>(y + 1.402 * v, y - 0.344136 * u - 0.714136 * v, y + 1.772 * u, 1.0);
    }
    return vec4<f32>(y + 1.5748 * v, y - 0.187324 * u - 0.468124 * v, y + 1.8556 * u, 1.0);
}

@fragment
fn fs(input: Vertex) -> @location(0) vec4<f32> {
    return color(input, false);
}

@fragment
fn fs_nv12(input: Vertex) -> @location(0) vec4<f32> {
    return color(input, true);
}
