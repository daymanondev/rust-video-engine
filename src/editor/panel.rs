use font8x8::{BASIC_FONTS, UnicodeFonts};
use rust_video_engine::timeline::Project;
use wgpu::{util::DeviceExt, *};

pub const ROW: f32 = 28.;
pub const LEFT: f32 = 60.;
pub const RIGHT: f32 = 20.;
pub const RULER: f32 = 35.;
pub const TOOLS: f32 = 52.;
pub const BUTTONS: [&str; 8] = [
    "PLAY", "SPLIT", "JOIN", "IN", "OUT", "MUTE", "DELETE", "SAVE",
];
pub const BUTTON: f32 = 77.;
pub fn height(n: usize) -> f32 {
    TOOLS + ROW * n as f32 + 22.
}

struct Canvas {
    rects: Vec<[f32; 8]>,
    width: f32,
    height: f32,
}
impl Canvas {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if w <= 0. || h <= 0. {
            return;
        }
        self.rects.push([
            x / self.width,
            y / self.height,
            w / self.width,
            h / self.height,
            (color >> 16) as f32 / 255.,
            ((color >> 8) & 255) as f32 / 255.,
            (color & 255) as f32 / 255.,
            1.,
        ]);
    }
    fn text(&mut self, mut x: f32, y: f32, s: &str, color: u32) {
        for c in s.chars() {
            if let Some(glyph) = BASIC_FONTS.get(c) {
                for (r, bits) in glyph.iter().enumerate() {
                    for col in 0..8 {
                        if bits & (1 << col) != 0 {
                            self.rect(
                                x + col as f32 * 1.25,
                                y + r as f32 * 1.25,
                                1.25,
                                1.25,
                                color,
                            );
                        }
                    }
                }
            }
            x += 10.;
        }
    }
}

pub struct Panel(RenderPipeline);
pub struct Status<'a> {
    pub frame: u32,
    pub lane: usize,
    pub playing: bool,
    pub note: &'a str,
}
impl Panel {
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let shader = device.create_shader_module(include_wgsl!("panel.wgsl"));
        Self(device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Timeline lanes"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[VertexBufferLayout {
                    array_stride: 32,
                    step_mode: VertexStepMode::Instance,
                    attributes: &vertex_attr_array![0=>Float32x4,1=>Float32x4],
                }],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        }))
    }
    pub fn draw(
        &self,
        gpu: &crate::gpu::Gpu,
        target: &TextureView,
        [width, h]: [f32; 2],
        p: &Project,
        status: Status<'_>,
    ) {
        let Status {
            frame,
            lane,
            playing,
            note,
        } = status;
        let mut c = Canvas {
            rects: Vec::with_capacity(4096),
            width,
            height: h,
        };
        let top = h - height(p.tracks.len());
        let frames = p.info().frames;
        let range = (width - LEFT - RIGHT).max(1.);
        let x = |at: u32| LEFT + range * at as f32 / frames as f32;
        let gold = 0xffc55b;
        let white = 0xf2f4fc;
        let dim = 0x9eaabc;
        let ink = 0x121720;
        c.rect(0., top, width, h - top, ink);
        for (i, label) in BUTTONS.iter().enumerate() {
            let label = if i == 0 && playing { "PAUSE" } else { label };
            let left = 12. + BUTTON * i as f32;
            c.rect(
                left,
                top + 5.,
                BUTTON - 6.,
                27.,
                if i == 0 { gold } else { 0x293241 },
            );
            c.text(
                left + (BUTTON - 6. - label.len() as f32 * 10.) / 2.,
                top + 14.,
                label,
                if i == 0 { ink } else { white },
            );
        }
        c.text(
            width - 157.,
            top + 14.,
            &format!("{:05} / {:05}", frame, frames - 1),
            white,
        );
        let ruler = top + RULER;
        c.text(9., ruler + 3., "SEEK", gold);
        c.rect(LEFT, ruler + 6., range, 2., 0x596479);
        c.rect(LEFT, ruler + 6., x(frame) - LEFT, 2., gold);
        for tick in 0..=20 {
            c.rect(LEFT + range * tick as f32 / 20., ruler + 4., 1., 6., dim);
        }
        c.rect(x(frame) - 4., ruler + 2., 8., 10., gold);
        for (index, track) in p.tracks.iter().enumerate() {
            let y = top + TOOLS + index as f32 * ROW;
            c.text(
                13.,
                y + 8.,
                &format!("T{:02}", index + 1),
                if lane == index { gold } else { dim },
            );
            c.rect(LEFT, y, range, ROW - 3., 0x202738);
            for (i, clip) in track.iter().enumerate() {
                let left = x(clip.at);
                let w = (x(clip.end()) - left - 1.).max(1.);
                let color = if clip.audio_only {
                    0x1e756e
                } else {
                    [0x385799, 0x67429a, 0x225f78, 0x93435e][index % 4]
                };
                c.rect(left, y, w, ROW - 3., color);
                if lane == index && clip.contains(frame) {
                    c.rect(left, y, w, 2., gold);
                    c.rect(left, y + ROW - 5., w, 2., gold);
                }
                let text = format!(
                    "{}{:02}   IN {}   {} {:.1}%   VIS {:.1}%",
                    if clip.audio_only { "A" } else { "V" },
                    i + 1,
                    clip.source,
                    if clip.muted { "MUTED" } else { "VOL" },
                    clip.gain * 100.,
                    clip.opacity * 100.
                );
                let n = ((w - 12.) / 10.) as usize;
                c.text(left + 6., y + 8., &text[..text.len().min(n)], white);
            }
        }
        let pos = x(frame);
        c.rect(
            pos - 1.,
            top + TOOLS - 5.,
            2.,
            ROW * p.tracks.len() as f32 + 5.,
            gold,
        );
        c.rect(pos - 4., top + TOOLS - 5., 8., 5., gold);
        c.text(15., h - 17., note, dim);
        let buffer = gpu.device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("Timeline rectangles"),
            contents: bytemuck::cast_slice(&c.rects),
            usage: BufferUsages::VERTEX,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.0);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..c.rects.len() as u32);
        }
        gpu.upload.queue.submit([encoder.finish()]);
    }
}
