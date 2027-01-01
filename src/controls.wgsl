// Coordinates are logical points. The lower row shares its bounds with slider().
struct Params { transport:vec4<f32>, audio:vec4<f32>, }
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage,read> peaks: array<vec2<f32>>;
struct V { @builtin(position) pos: vec4<f32>, @location(0) y:f32, }
@vertex fn vs(@builtin(vertex_index) i:u32) -> V {
  return V(vec4<f32>(f32((i<<1u)&2u)*2.-1.,1.-f32(i&2u)*2.,0.,1.),f32(i&2u)*80.-24.);
}
@fragment fn fs(v:V) -> @location(0) vec4<f32> {
  let state=params.transport;
  let sound=params.audio;
  let two=sound.w>1.;
  let muted=sound.z>0.;
  let width=state.x;
  let p=vec2<f32>(v.pos.x/state.y,v.y);
  let accent=vec3<f32>(1.,0.76,0.25);
  let teal=vec3<f32>(0.22,0.86,0.81);
  let white=vec3<f32>(0.95);
  let gray=vec3<f32>(0.3,0.31,0.36);
  var color=vec3<f32>(0.08,0.085,0.105);
  let icon=p-vec2<f32>(24.,0.);
  if length(icon)<15. {color=accent;}
  let pause=abs(abs(icon.x)-3.0)<1.5 && abs(icon.y)<6.;
  let play=icon.x > -3.5 && icon.x < 7.-abs(icon.y)*1.5;
  if select(play,pause,state.w>0.) {color=vec3<f32>(0.08);}
  let cursor=52.+state.z*(width-104.);
  if p.x>=52. && p.x<=width-52. && abs(p.y)<20. {
    let played=p.x<cursor;
    if sound.w==0. {
      if abs(p.y)<2. {color=select(gray,accent,played);}
    } else {
      let bed=two && p.y>=0.;
      let lane=select(abs(p.y),abs(abs(p.y)-10.),two);
      let t=clamp((p.x-52.)/(width-104.),0.,1.);
      let last=arrayLength(&peaks)-1u;
      let peak=peaks[u32(t*f32(last))][select(0u,1u,bed)];
      let height=0.65+sqrt(peak)*select(17.,8.,two);
      if lane<height {
        color=select(accent,teal,bed)*select(0.6,1.,played);
        if muted {color=gray;}
      }
    }
  }
  if abs(p.x-cursor)<1. && abs(p.y)<20. {color=white;}
  if distance(p,vec2<f32>(cursor,-18.))<3. {color=white;}
  let r=p-vec2<f32>(width-24.,0.);
  if (abs(length(r)-8.)<1.1 && !(r.x>0. && r.y< -0.5)) ||
     (r.x>-1. && r.x<5.-1.4*abs(r.y+8.)) {color=white;}
  if sound.w>0. && p.y>=24. {
    let q=p-vec2<f32>(24.,40.);
    let cone=q.x>=-8. && q.x<=0. && abs(q.y)<max(3.,7.+q.x);
    let arc=q.x>2. && abs(length(q)-7.)<1. && abs(q.y)<5.;
    let cross=q.x>2. && q.x<10. && abs(abs(q.x-6.)-abs(q.y))<1.25;
    if cone || select(arc,cross,muted) {color=select(white,accent,muted);}
    let bed=two && p.x>=width*0.5;
    let left=select(52.,width*0.5+8.,bed);
    let right=select(width-20.,width*0.5-8.,two && !bed);
    let thumb=mix(left,right,select(sound.x,sound.y,bed));
    if abs(q.y)<1.7 && p.x>=left && p.x<=right {
      color=select(gray,select(accent,teal,bed),p.x<thumb && !muted);
    }
    if length(vec2<f32>(p.x-thumb,q.y))<5. {color=select(white,gray,muted);}
  }
  return vec4<f32>(color,1.);
}
