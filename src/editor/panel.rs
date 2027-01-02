use super::history::{Direction, History};
use super::typeface::{
    CELL, PADDING,
    Style::{self, Body, Button, Hint},
    Typeface,
};
use super::view::{Scale, View};
use rust_video_engine::timeline::Project;
use wgpu::{util::DeviceExt, *};
use winit::keyboard::KeyCode::{self, *};

pub const ROW: f32 = 28.;
pub const LEFT: f32 = 60.;
pub const RIGHT: f32 = 20.;
pub const RULER: f32 = 35.;
pub const TOOLS: f32 = 52.;
pub const SCROLLBAR: f32 = 14.;
const SNAP_PILL_W: f32 = 46.;
const SNAP_PILL_H: f32 = 17.;

#[derive(Clone, Copy, Debug)]
pub(super) struct MoveGhost {
    pub lane: usize,
    pub at: u32,
    pub length: u32,
    pub valid: bool,
}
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
    TOOLS + ROW * n as f32 + SCROLLBAR + 22.
}

pub(super) fn scrollbar_y(total_height: f32, tracks: usize) -> f32 {
    total_height - height(tracks) + TOOLS + ROW * tracks as f32
}

pub(super) fn over_zoom_reset(x: f32, y: f32, total_height: f32, tracks: usize) -> bool {
    let top = scrollbar_y(total_height, tracks);
    (0. ..LEFT).contains(&x) && (top..top + SCROLLBAR).contains(&y)
}

pub(super) fn over_scrollbar(x: f32, y: f32, width: f32, total_height: f32, tracks: usize) -> bool {
    let top = scrollbar_y(total_height, tracks);
    (LEFT..width - RIGHT).contains(&x) && (top..top + SCROLLBAR).contains(&y)
}

fn format_counter(frame: u32, frames: u32) -> String {
    let digits = (frames - 1).checked_ilog10().unwrap_or(0).max(4) as usize + 1;
    format!("{:0digits$}  /  {:0digits$}", frame, frames - 1)
}

fn snap_pill_rect(font: &Typeface, width: f32, total_height: f32, frames: u32) -> [f32; 4] {
    let counter = format_counter(frames - 1, frames);
    let counter_left = width - RIGHT - font.width(Button, &counter);
    let right = counter_left - 10.;
    [
        right - SNAP_PILL_W,
        total_height - 12. - SNAP_PILL_H / 2.,
        SNAP_PILL_W,
        SNAP_PILL_H,
    ]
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
    pub scale_override: Option<Scale>,
    pub view: View,
    pub frame: u32,
    pub lane: usize,
    pub playing: bool,
    pub history: Option<&'a History>,
    pub snap_enabled: bool,
    pub snap_guide: Option<u32>,
    pub move_ghost: Option<MoveGhost>,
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
    pub(super) fn over_snap_pill(&self, x: f32, y: f32, [width, h]: [f32; 2], frames: u32) -> bool {
        let [px, py, pw, ph] = snap_pill_rect(&self.font, width, h, frames.max(1));
        (px..px + pw).contains(&x) && (py..py + ph).contains(&y)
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
            scale_override,
            view,
            frame,
            lane,
            playing,
            history,
            snap_enabled,
            snap_guide,
            move_ghost,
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
        let scale = scale_override.unwrap_or_else(|| view.scale(frames, width));
        let span_total = scale.total.max(1);
        let range = scale.range as f32;
        let track_left = scale.left;
        let track_right = scale.right();
        let x = |at: u32| scale.x_of(f64::from(at));
        let gold = 0xffc55b;
        let white = 0xffffff;
        let dim = 0xbec9da;
        let ink = 0x121720;
        c.rect(0., top, width, h - top, ink);
        for (tool, label, left, w) in buttons(width) {
            let enabled = tool.enabled(history);
            let label = match tool {
                Tool::Key(Space) if playing => "Pause",
                Tool::Key(KeyM) if p.active(lane, frame).is_some_and(|c| c.muted) => "Unmute",
                _ => label,
            };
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
        let counter = format_counter(frame, frames);
        let counter_left = width - RIGHT - c.font.width(Button, &counter);
        c.text(Button, counter_left, h - 12., &counter, white, width - 8.);
        let ruler = top + RULER;
        c.centered(Hint, [LEFT / 2., ruler + 7.], "Seek", gold);
        c.rect(track_left, ruler + 6., range, 2., 0x596479);
        let fill_right = x(frame).clamp(track_left, track_right);
        c.rect(track_left, ruler + 6., fill_right - track_left, 2., gold);
        for (tick, major) in scale.ticks() {
            let tx = x(tick);
            if tx < track_left - 0.5 || tx > track_right + 0.5 {
                continue;
            }
            if major {
                c.rect(tx, ruler + 3., 1., 7., dim);
            } else {
                c.rect(tx, ruler + 5., 1., 4., 0x6f7c91);
            }
        }
        let playhead_x = x(frame);
        let playhead_visible = playhead_x >= track_left - 0.5 && playhead_x <= track_right + 0.5;
        if playhead_visible {
            let kx = playhead_x.clamp(track_left, track_right);
            c.rect(kx - 4., ruler + 2., 8., 10., gold);
        }
        for (index, track) in p.tracks.iter().enumerate() {
            let y = top + TOOLS + index as f32 * ROW;
            let mid = y + (ROW - 3.) / 2.;
            c.centered(
                Button,
                [LEFT / 2., mid],
                &format!("T{:02}", index + 1),
                if lane == index { gold } else { dim },
            );
            c.rect(track_left, y, range, ROW - 3., 0x202738);
            for (i, clip) in track.iter().enumerate() {
                if f64::from(clip.end()) <= scale.start || f64::from(clip.at) >= scale.end() {
                    continue;
                }
                let raw_left = x(clip.at);
                let raw_right = x(clip.end());
                let vis_left = raw_left.max(track_left);
                let vis_right = (raw_right - 1.).min(track_right);
                let draw_w = (vis_right - vis_left).max(1.).min(track_right - vis_left);
                if draw_w <= 0. {
                    continue;
                }
                let color = if clip.audio_only {
                    0x1e756e
                } else {
                    [0x385799, 0x67429a, 0x225f78, 0x93435e][index % 4]
                };
                c.rect(vis_left, y, draw_w, ROW - 3., color);
                let selected = lane == index && clip.contains(frame);
                if selected {
                    c.rect(vis_left, y, draw_w, 2., gold);
                    c.rect(vis_left, y + ROW - 5., draw_w, 2., gold);
                }
                let full_w = raw_right - raw_left;
                let grip = super::trim::handle_width(full_w);
                let left_edge_visible = raw_left >= track_left - 0.5;
                let right_edge_visible = raw_right <= track_right + 0.5;
                if grip >= 3. {
                    let color = if selected { gold } else { 0xb2c3df };
                    if left_edge_visible {
                        let cx = raw_left + grip / 2.;
                        c.rect(cx - 1., y + 6., 2., ROW - 15., color);
                    }
                    if right_edge_visible {
                        let cx = raw_right - 1. - grip / 2.;
                        c.rect(cx - 1., y + 6., 2., ROW - 15., color);
                    }
                }
                let text_left = if left_edge_visible {
                    raw_left + 13.
                } else {
                    track_left + 6.
                };
                let text_end = if right_edge_visible {
                    raw_right - 1. - grip - 2.
                } else {
                    track_right - 4.
                };
                let id = format!("{}{:02}", if clip.audio_only { "A" } else { "V" }, i + 1);
                c.text(Button, text_left, mid, &id, white, text_end);
                let start = text_left + c.font.width(Button, &id) + 18.;
                if start >= text_end {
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
                if opacity_x + c.font.width(Body, &opacity) <= text_end {
                    c.text(Body, start, mid, &source, white, text_end);
                    c.text(Body, volume_x, mid, &volume, white, text_end);
                    c.text(Body, opacity_x, mid, &opacity, white, text_end);
                } else {
                    let short = format!(
                        "In {}   {}{:.1}%   Vis {:.1}%",
                        clip.source,
                        if clip.muted { "Muted " } else { "Vol " },
                        clip.gain * 100.,
                        clip.opacity * 100.
                    );
                    c.text(Hint, start, mid, &short, white, text_end);
                }
            }
        }
        if let Some(ghost) = move_ghost
            && ghost.lane < p.tracks.len()
        {
            let g_left = x(ghost.at);
            let g_right = x(ghost.at.saturating_add(ghost.length));
            let vis_left = g_left.max(track_left);
            let vis_right = (g_right - 1.).min(track_right);
            let w = (vis_right - vis_left).max(1.).min(track_right - vis_left);
            if w > 0. {
                let y = top + TOOLS + ghost.lane as f32 * ROW;
                let h_row = ROW - 3.;
                let color = if ghost.valid { gold } else { 0xe05a5a };
                c.rect(vis_left, y, w, 2., color);
                c.rect(vis_left, y + h_row - 2., w, 2., color);
                if g_left >= track_left - 0.5 {
                    c.rect(vis_left, y, 2., h_row, color);
                }
                if g_right <= track_right + 0.5 {
                    c.rect(vis_left + w - 2., y, 2., h_row, color);
                }
            }
        }
        if playhead_visible {
            let pos = playhead_x.clamp(track_left, track_right);
            c.rect(
                pos - 1.,
                top + TOOLS - 5.,
                2.,
                ROW * p.tracks.len() as f32 + 5.,
                gold,
            );
            c.rect(pos - 4., top + TOOLS - 5., 8., 5., gold);
        }
        if let Some(guide) = snap_guide {
            let gx = x(guide);
            if gx >= track_left - 0.5 && gx <= track_right + 0.5 {
                let clamped = gx.clamp(track_left, track_right);
                c.rect(
                    clamped - 1.,
                    top + TOOLS - 4.,
                    2.,
                    ROW * p.tracks.len() as f32 + 4.,
                    0x56e0d8,
                );
            }
        }
        let bar_y = top + TOOLS + ROW * p.tracks.len() as f32;
        let zoomed = view.is_zoomed(span_total);
        c.centered(
            Hint,
            [LEFT / 2., bar_y + SCROLLBAR / 2.],
            &view.label(span_total),
            if zoomed { gold } else { dim },
        );
        c.rect(track_left, bar_y + 4., range, 6., 0x1b222d);
        let (thumb_left, thumb_w) = view.scrollbar_thumb(span_total, width);
        c.rect(
            thumb_left,
            bar_y + 4.,
            thumb_w,
            6.,
            if zoomed { 0x6b7b95 } else { 0x2d3748 },
        );
        let [pill_x, pill_y, pill_w, pill_h] = snap_pill_rect(&self.font, width, h, frames);
        c.rect(
            pill_x,
            pill_y,
            pill_w,
            pill_h,
            if snap_enabled { 0x276456 } else { 0x1b222d },
        );
        c.centered(
            Hint,
            [pill_x + pill_w / 2., pill_y + pill_h / 2.],
            "Snap",
            if snap_enabled { white } else { 0x8995a6 },
        );
        let note_end = pill_x - 12.;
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
                        scale_override: None,
                        view: View::fit(),
                        frame: 30,
                        lane: 0,
                        playing: false,
                        history: Some(&history),
                        snap_enabled: true,
                        snap_guide: None,
                        move_ghost: None,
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

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn zoomed_panel_clips_to_track_bounds_and_draws_snap_guide() -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let p = Project::demo(std::path::Path::new(&path), 1, 60, false)?;
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let panel = Panel::new(&gpu, 1.);
        let [width, height] = [800u32, 620u32];
        let mut view = View::fit();
        view.zoom_on_frame(3.0, 30, width as f32, 60);
        let scale = view.scale(60, width as f32);
        let target = gpu.target_size([width, height]);
        panel.draw(
            &gpu,
            &target.create_view(&Default::default()),
            [width as f32, height as f32],
            &p,
            Status {
                scale_override: None,
                view,
                frame: 30,
                lane: 0,
                playing: false,
                history: None,
                snap_enabled: true,
                snap_guide: Some(25),
                move_ghost: None,
                note: super::super::HELP,
            },
        );
        let pixels = gpu.readback(&target)?;
        // Verify gutter (x=55) stays dark ink, not clip blue.
        let track_mid_y = (height as usize - super::height(1) as usize + TOOLS as usize + 12)
            .min(height as usize - 1);
        let gutter = (track_mid_y * width as usize + 55) * 4;
        assert_eq!(&pixels[gutter..gutter + 3], &[18, 23, 32]);
        // Verify cyan snap guide renders at frame 25.
        let gx = scale.x_of(25.0).round() as usize;
        let guide = (track_mid_y * width as usize + gx) * 4;
        assert_eq!(&pixels[guide..guide + 3], &[86, 224, 216]);
        // Verify scrollbar thumb is highlighted while zoomed.
        let bar_y = scrollbar_y(height as f32, 1) as usize + 7;
        let (thumb_left, thumb_w) = view.scrollbar_thumb(60, width as f32);
        let tx = (thumb_left + thumb_w * 0.5) as usize;
        let thumb = (bar_y * width as usize + tx) * 4;
        assert_eq!(&pixels[thumb..thumb + 3], &[107, 123, 149]);
        Ok(())
    }

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn short_clip_stays_visible_on_long_timeline_and_scale_override_locks_edge()
    -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(std::path::Path::new(&path), 1, 60, false)?;
        // One-frame clip at 1000 and an end clip at 3304 force sub-pixel clip width at 1.0x.
        p.tracks[0][0].at = 1000;
        p.tracks[0][0].length = 1;
        let mut tail = p.tracks[0][0].clone();
        tail.at = 3304;
        p.tracks[0].push(tail);
        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let panel = Panel::new(&gpu, 1.);
        let [width, height] = [800u32, 620u32];
        let target = gpu.target_size([width, height]);
        panel.draw(
            &gpu,
            &target.create_view(&Default::default()),
            [width as f32, height as f32],
            &p,
            Status {
                scale_override: None,
                view: View::fit(),
                frame: 0,
                lane: 0,
                playing: false,
                history: None,
                snap_enabled: true,
                snap_guide: None,
                move_ghost: None,
                note: super::super::HELP,
            },
        );
        let pixels = gpu.readback(&target)?;
        let scale = View::fit().scale(p.info().frames, width as f32);
        let cx = scale.x_of(1000.0).max(LEFT).round() as usize;
        let mid_y = height as usize - super::height(1) as usize + TOOLS as usize + 12;
        let idx = (mid_y * width as usize + cx) * 4;
        // Clip color is 0x385799 (56, 87, 153), distinct from lane bg 0x202738 (32, 39, 56).
        assert_eq!(&pixels[idx..idx + 3], &[56, 87, 153]);

        // With scale_override locked at 2000 frames, a clip covering [0..1000) fills half the track
        // even when the project itself extends to 3305 frames.
        let mut p2 = Project::demo(std::path::Path::new(&path), 1, 60, false)?;
        p2.tracks[0][0].at = 0;
        p2.tracks[0][0].length = 1000;
        let mut end = p2.tracks[0][0].clone();
        end.at = 3245;
        end.length = 60;
        p2.tracks[0].push(end);
        let frozen = View::fit().scale(2000, width as f32);
        let target2 = gpu.target_size([width, height]);
        panel.draw(
            &gpu,
            &target2.create_view(&Default::default()),
            [width as f32, height as f32],
            &p2,
            Status {
                scale_override: Some(frozen),
                view: View::fit(),
                frame: 0,
                lane: 0,
                playing: false,
                history: None,
                snap_enabled: true,
                snap_guide: None,
                move_ghost: None,
                note: super::super::HELP,
            },
        );
        let pixels2 = gpu.readback(&target2)?;
        // Midpoint under frozen 2000-frame scale is frame 1000; pixel just left of it is clip blue.
        let seam = frozen.x_of(1000.0).round() as usize;
        let inside = (mid_y * width as usize + seam - 4) * 4;
        let outside = (mid_y * width as usize + seam + 4) * 4;
        assert_eq!(&pixels2[inside..inside + 3], &[56, 87, 153]);
        assert_eq!(&pixels2[outside..outside + 3], &[32, 39, 56]);
        Ok(())
    }
}
