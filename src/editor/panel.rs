use super::history::{Direction, History};
use super::typeface::{
    CELL, PADDING,
    Style::{self, Body, Button, Hint},
    Typeface,
};
use rust_video_engine::timeline::Project;
use wgpu::{util::DeviceExt, *};
use winit::keyboard::KeyCode::{self, *};

pub const ROW: f32 = 28.;
pub const LEFT: f32 = 60.;
pub const RIGHT: f32 = 20.;
pub const RULER: f32 = 35.;
pub const TOOLS: f32 = 52.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    Key(KeyCode),
    RippleDelete,
    History(Direction),
}

impl Tool {
    fn enabled(self, history: Option<&History>) -> bool {
        match self {
            Self::History(direction) => history.is_some_and(|h| h.available(direction)),
            Self::Key(_) | Self::RippleDelete => true,
        }
    }
}

// Each entry includes its compact width and the gap to the next button.
const BUTTONS: [(Tool, &str, f32); 12] = [
    (Tool::Key(Space), "Play", 71.),
    (Tool::History(Direction::Undo), "Undo", 71.),
    (Tool::History(Direction::Redo), "Redo", 71.),
    (Tool::Key(KeyX), "Split", 54.),
    (Tool::Key(KeyJ), "Join", 52.),
    (Tool::Key(KeyI), "Trim In", 64.),
    (Tool::Key(KeyO), "Trim Out", 70.),
    (Tool::Key(KeyM), "Mute", 70.),
    (Tool::Key(Delete), "Delete", 62.),
    (Tool::RippleDelete, "Ripple", 62.),
    (Tool::Key(KeyS), "Save", 54.),
    (Tool::Key(KeyE), "Export", 66.),
];

fn buttons(width: f32) -> impl Iterator<Item = (Tool, &'static str, f32, f32)> {
    let compact = width < 24. + 71. * BUTTONS.len() as f32;
    BUTTONS
        .into_iter()
        .scan(12., move |left, (tool, label, small)| {
            let pitch = if compact { small } else { 71. };
            let button = (tool, label, *left, pitch - 6.);
            *left += pitch;
            Some(button)
        })
}

pub(super) fn tool_at(x: f32, y: f32, width: f32, history: &History) -> Option<Tool> {
    if !(5. ..32.).contains(&y) {
        return None;
    }
    buttons(width).find_map(|(tool, _, left, w)| {
        ((left..left + w).contains(&x) && tool.enabled(Some(history))).then_some(tool)
    })
}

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
    pub timeline_frames: Option<u32>,
    pub frame: u32,
    pub lane: usize,
    pub playing: bool,
    pub history: Option<&'a History>,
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
            timeline_frames,
            frame,
            lane,
            playing,
            history,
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
        let span = timeline_frames.unwrap_or(frames).max(frames);
        let x = |at: u32| LEFT + range * at as f32 / span as f32;
        let gold = 0xffc55b;
        let white = 0xffffff;
        let dim = 0xbec9da;
        let ink = 0x121720;
        c.rect(0., top, width, h - top, ink);
        let mut toolbar_end = 0.;
        for (tool, label, left, w) in buttons(width) {
            let enabled = tool.enabled(history);
            let label = match tool {
                Tool::Key(Space) if playing => "Pause",
                Tool::Key(KeyM) if p.active(lane, frame).is_some_and(|c| c.muted) => "Unmute",
                _ => label,
            };
            toolbar_end = left + w;
            c.rect(
                left,
                top + 5.,
                w,
                27.,
                match tool {
                    Tool::Key(Space) => gold,
                    Tool::Key(KeyE) => 0x276456,
                    _ if !enabled => 0x1b222d,
                    _ => 0x293241,
                },
            );
            c.centered(
                Button,
                [left + w / 2., top + 18.5],
                label,
                if !enabled {
                    0x8995a6
                } else if tool == Tool::Key(Space) {
                    ink
                } else {
                    white
                },
            );
        }
        let digits = (frames - 1).checked_ilog10().unwrap_or(0).max(4) as usize + 1;
        let counter = format!("{:0digits$}  /  {:0digits$}", frame, frames - 1);
        let counter_left = width - RIGHT - c.font.width(Button, &counter);
        let compact = counter_left < toolbar_end + 8.;
        c.text(
            Button,
            counter_left,
            if compact { h - 12. } else { top + 18.5 },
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
                let selected = lane == index && clip.contains(frame);
                if selected {
                    c.rect(left, y, w, 2., gold);
                    c.rect(left, y + ROW - 5., w, 2., gold);
                }
                let grip = super::trim::handle_width(w + 1.);
                if grip >= 3. {
                    let color = if selected { gold } else { 0xb2c3df };
                    for center in [left + grip / 2., left + w - grip / 2.] {
                        c.rect(center - 1., y + 6., 2., ROW - 15., color);
                    }
                }
                let end = left + w - grip - 2.;
                let id = format!("{}{:02}", if clip.audio_only { "A" } else { "V" }, i + 1);
                c.text(Button, left + 13., mid, &id, white, end);
                let start = left + 13. + c.font.width(Button, &id) + 18.;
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
        let note_end = if compact {
            counter_left - 12.
        } else {
            width - 12.
        };
        c.text(Hint, 15., h - 12., note, dim, note_end);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::history::{Change, Position};
    use rust_video_engine::{gpu, timeline::Edit};

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn history_buttons_follow_edits_at_both_window_sizes() -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(std::path::Path::new(&path), 1, 60, false)?;
        let mut history = History::new(&p);
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let panel = Panel::new(&gpu, 1.);
        let position = Position { lane: 0, frame: 30 };
        for (step, undo, redo) in [(0, false, false), (1, true, false), (2, false, true)] {
            if step == 1 {
                history.apply(&mut p, position, Change::Clip(Edit::Split))?;
            } else if step == 2 {
                history.restore(&mut p, Direction::Undo);
            }
            assert_eq!(
                tool_at(115., 18., 800., &history),
                undo.then_some(Tool::History(Direction::Undo))
            );
            assert_eq!(
                tool_at(186., 18., 800., &history),
                redo.then_some(Tool::History(Direction::Redo))
            );
            assert_eq!(tool_at(754., 18., 800., &history), Some(Tool::Key(KeyE)));
            assert_eq!(tool_at(151., 18., 800., &history), None);
            for [width, height] in [[800, 620], [1000, 820]] {
                let ripple_x = if width == 800 { 622. } else { 680. };
                assert_eq!(
                    tool_at(ripple_x, 18., width as f32, &history),
                    Some(Tool::RippleDelete)
                );
                assert_eq!(
                    tool_at(ripple_x - 65., 18., width as f32, &history),
                    Some(Tool::Key(Delete))
                );
                let target = gpu.target_size([width, height]);
                panel.draw(
                    &gpu,
                    &target.create_view(&Default::default()),
                    [width as f32, height as f32],
                    &p,
                    Status {
                        timeline_frames: None,
                        frame: 30,
                        lane: 0,
                        playing: false,
                        history: Some(&history),
                        note: super::super::HELP,
                    },
                );
                let pixels = gpu.readback(&target)?;
                let toolbar = (height as usize - super::height(1) as usize) * width as usize * 4;
                for (x, enabled) in [(87, undo), (158, redo)] {
                    let index = toolbar + (8 * width as usize + x) * 4;
                    let color = if enabled { [41, 50, 65] } else { [27, 34, 45] };
                    assert_eq!(&pixels[index..index + 3], &color);
                }
            }
        }
        Ok(())
    }
}
