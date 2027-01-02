use super::history::{Direction, History};
use super::typeface::{
    CELL, PADDING,
    Style::{self, Body, Button, Hint},
    Typeface,
};
use super::view::{Scale, View};
pub(super) use super::waveform::Waveforms;
use rust_video_engine::timeline::Project;
use wgpu::{util::DeviceExt, *};
use winit::keyboard::KeyCode::{self, *};

pub fn row_height(tracks: usize) -> f32 {
    if tracks <= 4 {
        38.
    } else if tracks <= 8 {
        32.
    } else {
        28.
    }
}
pub const LEFT: f32 = 60.;
pub const RIGHT: f32 = 20.;
const INSPECTOR_Y: f32 = 35.;
const INSPECTOR_H: f32 = 24.;
const INSPECTOR_BTN_Y: f32 = 37.;
const INSPECTOR_BTN_H: f32 = 20.;
const INSPECTOR_MID_Y: f32 = 47.;
const ROTATE_X: f32 = 62.;
const ROTATE_W: f32 = 92.;
const DETACH_X: f32 = 160.;
const DETACH_W: f32 = 104.;
const DUCK_X: f32 = 270.;
const DUCK_W: f32 = 68.;
pub(super) const DIALOGUE_X: f32 = 344.;
pub(super) const DIALOGUE_W: f32 = 96.;
const SLIDERS_LEFT: f32 = 450.;
const SLIDER_GAP: f32 = 14.;
const VOL_LABEL_W: f32 = 76.;
const OP_LABEL_W: f32 = 90.;
pub const RULER: f32 = 62.;
pub const TOOLS: f32 = 79.;
pub const SCROLLBAR: f32 = 14.;
const SNAP_PILL_W: f32 = 46.;
const SNAP_PILL_H: f32 = 17.;
const CC_PILL_W: f32 = 34.;
const PILL_GAP: f32 = 6.;

#[derive(Clone, Copy, Debug)]
pub(super) struct CutOverlay<'a> {
    pub preview_cut: bool,
    pub ranges: &'a [(u32, u32)],
    pub seams: &'a [u32],
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DialogueUi<'a> {
    pub label: &'a str,
    pub active: bool,
    pub running: bool,
    pub interactive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SliderKind {
    Volume,
    Opacity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InspectorHit {
    Rotate,
    DetachAudio,
    Duck,
    Dialogue,
    Slider(SliderKind),
}

fn slider_track(width: f32, kind: SliderKind) -> (f32, f32, f32) {
    let sliders_right = width - 20.;
    let half = ((sliders_right - SLIDERS_LEFT - SLIDER_GAP) * 0.5).max(120.);
    match kind {
        SliderKind::Volume => {
            let label_left = SLIDERS_LEFT;
            let bar_left = label_left + VOL_LABEL_W;
            let bar_right = (label_left + half - 6.).max(bar_left + 20.);
            (label_left, bar_left, bar_right)
        }
        SliderKind::Opacity => {
            let label_left = SLIDERS_LEFT + half + SLIDER_GAP;
            let bar_left = label_left + OP_LABEL_W;
            let bar_right = (sliders_right - 6.).max(bar_left + 20.);
            (label_left, bar_left, bar_right)
        }
    }
}

pub(super) fn slider_value(width: f32, kind: SliderKind, x: f32) -> f32 {
    let (_, bar_left, bar_right) = slider_track(width, kind);
    let t = ((x - bar_left) / (bar_right - bar_left).max(1.)).clamp(0., 1.);
    (t * 100.).round() / 100.
}

pub(super) fn inspector_at(
    x: f32,
    y_rel: f32,
    width: f32,
    p: &Project,
    lane: usize,
    frame: u32,
    dialogue_interactive: bool,
) -> Option<InspectorHit> {
    if !(INSPECTOR_Y..INSPECTOR_Y + INSPECTOR_H).contains(&y_rel) {
        return None;
    }
    let clip = p.active(lane, frame);
    if (INSPECTOR_BTN_Y..INSPECTOR_BTN_Y + INSPECTOR_BTN_H).contains(&y_rel) {
        if (ROTATE_X..ROTATE_X + ROTATE_W).contains(&x) && clip.is_some_and(|c| !c.audio_only) {
            return Some(InspectorHit::Rotate);
        }
        if (DETACH_X..DETACH_X + DETACH_W).contains(&x) && p.can_detach_audio(lane, frame) {
            return Some(InspectorHit::DetachAudio);
        }
        if (DUCK_X..DUCK_X + DUCK_W).contains(&x) && p.can_duck(lane, frame) {
            return Some(InspectorHit::Duck);
        }
        if (DIALOGUE_X..DIALOGUE_X + DIALOGUE_W).contains(&x)
            && (dialogue_interactive || p.can_isolate_dialogue(lane, frame))
        {
            return Some(InspectorHit::Dialogue);
        }
    }
    let (_, v_left, v_right) = slider_track(width, SliderKind::Volume);
    if (v_left - 6. ..=v_right + 6.).contains(&x) && clip.is_some() {
        return Some(InspectorHit::Slider(SliderKind::Volume));
    }
    let (_, o_left, o_right) = slider_track(width, SliderKind::Opacity);
    if (o_left - 6. ..=o_right + 6.).contains(&x) && clip.is_some_and(|c| !c.audio_only) {
        return Some(InspectorHit::Slider(SliderKind::Opacity));
    }
    None
}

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
    TOOLS + row_height(n) * n as f32 + SCROLLBAR + 22.
}

pub(super) fn scrollbar_y(total_height: f32, tracks: usize) -> f32 {
    total_height - height(tracks) + TOOLS + row_height(tracks) * tracks as f32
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

fn cc_pill_rect(font: &Typeface, width: f32, total_height: f32, frames: u32) -> [f32; 4] {
    let [sx, sy, _, sh] = snap_pill_rect(font, width, total_height, frames);
    [sx - PILL_GAP - CC_PILL_W, sy, CC_PILL_W, sh]
}

struct Canvas<'a> {
    font: &'a Typeface,
    rects: Vec<[f32; 12]>,
    width: f32,
    height: f32,
}
impl Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        self.rect_alpha(x, y, w, h, color, 1.);
    }
    fn rect_alpha(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32, alpha: f32) {
        if w <= 0. || h <= 0. || alpha <= 0. {
            return;
        }
        self.quad([x, y, w, h], color, alpha, [-1., 0., 0., 0.]);
    }
    fn quad(&mut self, [x, y, w, h]: [f32; 4], color: u32, alpha: f32, glyph: [f32; 4]) {
        self.rects.push([
            x / self.width,
            y / self.height,
            w / self.width,
            h / self.height,
            (color >> 16) as f32 / 255.,
            ((color >> 8) & 255) as f32 / 255.,
            (color & 255) as f32 / 255.,
            alpha,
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
                    1.,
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
    pub captions_open: bool,
    pub snap_guide: Option<u32>,
    pub move_ghost: Option<MoveGhost>,
    pub waveforms: Option<Waveforms<'a>>,
    pub missing: Option<&'a std::collections::HashSet<std::path::PathBuf>>,
    pub dialogue: Option<DialogueUi<'a>>,
    pub cut_preview: Option<CutOverlay<'a>>,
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
    pub(super) fn over_captions_pill(
        &self,
        x: f32,
        y: f32,
        [width, h]: [f32; 2],
        frames: u32,
    ) -> bool {
        let [px, py, pw, ph] = cc_pill_rect(&self.font, width, h, frames.max(1));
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
            captions_open,
            snap_guide,
            move_ghost,
            waveforms,
            missing,
            dialogue,
            cut_preview,
            note,
        } = status;
        let mut c = Canvas {
            rects: Vec::with_capacity(1024),
            font: &self.font,
            width,
            height: h,
        };
        let row_h = row_height(p.tracks.len());
        let clip_h = row_h - 3.;
        let compact = row_h <= 28.;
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
        // Selected clip inspector bar (Rotate 90, Detach Audio, Volume & Opacity sliders).
        c.rect(12., top + INSPECTOR_Y, width - 24., INSPECTOR_H, 0x181f2b);
        let active_clip = p
            .tracks
            .get(lane)
            .and_then(|t| t.iter().enumerate().find(|(_, c)| c.contains(frame)));
        let active = active_clip.map(|(_, c)| c);
        if let Some((ci, clip)) = active_clip {
            let badge = format!("{}{:02}", if clip.audio_only { "A" } else { "V" }, ci + 1);
            c.centered(Button, [37., top + INSPECTOR_MID_Y], &badge, gold);
        } else {
            c.centered(Hint, [37., top + INSPECTOR_MID_Y], "Gap", 0x6f7c91);
        }
        let rot_enabled = active.is_some_and(|c| !c.audio_only);
        let turn = active.map_or(0, |c| c.turn);
        let rot_label = match turn {
            0 => "Rotate 90",
            1 => "Rot 90 deg",
            2 => "Rot 180 deg",
            _ => "Rot 270 deg",
        };
        c.rect(
            ROTATE_X,
            top + INSPECTOR_BTN_Y,
            ROTATE_W,
            INSPECTOR_BTN_H,
            if !rot_enabled {
                0x1b222d
            } else if turn > 0 {
                0x354660
            } else {
                0x293241
            },
        );
        c.centered(
            Hint,
            [ROTATE_X + ROTATE_W / 2., top + INSPECTOR_MID_Y],
            rot_label,
            if rot_enabled { white } else { 0x6f7c91 },
        );
        let detach_enabled = p.can_detach_audio(lane, frame);
        c.rect(
            DETACH_X,
            top + INSPECTOR_BTN_Y,
            DETACH_W,
            INSPECTOR_BTN_H,
            if detach_enabled { 0x293241 } else { 0x1b222d },
        );
        c.centered(
            Hint,
            [DETACH_X + DETACH_W / 2., top + INSPECTOR_MID_Y],
            "Detach Audio",
            if detach_enabled { white } else { 0x6f7c91 },
        );
        let ducked = active.is_some_and(|c| c.is_ducked());
        let duck_enabled = p.can_duck(lane, frame);
        c.rect(
            DUCK_X,
            top + INSPECTOR_BTN_Y,
            DUCK_W,
            INSPECTOR_BTN_H,
            if !duck_enabled {
                0x1b222d
            } else if ducked {
                0x276456
            } else {
                0x293241
            },
        );
        c.centered(
            Hint,
            [DUCK_X + DUCK_W / 2., top + INSPECTOR_MID_Y],
            if ducked { "Ducked" } else { "Duck" },
            if duck_enabled { white } else { 0x6f7c91 },
        );
        let can_voice = p.can_isolate_dialogue(lane, frame);
        let voice_kept = p.has_isolated_dialogue(lane, frame);
        let (voice_label, voice_bg, voice_fg) = if let Some(d) = dialogue {
            let bg = if d.active {
                0x276456
            } else if d.running {
                0x354660
            } else if d.interactive || can_voice {
                0x293241
            } else {
                0x1b222d
            };
            let fg = if d.active || d.running || d.interactive || can_voice {
                white
            } else {
                0x6f7c91
            };
            (d.label, bg, fg)
        } else if voice_kept && !can_voice {
            ("Voice Kept", 0x276456, white)
        } else if can_voice {
            ("Keep Voice", 0x293241, white)
        } else {
            ("Keep Voice", 0x1b222d, 0x6f7c91)
        };
        c.rect(
            DIALOGUE_X,
            top + INSPECTOR_BTN_Y,
            DIALOGUE_W,
            INSPECTOR_BTN_H,
            voice_bg,
        );
        c.centered(
            Hint,
            [DIALOGUE_X + DIALOGUE_W / 2., top + INSPECTOR_MID_Y],
            voice_label,
            voice_fg,
        );
        for (kind, enabled, value, label, fill_color, thumb_color) in [
            (
                SliderKind::Volume,
                active.is_some(),
                active.map_or(0., |c| c.gain),
                match active {
                    None => "Vol --".to_owned(),
                    Some(c) if c.muted => format!("Muted {:3.0}%", c.gain * 100.),
                    Some(c) => format!("Vol {:3.0}%", c.gain * 100.),
                },
                if active.is_some_and(|c| c.muted) {
                    0x6f7c91
                } else {
                    gold
                },
                if active.is_some_and(|c| c.muted) {
                    0x8995a6
                } else {
                    white
                },
            ),
            (
                SliderKind::Opacity,
                rot_enabled,
                active.map_or(0., |c| c.opacity),
                match active {
                    Some(c) if !c.audio_only => format!("Opacity {:3.0}%", c.opacity * 100.),
                    _ => "Opacity --".to_owned(),
                },
                0x56e0d8,
                white,
            ),
        ] {
            let (label_left, bar_left, bar_right) = slider_track(width, kind);
            let label_w = match kind {
                SliderKind::Volume => VOL_LABEL_W,
                SliderKind::Opacity => OP_LABEL_W,
            };
            c.text(
                Hint,
                label_left,
                top + INSPECTOR_MID_Y,
                &label,
                if enabled { dim } else { 0x6f7c91 },
                label_left + label_w - 4.,
            );
            let bar_w = (bar_right - bar_left).max(1.);
            c.rect(
                bar_left,
                top + INSPECTOR_MID_Y - 2.,
                bar_w,
                4.,
                if enabled { 0x263040 } else { 0x1b222d },
            );
            if enabled {
                let thumb_x = bar_left + value.clamp(0., 1.) * bar_w;
                c.rect(
                    bar_left,
                    top + INSPECTOR_MID_Y - 2.,
                    thumb_x - bar_left,
                    4.,
                    fill_color,
                );
                c.rect(
                    thumb_x - 4.,
                    top + INSPECTOR_MID_Y - 6.,
                    8.,
                    12.,
                    thumb_color,
                );
            }
        }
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
        if let Some(ov) = cut_preview {
            let ov_top = ruler;
            let ov_h = (top + TOOLS + row_h * p.tracks.len() as f32) - ov_top;
            if ov.preview_cut {
                for &seam in ov.seams {
                    if seam == 0 || seam >= frames {
                        continue;
                    }
                    let sx = x(seam);
                    if sx >= track_left - 0.5 && sx <= track_right + 0.5 {
                        let clamped = sx.clamp(track_left, track_right);
                        c.rect_alpha(clamped - 1., ov_top, 2., ov_h, 0xff8c5b, 0.90);
                    }
                }
            } else {
                for &(s, e) in ov.ranges {
                    let vis_l = x(s).max(track_left);
                    let vis_r = x(e).min(track_right);
                    let w = (vis_r - vis_l).max(0.);
                    if w > 0. {
                        c.rect_alpha(vis_l, ov_top, w, ov_h, 0xe05668, 0.22);
                        if x(s) >= track_left - 0.5 && x(s) <= track_right + 0.5 {
                            c.rect_alpha(
                                x(s).clamp(track_left, track_right),
                                ov_top,
                                1.5,
                                ov_h,
                                0xff7b8b,
                                0.85,
                            );
                        }
                        if x(e) >= track_left - 0.5 && x(e) <= track_right + 0.5 {
                            c.rect_alpha(
                                (x(e) - 1.5).clamp(track_left, track_right),
                                ov_top,
                                1.5,
                                ov_h,
                                0xff7b8b,
                                0.85,
                            );
                        }
                    }
                }
            }
        }
        if playhead_visible {
            let kx = playhead_x.clamp(track_left, track_right);
            c.rect(kx - 4., ruler + 2., 8., 10., gold);
        }
        // Caption range markers directly beneath the seek ruler ticks.
        if !p.captions.is_empty() {
            let active_cap = p.active_caption(frame).map(|(i, _)| i);
            for (ci, cap) in p.captions.iter().enumerate() {
                if f64::from(cap.end()) <= scale.start || f64::from(cap.at) >= scale.end() {
                    continue;
                }
                let vis_left = x(cap.at).max(track_left);
                let vis_right = (x(cap.end()) - 1.).min(track_right);
                let w = (vis_right - vis_left).max(2.).min(track_right - vis_left);
                if w > 0. {
                    let color = if active_cap == Some(ci) {
                        gold
                    } else if p.hide_captions {
                        0x4d5b70
                    } else {
                        0x56e0d8
                    };
                    c.rect(vis_left, top + 73., w, 2., color);
                }
            }
        }
        for (index, track) in p.tracks.iter().enumerate() {
            let y = top + TOOLS + index as f32 * row_h;
            let mid = y + clip_h / 2.;
            let text_mid = if compact {
                mid
            } else if row_h >= 36. {
                y + 9.5
            } else {
                y + 8.5
            };
            c.centered(
                Button,
                [LEFT / 2., mid],
                &format!("T{:02}", index + 1),
                if lane == index { gold } else { dim },
            );
            c.rect(track_left, y, range, clip_h, 0x202738);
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
                let is_missing = missing.is_some_and(|m| m.contains(&clip.path));
                let color = if is_missing {
                    if clip.muted { 0x592932 } else { 0x7a2e3a }
                } else if clip.audio_only {
                    0x1e756e
                } else {
                    [0x385799, 0x67429a, 0x225f78, 0x93435e][index % 4]
                };
                c.rect(vis_left, y, draw_w, clip_h, color);
                if !is_missing
                    && draw_w >= 3.
                    && let Some(wf) = waveforms.and_then(|w| w.get(&clip.path))
                    && !wf.is_empty()
                {
                    let (trough_top, trough_bot) = if row_h >= 36. {
                        (y + 16., y + clip_h - 2.)
                    } else if !compact {
                        (y + 15., y + clip_h - 2.)
                    } else {
                        (y + 3., y + clip_h - 2.)
                    };
                    if !compact {
                        c.rect_alpha(
                            vis_left,
                            trough_top,
                            draw_w,
                            trough_bot - trough_top,
                            if clip.audio_only { 0x081716 } else { 0x0a0e16 },
                            0.30,
                        );
                    }
                    let (bar_color, bar_alpha) = if clip.muted {
                        (0x8995a6, if compact { 0.18 } else { 0.42 })
                    } else if clip.audio_only {
                        (0x7af2e4, if compact { 0.38 } else { 0.85 })
                    } else {
                        (0xdce8ff, if compact { 0.30 } else { 0.78 })
                    };
                    let base_alpha = if clip.gain <= 0.0 {
                        0.14
                    } else {
                        bar_alpha * 0.25
                    };
                    c.rect_alpha(
                        vis_left,
                        trough_bot - 1.,
                        draw_w,
                        1.,
                        if clip.gain <= 0.0 {
                            0xdce8ff
                        } else {
                            bar_color
                        },
                        base_alpha,
                    );
                    if clip.gain > 0.0 {
                        let samples_per_frame =
                            f64::from(wf.rate()) * f64::from(p.rate[1]) / f64::from(p.rate[0]);
                        let max_h = (trough_bot - trough_top - 1.).max(1.);
                        let c0 = vis_left.floor() as i32;
                        let c1 = vis_right.ceil() as i32;
                        for col_px in c0..c1 {
                            let x0 = (col_px as f32).max(vis_left);
                            let x1 = ((col_px + 1) as f32).min(vis_right);
                            if x1 <= x0 {
                                continue;
                            }
                            let f0 = scale.start + f64::from(x0 - track_left) / scale.px_per_frame;
                            let f1 = scale.start + f64::from(x1 - track_left) / scale.px_per_frame;
                            let clip_len = f64::from(clip.length);
                            let src0 = f64::from(clip.source)
                                + (f0 - f64::from(clip.at)).clamp(0., clip_len);
                            let src1 = f64::from(clip.source)
                                + (f1 - f64::from(clip.at)).clamp(0., clip_len);
                            let s0 = (src0 * samples_per_frame).floor().max(0.) as usize;
                            let s1 = ((src1 * samples_per_frame).ceil().max(0.) as usize)
                                .max(s0.saturating_add(1));
                            let peak = wf.peak_in_range(s0, s1);
                            let env = clip.envelope_at_source(0.5 * (src0 + src1));
                            let amp = (peak * clip.gain * env).clamp(0., 1.).sqrt();
                            if amp > 0.01 {
                                let bar_h = (amp * max_h).clamp(1., max_h);
                                c.rect_alpha(
                                    x0,
                                    trough_bot - bar_h,
                                    x1 - x0,
                                    bar_h,
                                    bar_color,
                                    bar_alpha,
                                );
                            }
                            if clip.is_ducked() {
                                let curve_span = (max_h - 1.5).max(1.);
                                let curve_y = (trough_bot - 1.5 - env.clamp(0., 1.) * curve_span)
                                    .clamp(trough_top, trough_bot - 1.5);
                                c.rect_alpha(
                                    x0,
                                    curve_y,
                                    x1 - x0,
                                    1.5,
                                    if clip.muted { 0x8995a6 } else { gold },
                                    if compact { 0.55 } else { 0.92 },
                                );
                            }
                        }
                    }
                }
                let selected = lane == index && clip.contains(frame);
                if selected {
                    c.rect(vis_left, y, draw_w, 2., gold);
                    c.rect(vis_left, y + clip_h - 2., draw_w, 2., gold);
                }
                let full_w = raw_right - raw_left;
                let grip = super::trim::handle_width(full_w);
                let left_edge_visible = raw_left >= track_left - 0.5;
                let right_edge_visible = raw_right <= track_right + 0.5;
                if grip >= 3. {
                    let color = if selected { gold } else { 0xb2c3df };
                    let grip_top = if compact { y + 6. } else { y + 4. };
                    let grip_h = if compact { clip_h - 12. } else { 10. };
                    if left_edge_visible {
                        let cx = raw_left + grip / 2.;
                        c.rect(cx - 1., grip_top, 2., grip_h, color);
                    }
                    if right_edge_visible {
                        let cx = raw_right - 1. - grip / 2.;
                        c.rect(cx - 1., grip_top, 2., grip_h, color);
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
                c.text(Button, text_left, text_mid, &id, white, text_end);
                let start = text_left + c.font.width(Button, &id) + 18.;
                if start >= text_end {
                    continue;
                }
                if is_missing {
                    let name = clip
                        .path
                        .file_name()
                        .map(|s| super::typeface::ascii_label(&s.to_string_lossy()))
                        .unwrap_or_else(|| "file".into());
                    let label = format!("MISSING  {name}");
                    c.text(Body, start, text_mid, &label, 0xffd1d6, text_end);
                    continue;
                }
                let source = if clip.turn == 0 {
                    format!("In {}", clip.source)
                } else {
                    format!("In {}  {}deg", clip.source, u16::from(clip.turn) * 90)
                };
                let volume = if clip.is_ducked() {
                    format!(
                        "{} {:.1}%  Duck",
                        if clip.muted { "Muted" } else { "Volume" },
                        clip.gain * 100.
                    )
                } else {
                    format!(
                        "{} {:.1}%",
                        if clip.muted { "Muted" } else { "Volume" },
                        clip.gain * 100.
                    )
                };
                let opacity = format!("Opacity {:.1}%", clip.opacity * 100.);
                let volume_x = start + 82_f32.max(c.font.width(Body, &source) + 14.);
                let opacity_x = volume_x + 132_f32.max(c.font.width(Body, &volume) + 14.);
                if opacity_x + c.font.width(Body, &opacity) <= text_end {
                    c.text(Body, start, text_mid, &source, white, text_end);
                    c.text(Body, volume_x, text_mid, &volume, white, text_end);
                    c.text(Body, opacity_x, text_mid, &opacity, white, text_end);
                } else {
                    let duck_suffix = if clip.is_ducked() { "  Duck" } else { "" };
                    let short = if clip.turn == 0 {
                        format!(
                            "In {}   {}{:.1}%   Vis {:.1}%{duck_suffix}",
                            clip.source,
                            if clip.muted { "Muted " } else { "Vol " },
                            clip.gain * 100.,
                            clip.opacity * 100.
                        )
                    } else {
                        format!(
                            "In {} {}deg   {}{:.1}%   Vis {:.1}%{duck_suffix}",
                            clip.source,
                            u16::from(clip.turn) * 90,
                            if clip.muted { "Muted " } else { "Vol " },
                            clip.gain * 100.,
                            clip.opacity * 100.
                        )
                    };
                    c.text(Hint, start, text_mid, &short, white, text_end);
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
                let y = top + TOOLS + ghost.lane as f32 * row_h;
                let color = if ghost.valid { gold } else { 0xe05a5a };
                c.rect(vis_left, y, w, 2., color);
                c.rect(vis_left, y + clip_h - 2., w, 2., color);
                if g_left >= track_left - 0.5 {
                    c.rect(vis_left, y, 2., clip_h, color);
                }
                if g_right <= track_right + 0.5 {
                    c.rect(vis_left + w - 2., y, 2., clip_h, color);
                }
            }
        }
        if let Some(ov) = cut_preview {
            let ov_top = ruler;
            let ov_h = (top + TOOLS + row_h * p.tracks.len() as f32) - ov_top;
            if ov.preview_cut {
                for &seam in ov.seams {
                    if seam == 0 || seam >= frames {
                        continue;
                    }
                    let sx = x(seam);
                    if sx >= track_left - 0.5 && sx <= track_right + 0.5 {
                        let clamped = sx.clamp(track_left, track_right);
                        c.rect_alpha(clamped - 1., ov_top, 2., ov_h, 0xff8c5b, 0.90);
                    }
                }
            } else {
                for &(s, e) in ov.ranges {
                    let vis_l = x(s).max(track_left);
                    let vis_r = x(e).min(track_right);
                    let w = (vis_r - vis_l).max(0.);
                    if w > 0. {
                        c.rect_alpha(vis_l, ov_top, w, ov_h, 0xe05668, 0.22);
                        if x(s) >= track_left - 0.5 && x(s) <= track_right + 0.5 {
                            c.rect_alpha(
                                x(s).clamp(track_left, track_right),
                                ov_top,
                                1.5,
                                ov_h,
                                0xff7b8b,
                                0.85,
                            );
                        }
                        if x(e) >= track_left - 0.5 && x(e) <= track_right + 0.5 {
                            c.rect_alpha(
                                (x(e) - 1.5).clamp(track_left, track_right),
                                ov_top,
                                1.5,
                                ov_h,
                                0xff7b8b,
                                0.85,
                            );
                        }
                    }
                }
            }
        }
        if playhead_visible {
            let pos = playhead_x.clamp(track_left, track_right);
            c.rect(
                pos - 1.,
                top + TOOLS - 5.,
                2.,
                row_h * p.tracks.len() as f32 + 5.,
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
                    row_h * p.tracks.len() as f32 + 4.,
                    0x56e0d8,
                );
            }
        }
        let bar_y = top + TOOLS + row_h * p.tracks.len() as f32;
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
        let [cc_x, cc_y, cc_w, cc_h] = cc_pill_rect(&self.font, width, h, frames);
        let cc_lit = captions_open || (!p.captions.is_empty() && !p.hide_captions);
        c.rect(
            cc_x,
            cc_y,
            cc_w,
            cc_h,
            if captions_open {
                0x31547c
            } else if cc_lit {
                0x276456
            } else {
                0x1b222d
            },
        );
        c.centered(
            Hint,
            [cc_x + cc_w / 2., cc_y + cc_h / 2.],
            "CC",
            if cc_lit { white } else { 0x8995a6 },
        );
        let note_end = cc_x - 12.;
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
                        captions_open: false,
                        snap_guide: None,
                        move_ghost: None,
                        waveforms: None,
                        missing: None,
                        dialogue: None,
                        cut_preview: None,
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
                captions_open: false,
                snap_guide: Some(25),
                move_ghost: None,
                waveforms: None,
                missing: None,
                dialogue: None,
                cut_preview: None,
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
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: None,
                missing: None,
                dialogue: None,
                cut_preview: None,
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
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: None,
                missing: None,
                dialogue: None,
                cut_preview: None,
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

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn waveforms_render_in_trough_for_video_audio_muted_and_zero_gain_clips() -> anyhow::Result<()>
    {
        use rust_video_engine::audio::waveform::{RATE, Waveform};
        use std::{collections::HashMap, sync::Arc};

        let path = std::path::PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let p_base = Project::demo(&path, 1, 60, false)?;
        let clip_tmpl = p_base.tracks[0][0].clone();
        let mut p = p_base;
        // Lane 0: active video with gain 1.0
        p.tracks[0][0].gain = 1.0;
        // Lane 1: active audio-only with gain 1.0
        p.tracks.push(vec![rust_video_engine::timeline::Clip {
            audio_only: true,
            dialogue: false,
            gain: 1.0,
            turn: 0,
            ..clip_tmpl.clone()
        }]);
        // Lane 2: muted video with gain 1.0
        p.tracks.push(vec![rust_video_engine::timeline::Clip {
            muted: true,
            gain: 1.0,
            turn: 0,
            ..clip_tmpl.clone()
        }]);
        // Lane 3: zero-gain video
        p.tracks.push(vec![rust_video_engine::timeline::Clip {
            gain: 0.0,
            turn: 0,
            ..clip_tmpl
        }]);
        assert_eq!(row_height(p.tracks.len()), 38.0);

        let wf = Arc::new(Waveform::from_stereo(&[[0.9, -0.9]; 96_000], RATE));
        let mut map = HashMap::new();
        map.insert(p.tracks[0][0].path.clone(), wf);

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
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: Some(Waveforms::Map(&map)),
                missing: None,
                dialogue: None,
                cut_preview: None,
                note: super::super::HELP,
            },
        );
        let pixels = gpu.readback(&target)?;
        let px = |x: usize, y: usize| -> [u8; 3] {
            let i = (y * width as usize + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let top = height as usize - super::height(4) as usize + TOOLS as usize;
        // Sample well past the header text at x = 600, middle of trough (row_y + 22).
        let video_bar = px(600, top + 22);
        let audio_bar = px(600, top + 38 + 22);
        let muted_bar = px(600, top + 38 * 2 + 22);
        let zero_gain = px(600, top + 38 * 3 + 22);

        // Active video bar is brightly lifted over dark trough.
        assert!(
            video_bar[0] > 140 && video_bar[2] > 180,
            "expected bright ice-white video waveform bar, got {video_bar:?}"
        );
        // Audio-only bar is distinctly mint-teal (green/blue > red).
        assert!(
            audio_bar[1] > 160 && audio_bar[1] > audio_bar[0] + 40,
            "expected bright mint-teal audio waveform bar, got {audio_bar:?}"
        );
        // Muted bar is noticeably dimmer than active video bar.
        assert!(
            muted_bar[2] + 30 < video_bar[2],
            "expected muted waveform {muted_bar:?} dimmer than active {video_bar:?}"
        );
        // Zero-gain clip shows only the darkened lane-3 trough (0x93435e over 0x0a0e16 @ 0.30).
        assert!(
            zero_gain[0].abs_diff(106) <= 2
                && zero_gain[1].abs_diff(51) <= 2
                && zero_gain[2].abs_diff(72) <= 2,
            "expected empty trough for zero-gain clip, got {zero_gain:?}"
        );

        // Zoomed & scrolled panel must clip waveform bars at the track left edge (gutter x=55 stays ink).
        let mut view = View::fit();
        view.zoom_on_frame(3.0, 30, width as f32, 60);
        let zoomed_target = gpu.target_size([width, height]);
        panel.draw(
            &gpu,
            &zoomed_target.create_view(&Default::default()),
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
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: Some(Waveforms::Map(&map)),
                missing: None,
                dialogue: None,
                cut_preview: None,
                note: super::super::HELP,
            },
        );
        let zpx = gpu.readback(&zoomed_target)?;
        let gutter = ((top + 22) * width as usize + 55) * 4;
        assert_eq!(&zpx[gutter..gutter + 3], &[18, 23, 32]);
        Ok(())
    }

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn inspector_controls_hit_test_and_render_at_both_window_sizes() -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut p = Project::demo(std::path::Path::new(&path), 1, 60, false)?;
        p.tracks[0][0].at = 10;
        let mut audio_clip = p.tracks[0][0].clone();
        audio_clip.audio_only = true;
        audio_clip.gain = 0.5;
        p.tracks.push(vec![audio_clip]);
        let mut zero_clip = p.tracks[0][0].clone();
        zero_clip.gain = 0.0;
        p.tracks.push(vec![zero_clip]);

        let gpu = gpu::Gpu::new(&gpu::instance(), p.info(), None)?;
        let panel = Panel::new(&gpu, 1.);

        for [width, height] in [[800u32, 620u32], [1000u32, 820u32]] {
            let w = width as f32;
            let (_, v_left, v_right) = slider_track(w, SliderKind::Volume);
            let (_, o_left, o_right) = slider_track(w, SliderKind::Opacity);
            assert!(v_right - v_left >= 20.);
            assert!(o_right - o_left >= 20.);
            assert_eq!(slider_value(w, SliderKind::Volume, v_left - 20.), 0.);
            assert_eq!(
                slider_value(w, SliderKind::Volume, (v_left + v_right) * 0.5),
                0.5
            );
            assert_eq!(slider_value(w, SliderKind::Opacity, o_right + 20.), 1.);

            // Active video clip enables all inspector controls (including Duck when another audio track overlaps).
            assert_eq!(
                inspector_at(ROTATE_X + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::Rotate)
            );
            assert_eq!(
                inspector_at(DETACH_X + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::DetachAudio)
            );
            assert_eq!(
                inspector_at(DUCK_X + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::Duck)
            );
            assert_eq!(
                inspector_at(DIALOGUE_X + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::Dialogue)
            );
            assert_eq!(
                inspector_at(v_left + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::Slider(SliderKind::Volume))
            );
            assert_eq!(
                inspector_at(o_left + 10., 47., w, &p, 0, 15, false),
                Some(InspectorHit::Slider(SliderKind::Opacity))
            );

            // Audio-only clip enables Duck, Keep Voice, and Volume only.
            assert_eq!(inspector_at(ROTATE_X + 10., 47., w, &p, 1, 15, false), None);
            assert_eq!(inspector_at(DETACH_X + 10., 47., w, &p, 1, 15, false), None);
            assert_eq!(
                inspector_at(DUCK_X + 10., 47., w, &p, 1, 15, false),
                Some(InspectorHit::Duck)
            );
            assert_eq!(
                inspector_at(DIALOGUE_X + 10., 47., w, &p, 1, 15, false),
                Some(InspectorHit::Dialogue)
            );
            assert_eq!(
                inspector_at(v_left + 10., 47., w, &p, 1, 15, false),
                Some(InspectorHit::Slider(SliderKind::Volume))
            );
            assert_eq!(inspector_at(o_left + 10., 47., w, &p, 1, 15, false), None);

            // Zero-gain video clip disables Detach Audio, Duck, and Keep Voice (unless interactive).
            assert_eq!(inspector_at(DETACH_X + 10., 47., w, &p, 2, 15, false), None);
            assert_eq!(inspector_at(DUCK_X + 10., 47., w, &p, 2, 15, false), None);
            assert_eq!(
                inspector_at(DIALOGUE_X + 10., 47., w, &p, 2, 15, false),
                None
            );
            assert_eq!(
                inspector_at(DIALOGUE_X + 10., 47., w, &p, 2, 15, true),
                Some(InspectorHit::Dialogue)
            );
            assert_eq!(
                inspector_at(ROTATE_X + 10., 47., w, &p, 2, 15, false),
                Some(InspectorHit::Rotate)
            );

            // Empty gap disables all inspector controls.
            assert_eq!(inspector_at(ROTATE_X + 10., 47., w, &p, 0, 0, false), None);
            assert_eq!(inspector_at(DUCK_X + 10., 47., w, &p, 0, 0, false), None);
            assert_eq!(
                inspector_at(DIALOGUE_X + 10., 47., w, &p, 0, 0, false),
                None
            );
            assert_eq!(inspector_at(v_left + 10., 47., w, &p, 0, 0, false), None);

            // Render panel and verify inspector bar background + active gold Volume bar pixels.
            let target = gpu.target_size([width, height]);
            panel.draw(
                &gpu,
                &target.create_view(&Default::default()),
                [w, height as f32],
                &p,
                Status {
                    scale_override: None,
                    view: View::fit(),
                    frame: 15,
                    lane: 0,
                    playing: false,
                    history: None,
                    snap_enabled: true,
                    captions_open: false,
                    snap_guide: None,
                    move_ghost: None,
                    waveforms: None,
                    missing: None,
                    dialogue: None,
                    cut_preview: None,
                    note: super::super::HELP,
                },
            );
            let pixels = gpu.readback(&target)?;
            let top = height as usize - super::height(3) as usize;
            let bar_y = top + 47;
            let bg = ((top + 36) * width as usize + 20) * 4;
            assert_eq!(&pixels[bg..bg + 3], &[24, 31, 43]);
            let vol_mid = (bar_y * width as usize + ((v_left + v_right) * 0.5) as usize) * 4;
            assert_eq!(&pixels[vol_mid..vol_mid + 3], &[255, 197, 91]);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires Metal and VIDEO_SAMPLE with at least 60 frames"]
    fn ducked_waveform_renders_attenuated_bars_and_gold_envelope_curve() -> anyhow::Result<()> {
        use rust_video_engine::{
            audio::waveform::{RATE, Waveform},
            timeline::GainPoint,
        };
        use std::{collections::HashMap, sync::Arc};

        let path = std::path::PathBuf::from(std::env::var_os("VIDEO_SAMPLE").unwrap());
        let mut p = Project::demo(&path, 1, 60, false)?;
        p.tracks[0][0].audio_only = true;
        p.tracks[0][0].gain = 1.0;
        let src = p.tracks[0][0].source;
        p.tracks[0][0].envelope = vec![
            GainPoint {
                source: src + 15,
                gain: 1.0,
            },
            GainPoint {
                source: src + 20,
                gain: 0.25,
            },
            GainPoint {
                source: src + 40,
                gain: 0.25,
            },
            GainPoint {
                source: src + 45,
                gain: 1.0,
            },
        ];

        let wf = Arc::new(Waveform::from_stereo(&[[0.9, -0.9]; 96_000], RATE));
        let mut map = HashMap::new();
        map.insert(p.tracks[0][0].path.clone(), wf);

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
                frame: 30,
                lane: 0,
                playing: false,
                history: None,
                snap_enabled: true,
                captions_open: false,
                snap_guide: None,
                move_ghost: None,
                waveforms: Some(Waveforms::Map(&map)),
                missing: None,
                dialogue: None,
                cut_preview: None,
                note: super::super::HELP,
            },
        );
        let pixels = gpu.readback(&target)?;
        let top = height as usize - super::height(1) as usize;
        // Ducked button renders emerald (0x276456 = 39, 100, 86).
        let btn = ((top + 42) * width as usize + (DUCK_X + 6.) as usize) * 4;
        assert_eq!(&pixels[btn..btn + 3], &[39, 100, 86]);

        let scale = View::fit().scale(60, width as f32);
        let row_y = top + TOOLS as usize;
        let full_x = scale.x_of(55.0).round() as usize;
        let duck_x = scale.x_of(35.0).round() as usize;
        let upper_y = row_y + 18;
        let px = |x: usize, y: usize| -> [u8; 3] {
            let i = (y * width as usize + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        // Full region stays bright mint-teal near top of trough; ducked region drops well below upper_y.
        let full_px = px(full_x, upper_y);
        let duck_px = px(duck_x, upper_y);
        assert!(
            full_px[1] > duck_px[1] + 50,
            "expected ducked upper trough {duck_px:?} darker than unducked {full_px:?}"
        );
        // Gold envelope line appears inside the ducked trough column.
        let mut gold_hits = 0usize;
        for y in (row_y + 16)..(row_y + 34) {
            let p = px(duck_x, y);
            if p[0] > 210 && p[1] > 165 && p[2] < 130 {
                gold_hits += 1;
            }
        }
        assert!(
            gold_hits >= 1,
            "expected gold envelope curve inside ducked column"
        );
        Ok(())
    }
}
