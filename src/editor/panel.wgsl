@group(0) @binding(0) var atlas: texture_2d<f32>;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) glyph: vec2<f32>,
}
@vertex fn vs(@builtin(vertex_index) i: u32, @location(0) rect: vec4<f32>,
              @location(1) color: vec4<f32>, @location(2) glyph: vec4<f32>) -> Vertex {
    let corners = array<vec2<f32>,4>(vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
    let xy = rect.xy + corners[i] * rect.zw;
    return Vertex(vec4(xy * vec2(2.,-2.) + vec2(-1.,1.),0.,1.), color, glyph.xy + corners[i] * glyph.zw);
}
@fragment fn fs(v: Vertex) -> @location(0) vec4<f32> {
    if v.glyph.x < 0. { return v.color; }
    let coverage = textureLoad(atlas, vec2<i32>(v.glyph), 0).r;
    return vec4(v.color.rgb, coverage);
}
