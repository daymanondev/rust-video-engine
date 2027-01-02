use super::typeface::{
    CELL, PADDING,
    Style::{self, Body, Button, Hint},
    Typeface,
};
use rust_video_engine::timeline::Project;
use wgpu::{util::DeviceExt, *};

pub const ROW: f32 = 28.;
pub const LEFT: f32 = 60.;
pub const RIGHT: f32 = 20.;
pub const RULER: f32 = 35.;
pub const TOOLS: f32 = 52.;
pub const BUTTONS: [&str; 9] = [
    "Play", "Split", "Join", "Trim In", "Trim Out", "Mute", "Delete", "Save", "Export",
];
pub const BUTTON: f32 = 73.;
pub fn height(n: usize) -> f32 {
    TOOLS + ROW * n as f32 + 22.
}

struct Canvas<'a> {
    font: &'a Typeface,
    rects: Vec<[f32; 12]>,
    width: f32,
    height: f32,
}
impl Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if w <= 0. || h <= 0. {
            return;
        }
        self.quad([x, y, w, h], color, [-1., 0., 0., 0.]);
    }
    fn quad(&mut self, [x, y, w, h]: [f32; 4], color: u32, glyph: [f32; 4]) {
        self.rects.push([
            x / self.width,
            y / self.height,
            w / self.width,
            h / self.height,
            (color >> 16) as f32 / 255.,
            ((color >> 8) & 255) as f32 / 255.,
            (color & 255) as f32 / 255.,
            1.,
            glyph[0],
            glyph[1],
            glyph[2],
            glyph[3],
        ]);
    }
    fn text(&mut self, style: Style, mut x: f32, center: f32, text: &str, color: u32, end: f32) {
        if x >= end {
            return;
        }
        let cell = CELL as f32;
        let snap = |v: f32| (v * self.font.scale).round() / self.font.scale;
        let clipped = x + self.font.width(style, text) > end;
        for ch in text.chars() {
            let advance = self.font.advance(style, ch);
            let last = clipped && x + advance + self.font.advance(style, '…') > end;
            let ch = if last { '…' } else { ch };
            if x + self.font.advance(style, ch) > end {
                break;
            }
            if ch != ' ' {
                self.quad(
                    [
                        snap(x) - PADDING as f32,
                        snap(center - cell / 2.),
                        cell,
                        cell,
                    ],
                    color,
                    self.font.glyph(style, ch),
                );
            }
            if last {
                break;
            }
            x += advance;
        }
    }
    fn centered(&mut self, style: Style, center: [f32; 2], text: &str, color: u32) {
        let x = center[0] - self.font.width(style, text) / 2.;
        self.text(style, x, center[1], text, color, self.width);
    }
}

pub struct Panel {
    pipeline: RenderPipeline,
    font: Typeface,
}
pub struct Status<'a> {
    pub frame: u32,
    pub lane: usize,
    pub playing: bool,
    pub note: &'a str,
}
impl Panel {
    pub fn new(gpu: &crate::gpu::Gpu, scale: f64) -> Self {
        let device = &gpu.device;
        let format = gpu.format;
        let shader = device.create_shader_module(include_wgsl!("panel.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Timeline lanes"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[VertexBufferLayout {
                    array_stride: 48,
                    step_mode: VertexStepMode::Instance,
                    attributes: &vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32x4],
                }],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let font = Typeface::new(gpu, &pipeline, scale);
        Self { pipeline, font }
    }
    pub fn rescale(&mut self, gpu: &crate::gpu::Gpu, scale: f64) {
        self.font = Typeface::new(gpu, &self.pipeline, scale);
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
            rects: Vec::with_capacity(640),
            font: &self.font,
            width,
            height: h,
        };
        let top = h - height(p.tracks.len());
        let frames = p.info().frames;
        let range = (width - LEFT - RIGHT).max(1.);
        let x = |at: u32| LEFT + range * at as f32 / frames as f32;
        let gold = 0xffc55b;
        let white = 0xffffff;
        let dim = 0xbec9da;
        let ink = 0x121720;
        c.rect(0., top, width, h - top, ink);
        for (i, label) in BUTTONS.iter().enumerate() {
            let label = match i {
                0 if playing => "Pause",
                5 if p.active(lane, frame).is_some_and(|c| c.muted) => "Unmute",
                _ => label,
            };
            let left = 12. + BUTTON * i as f32;
            c.rect(
                left,
                top + 5.,
                BUTTON - 6.,
                27.,
                match i {
                    0 => gold,
                    8 => 0x276456,
                    _ => 0x293241,
                },
            );
            c.centered(
                Button,
                [left + (BUTTON - 6.) / 2., top + 18.5],
                label,
                if i == 0 { ink } else { white },
            );
        }
        let digits = (frames - 1).checked_ilog10().unwrap_or(0).max(4) as usize + 1;
        let counter = format!("{:0digits$}  /  {:0digits$}", frame, frames - 1);
        let counter_left = (width - RIGHT - c.font.width(Button, &counter))
            .max(12. + BUTTON * BUTTONS.len() as f32);
        c.text(
            Button,
            counter_left,
            top + 18.5,
            &counter,
            white,
            width - 8.,
        );
        let ruler = top + RULER;
        c.centered(Hint, [LEFT / 2., ruler + 7.], "Seek", gold);
        c.rect(LEFT, ruler + 6., range, 2., 0x596479);
        c.rect(LEFT, ruler + 6., x(frame) - LEFT, 2., gold);
        for tick in 0..=20 {
            c.rect(LEFT + range * tick as f32 / 20., ruler + 4., 1., 6., dim);
        }
        c.rect(x(frame) - 4., ruler + 2., 8., 10., gold);
        for (index, track) in p.tracks.iter().enumerate() {
            let y = top + TOOLS + index as f32 * ROW;
            let mid = y + (ROW - 3.) / 2.;
            c.centered(
                Button,
                [LEFT / 2., mid],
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
                let end = left + w - 5.;
                let id = format!("{}{:02}", if clip.audio_only { "A" } else { "V" }, i + 1);
                c.text(Button, left + 9., mid, &id, white, end);
                let start = left + 9. + c.font.width(Button, &id) + 18.;
                if start >= end {
                    continue;
                }
                let source = format!("In {}", clip.source);
                let volume = format!(
                    "{} {:.1}%",
                    if clip.muted { "Muted" } else { "Volume" },
                    clip.gain * 100.
                );
                let opacity = format!("Opacity {:.1}%", clip.opacity * 100.);
                let volume_x = start + 82_f32.max(c.font.width(Body, &source) + 14.);
                let opacity_x = volume_x + 132_f32.max(c.font.width(Body, &volume) + 14.);
                if opacity_x + c.font.width(Body, &opacity) <= end {
                    c.text(Body, start, mid, &source, white, end);
                    c.text(Body, volume_x, mid, &volume, white, end);
                    c.text(Body, opacity_x, mid, &opacity, white, end);
                } else {
                    let short = format!(
                        "In {}   {}{:.1}%   Vis {:.1}%",
                        clip.source,
                        if clip.muted { "Muted " } else { "Vol " },
                        clip.gain * 100.,
                        clip.opacity * 100.
                    );
                    c.text(Hint, start, mid, &short, white, end);
                }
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
        c.text(Hint, 15., h - 12., note, dim, width - 12.);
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
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.font.group, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..c.rects.len() as u32);
        }
        gpu.upload.queue.submit([encoder.finish()]);
    }
}
