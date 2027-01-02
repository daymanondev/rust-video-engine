@group(0) @binding(0) var caption_tex: texture_2d<f32>;
@group(0) @binding(1) var caption_sampler: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Vertex {
    let corners = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv = corners[i];
    let pos = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    return Vertex(vec4<f32>(pos, 0.0, 1.0), uv);
}

@fragment
fn fs(v: Vertex) -> @location(0) vec4<f32> {
    return textureSample(caption_tex, caption_sampler, v.uv);
}
