struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
}
@vertex fn vs(@builtin(vertex_index) i:u32, @location(0) rect:vec4<f32>, @location(1) color:vec4<f32>) -> Vertex {
    let corners=array<vec2<f32>,4>(vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
    let xy=rect.xy+corners[i]*rect.zw;
    return Vertex(vec4(xy*vec2(2.,-2.)+vec2(-1.,1.),0.,1.),color);
}
@fragment fn fs(v:Vertex) -> @location(0) vec4<f32> {return v.color;}
