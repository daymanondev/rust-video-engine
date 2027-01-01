// Transport strip in logical points. Left button, timeline, rotate button.
@group(0) @binding(0) var<uniform> state: vec4<f32>;
struct V { @builtin(position) pos: vec4<f32>, @location(0) y:f32, }
@vertex fn vs(@builtin(vertex_index) i:u32) -> V {
  return V(vec4<f32>(f32((i<<1u)&2u)*2.-1.,1.-f32(i&2u)*2.,0.,1.),f32(i&2u)*48.-24.);
}
@fragment fn fs(v:V) -> @location(0) vec4<f32> {
  let width=state.x;
  let p=vec2<f32>(v.pos.x/state.y,v.y);
  let accent=vec3<f32>(1.0,0.76,0.25);
  let white=vec3<f32>(0.95);
  var color=vec3<f32>(0.08,0.085,0.105);
  let icon=p-vec2<f32>(24.,0.);
  if length(icon)<15. {color=accent;}
  let pause=abs(abs(icon.x)-3.0)<1.5 && abs(icon.y)<6.;
  let play=icon.x > -3.5 && icon.x < 7.-abs(icon.y)*1.5;
  if select(play,pause,state.w>0.) {color=vec3<f32>(0.08);}
  let cursor=52.+state.z*(width-104.);
  if p.x>=52. && p.x<=width-52. && abs(p.y)<2. {
     color=select(vec3<f32>(0.3,0.31,0.36),accent,p.x<cursor);
  }
  if distance(p,vec2<f32>(cursor,0.))<5. {color=white;}
  let r=p-vec2<f32>(width-24.,0.);
  if (abs(length(r)-8.)<1.1 && !(r.x>0. && r.y< -0.5)) ||
     (r.x>-1. && r.x<5.-1.4*abs(r.y+8.)) {color=white;}
  return vec4<f32>(color,1.);
}
