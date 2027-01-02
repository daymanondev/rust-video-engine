//! Full-Unicode captions sidebar, layout/hit-testing, and in-place text editor.
use crate::gpu::Gpu;
use anyhow::Result;
use core_graphics::{
    base::kCGImageAlphaPremultipliedLast,
    color_space::CGColorSpace,
    context::{CGContext, CGLineJoin},
    geometry::{CGPoint, CGRect, CGSize},
};
use core_text::{
    font::{
        CTFont, kCTFontEmphasizedSystemFontType, kCTFontSystemFontType, new_ui_font_for_language,
    },
    line::CTLine,
};
use rust_video_engine::timeline::caption_overlay::{
    fill_rounded_rect, make_ct_line, with_autorelease_pool,
};
use rust_video_engine::timeline::{
    Caption, Project,
    srt::{MAX_CAPTION_BYTES, format_timestamp, frame_to_ms},
};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use wgpu::{util::DeviceExt, *};
use winit::{
    event::{Ime, KeyEvent},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

const HEADER_H: f32 = 124.0;
const PAD: f32 = 10.0;
const BTN_GAP: f32 = 6.0;
const CARD_GAP: f32 = 8.0;
const CARD_PAD_X: f32 = 10.0;
const CARD_HEADER_H: f32 = 22.0;
const CARD_BOTTOM_PAD: f32 = 10.0;
const CARD_MIN_H: f32 = 58.0;
const BODY_FONT_SIZE: f64 = 13.0;
const SMALL_FONT_SIZE: f64 = 11.5;
const TITLE_FONT_SIZE: f64 = 13.5;
const LINE_H: f32 = 18.0;

pub(super) fn sidebar_width(window_w: f32) -> f32 {
    (window_w * 0.30).round().clamp(250.0, 320.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WhisperLang {
    #[default]
    Auto,
    Vi,
    En,
}

impl WhisperLang {
    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Vi => "vi",
            Self::En => "en",
        }
    }

    pub fn pill_label(self) -> &'static str {
        match self {
            Self::Auto => "Lang: Auto",
            Self::Vi => "Lang: VI",
            Self::En => "Lang: EN",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Vi,
            Self::Vi => Self::En,
            Self::En => Self::Auto,
        }
    }
}

pub(super) use rust_video_engine::whisper::ModelPreset;
pub(super) trait ModelControls {
    fn pill_label(self) -> &'static str;
    fn next(self) -> Self;
}

impl ModelControls for ModelPreset {
    fn pill_label(self) -> &'static str {
        match self {
            Self::Turbo => "Turbo",
            Self::Small => "Small",
            Self::Base => "Base",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Turbo => Self::Small,
            Self::Small => Self::Base,
            Self::Base => Self::Turbo,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WhisperUiState {
    pub lang: WhisperLang,
    pub model: ModelPreset,
    /// `Some((stage_u8, percent))` while a background transcription job is active.
    pub active_progress: Option<(u8, u32)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CutUiState {
    pub silence_preset: super::cut_preview::SilencePreset,
    pub preview_active: bool,
    pub preview_cut_mode: bool,
    pub preview_cue_index: Option<usize>,
    pub removed_tenths_sec: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidebarHit {
    Close,
    Add,
    ToggleBurn,
    ExportSrt,
    AutoTranscribe,
    CycleLanguage,
    CycleModel,
    CancelTranscribe,
    PreviewSilence,
    CycleSilence,
    ApplyCutPreview,
    ToggleCutMode,
    CancelCutPreview,
    CutCue(usize),
    DeleteCue(usize),
    // Start frames remain stable when committing another cue shifts its index.
    Cue(u32),
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditOutcome {
    Continue,
    Commit,
    Cancel,
    Noop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CaptionEdit {
    pub index: Option<usize>,
    pub range: (u32, u32),
    pub draft: String,
    pub cursor: usize,
    pub preedit: String,
    pub preedit_cursor: Option<(usize, usize)>,
}

fn is_mac_pua_function_key(ch: char) -> bool {
    ('\u{F700}'..='\u{F8FF}').contains(&ch)
}

pub(super) fn sanitize_input(raw: &str, allow_newline: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    for ch in normalized.chars() {
        if is_mac_pua_function_key(ch) {
            continue;
        }
        if ch == '\n' {
            if allow_newline {
                out.push('\n');
            }
            continue;
        }
        if ch == '\t' {
            out.push(' ');
            continue;
        }
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let idx = idx.min(s.len());
    s[..idx].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let idx = idx.min(s.len());
    if idx >= s.len() {
        return s.len();
    }
    let ch = s[idx..].chars().next().unwrap();
    idx + ch.len_utf8()
}

fn paste_clipboard() -> Option<String> {
    let output = Command::new("/usr/bin/pbpaste").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

impl CaptionEdit {
    pub(super) fn existing(index: usize, cue: &Caption) -> Self {
        let len = cue.text.len();
        Self {
            index: Some(index),
            range: (cue.at, cue.length),
            draft: cue.text.clone(),
            cursor: len,
            preedit: String::new(),
            preedit_cursor: None,
        }
    }

    pub(super) fn new_cue(at: u32, length: u32) -> Self {
        Self {
            index: None,
            range: (at, length),
            draft: String::new(),
            cursor: 0,
            preedit: String::new(),
            preedit_cursor: None,
        }
    }

    pub(super) fn display_text(&self) -> (String, usize) {
        if self.preedit.is_empty() {
            return (self.draft.clone(), self.cursor.min(self.draft.len()));
        }
        let cursor = self.cursor.min(self.draft.len());
        let mut combined = String::with_capacity(self.draft.len() + self.preedit.len());
        combined.push_str(&self.draft[..cursor]);
        combined.push_str(&self.preedit);
        combined.push_str(&self.draft[cursor..]);
        let caret = match self.preedit_cursor {
            Some((_, end)) => cursor + end.min(self.preedit.len()),
            None => cursor + self.preedit.len(),
        };
        (combined, caret)
    }

    pub(super) fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let mut inserted = false;
        for ch in text.chars() {
            let need = ch.len_utf8();
            if self.draft.len() + need > MAX_CAPTION_BYTES {
                break;
            }
            let pos = self.cursor.min(self.draft.len());
            self.draft.insert(pos, ch);
            self.cursor = pos + need;
            inserted = true;
        }
        inserted
    }

    pub(super) fn handle_ime(&mut self, ime: Ime) -> bool {
        match ime {
            Ime::Preedit(text, cursor) => {
                let clean = sanitize_input(&text, true);
                self.preedit_cursor = cursor.map(|(a, b)| (a.min(clean.len()), b.min(clean.len())));
                self.preedit = clean;
                true
            }
            Ime::Commit(text) => {
                self.preedit.clear();
                self.preedit_cursor = None;
                let clean = sanitize_input(&text, true);
                self.insert_text(&clean);
                true
            }
            Ime::Disabled => {
                let had = !self.preedit.is_empty();
                self.preedit.clear();
                self.preedit_cursor = None;
                had
            }
            Ime::Enabled => false,
        }
    }

    pub(super) fn handle_key(
        &mut self,
        event: &KeyEvent,
        modifiers: ModifiersState,
    ) -> EditOutcome {
        let PhysicalKey::Code(key) = event.physical_key else {
            return EditOutcome::Noop;
        };
        self.apply_key(key, event.text.as_deref(), modifiers)
    }

    fn apply_key(
        &mut self,
        key: KeyCode,
        text: Option<&str>,
        modifiers: ModifiersState,
    ) -> EditOutcome {
        let command = modifiers.super_key() || modifiers.control_key();
        if command {
            return match key {
                KeyCode::KeyV => {
                    if let Some(raw) = paste_clipboard() {
                        let clean = sanitize_input(&raw, true);
                        if self.insert_text(&clean) {
                            return EditOutcome::Continue;
                        }
                    }
                    EditOutcome::Noop
                }
                KeyCode::ArrowLeft => {
                    let line_start = self.draft[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
                    self.cursor = if self.cursor == line_start {
                        0
                    } else {
                        line_start
                    };
                    EditOutcome::Continue
                }
                KeyCode::ArrowRight => {
                    let line_end = self.draft[self.cursor..]
                        .find('\n')
                        .map_or(self.draft.len(), |i| self.cursor + i);
                    self.cursor = if self.cursor == line_end {
                        self.draft.len()
                    } else {
                        line_end
                    };
                    EditOutcome::Continue
                }
                KeyCode::Backspace => {
                    let line_start = self.draft[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
                    let target = if self.cursor == line_start && self.cursor > 0 {
                        prev_char_boundary(&self.draft, self.cursor)
                    } else {
                        line_start
                    };
                    self.draft.drain(target..self.cursor);
                    self.cursor = target;
                    EditOutcome::Continue
                }
                _ => EditOutcome::Noop,
            };
        }

        match key {
            KeyCode::Escape => EditOutcome::Cancel,
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if modifiers.shift_key() {
                    if self.insert_text("\n") {
                        EditOutcome::Continue
                    } else {
                        EditOutcome::Noop
                    }
                } else {
                    EditOutcome::Commit
                }
            }
            KeyCode::Backspace => {
                if self.cursor == 0 {
                    return EditOutcome::Noop;
                }
                let target = if modifiers.alt_key() {
                    let mut idx = self.cursor;
                    while idx > 0 {
                        let prev = prev_char_boundary(&self.draft, idx);
                        if !self.draft[prev..idx].chars().all(char::is_whitespace) {
                            break;
                        }
                        idx = prev;
                    }
                    while idx > 0 {
                        let prev = prev_char_boundary(&self.draft, idx);
                        if self.draft[prev..idx].chars().all(char::is_whitespace) {
                            break;
                        }
                        idx = prev;
                    }
                    idx
                } else {
                    prev_char_boundary(&self.draft, self.cursor)
                };
                self.draft.drain(target..self.cursor);
                self.cursor = target;
                EditOutcome::Continue
            }
            KeyCode::Delete => {
                if self.cursor >= self.draft.len() {
                    return EditOutcome::Noop;
                }
                let next = next_char_boundary(&self.draft, self.cursor);
                self.draft.drain(self.cursor..next);
                EditOutcome::Continue
            }
            KeyCode::ArrowLeft => {
                let next = prev_char_boundary(&self.draft, self.cursor);
                if next == self.cursor {
                    EditOutcome::Noop
                } else {
                    self.cursor = next;
                    EditOutcome::Continue
                }
            }
            KeyCode::ArrowRight => {
                let next = next_char_boundary(&self.draft, self.cursor);
                if next == self.cursor {
                    EditOutcome::Noop
                } else {
                    self.cursor = next;
                    EditOutcome::Continue
                }
            }
            KeyCode::Home => {
                self.cursor = 0;
                EditOutcome::Continue
            }
            KeyCode::End => {
                self.cursor = self.draft.len();
                EditOutcome::Continue
            }
            _ => {
                let Some(raw) = text else {
                    return EditOutcome::Noop;
                };
                let clean = sanitize_input(raw, false);
                if self.insert_text(&clean) {
                    EditOutcome::Continue
                } else {
                    EditOutcome::Noop
                }
            }
        }
    }
}

pub(super) fn srt_destination(project: &Path) -> Result<PathBuf> {
    rust_video_engine::timeline::output_path(project, "-captions", "srt")
}

struct WrappedLine {
    text: String,
    start_byte: usize,
    end_byte: usize,
}

fn wrap_with_offsets(text: &str, font: &CTFont, max_width: f64) -> Vec<WrappedLine> {
    let mut out = Vec::new();
    if text.is_empty() {
        out.push(WrappedLine {
            text: String::new(),
            start_byte: 0,
            end_byte: 0,
        });
        return out;
    }
    let mut offset = 0usize;
    let parts: Vec<&str> = text.split('\n').collect();
    for (pi, part) in parts.iter().enumerate() {
        if part.is_empty() {
            out.push(WrappedLine {
                text: String::new(),
                start_byte: offset,
                end_byte: offset,
            });
        } else {
            let mut line_start = 0usize;
            let mut cursor = 0usize;
            while cursor < part.len() {
                let mut best_end = cursor;
                let mut last_space: Option<usize> = None;
                let mut next = cursor;
                while next < part.len() {
                    let ch = part[next..].chars().next().unwrap();
                    let ch_end = next + ch.len_utf8();
                    let slice = &part[line_start..ch_end];
                    let w = make_ct_line(slice, font).get_typographic_bounds().width;
                    if w > max_width && next > line_start {
                        if let Some(sp) = last_space {
                            best_end = sp;
                        } else {
                            best_end = next;
                        }
                        break;
                    }
                    if ch.is_whitespace() {
                        last_space = Some(ch_end);
                    }
                    best_end = ch_end;
                    next = ch_end;
                }
                let trimmed_end = if best_end < part.len() && last_space == Some(best_end) {
                    part[line_start..best_end].trim_end().len() + line_start
                } else {
                    best_end
                };
                out.push(WrappedLine {
                    text: part[line_start..trimmed_end].to_owned(),
                    start_byte: offset + line_start,
                    end_byte: offset + best_end,
                });
                cursor = best_end;
                line_start = best_end;
            }
        }
        offset += part.len();
        if pi + 1 < parts.len() {
            offset += 1;
        }
    }
    out
}

fn fill_rect_top(ctx: &CGContext, canvas_h: f64, x: f32, y: f32, w: f32, h: f32) {
    ctx.fill_rect(CGRect::new(
        &CGPoint::new(f64::from(x), canvas_h - f64::from(y + h)),
        &CGSize::new(f64::from(w), f64::from(h)),
    ));
}

fn stroke_rect_top(ctx: &CGContext, canvas_h: f64, x: f32, y: f32, w: f32, h: f32, lw: f64) {
    let half = (lw * 0.5) as f32;
    ctx.set_line_width(lw);
    ctx.stroke_rect(CGRect::new(
        &CGPoint::new(f64::from(x + half), canvas_h - f64::from(y + h - half)),
        &CGSize::new(
            f64::from((w - lw as f32).max(0.0)),
            f64::from((h - lw as f32).max(0.0)),
        ),
    ));
}

fn fill_rounded_top(ctx: &CGContext, canvas_h: f64, x: f32, y: f32, w: f32, h: f32, r: f64) {
    let x = f64::from(x);
    let y = canvas_h - f64::from(y + h);
    let w = f64::from(w);
    let h = f64::from(h);
    fill_rounded_rect(ctx, x, y, w, h, r);
}

fn rgb(ctx: &CGContext, hex: u32, alpha: f64) {
    ctx.set_rgb_fill_color(
        f64::from((hex >> 16) & 0xff) / 255.0,
        f64::from((hex >> 8) & 0xff) / 255.0,
        f64::from(hex & 0xff) / 255.0,
        alpha,
    );
}

fn rgb_stroke(ctx: &CGContext, hex: u32, alpha: f64) {
    ctx.set_rgb_stroke_color(
        f64::from((hex >> 16) & 0xff) / 255.0,
        f64::from((hex >> 8) & 0xff) / 255.0,
        f64::from(hex & 0xff) / 255.0,
        alpha,
    );
}

fn draw_line_top(ctx: &CGContext, canvas_h: f64, x: f32, baseline_y: f32, line: &CTLine, hex: u32) {
    rgb(ctx, hex, 1.0);
    ctx.set_text_position(f64::from(x), canvas_h - f64::from(baseline_y));
    line.draw(ctx);
}

fn draw_centered_text(
    ctx: &CGContext,
    canvas_h: f64,
    cx: f32,
    cy: f32,
    text: &str,
    font: &CTFont,
    hex: u32,
) {
    let line = make_ct_line(text, font);
    let b = line.get_typographic_bounds();
    let x = cx - b.width as f32 * 0.5;
    let baseline = cy + (font.ascent() - font.descent()) as f32 * 0.5;
    draw_line_top(ctx, canvas_h, x, baseline, &line, hex);
}

fn header_rects(width: f32) -> ([f32; 4], [f32; 4], [f32; 4], [f32; 4]) {
    let close = [width - 32.0, 6.0, 24.0, 20.0];
    let inner = (width - PAD * 2.0 - BTN_GAP * 2.0).max(120.0);
    let add_w = (inner * 0.27).round();
    let burn_w = (inner * 0.39).round();
    let exp_w = (inner - add_w - burn_w).max(40.0);
    let y = 32.0;
    let h = 24.0;
    let add = [PAD, y, add_w, h];
    let burn = [PAD + add_w + BTN_GAP, y, burn_w, h];
    let export = [PAD + add_w + BTN_GAP + burn_w + BTN_GAP, y, exp_w, h];
    (close, add, burn, export)
}

struct WhisperRowRects {
    auto: [f32; 4],
    lang: [f32; 4],
    model: [f32; 4],
    progress: [f32; 4],
    cancel: [f32; 4],
}

fn whisper_row_rects(width: f32) -> WhisperRowRects {
    let inner = (width - PAD * 2.0 - BTN_GAP * 2.0).max(120.0);
    let y = 62.0;
    let h = 24.0;
    let auto_w = (inner * 0.44).round();
    let lang_w = (inner * 0.32).round();
    let model_w = (inner - auto_w - lang_w).max(38.0);
    let auto = [PAD, y, auto_w, h];
    let lang = [PAD + auto_w + BTN_GAP, y, lang_w, h];
    let model = [PAD + auto_w + BTN_GAP + lang_w + BTN_GAP, y, model_w, h];

    let active_inner = (width - PAD * 2.0 - BTN_GAP).max(120.0);
    let cancel_w = (active_inner * 0.28).round().max(52.0);
    let bar_w = (active_inner - cancel_w).max(60.0);
    let progress = [PAD, y, bar_w, h];
    let cancel = [PAD + bar_w + BTN_GAP, y, cancel_w, h];
    WhisperRowRects {
        auto,
        lang,
        model,
        progress,
        cancel,
    }
}

struct CutRowRects {
    silence: [f32; 4],
    preset: [f32; 4],
    apply: [f32; 4],
    mode: [f32; 4],
    cancel: [f32; 4],
}

fn cut_row_rects(width: f32) -> CutRowRects {
    let y = 92.0;
    let h = 24.0;
    let idle_inner = (width - PAD * 2.0 - BTN_GAP).max(120.0);
    let silence_w = (idle_inner * 0.58).round();
    let preset_w = (idle_inner - silence_w).max(60.0);
    let silence = [PAD, y, silence_w, h];
    let preset = [PAD + silence_w + BTN_GAP, y, preset_w, h];

    let active_inner = (width - PAD * 2.0 - BTN_GAP * 2.0).max(120.0);
    let apply_w = (active_inner * 0.44).round();
    let mode_w = (active_inner * 0.30).round();
    let cancel_w = (active_inner - apply_w - mode_w).max(48.0);
    let apply = [PAD, y, apply_w, h];
    let mode = [PAD + apply_w + BTN_GAP, y, mode_w, h];
    let cancel = [PAD + apply_w + BTN_GAP + mode_w + BTN_GAP, y, cancel_w, h];
    CutRowRects {
        silence,
        preset,
        apply,
        mode,
        cancel,
    }
}

fn in_rect(x: f32, y: f32, r: [f32; 4]) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

struct CardLayout {
    cue_index: Option<usize>,
    range: (u32, u32),
    y: f32,
    h: f32,
    cut_rect: [f32; 4],
    del_rect: [f32; 4],
    lines: Vec<WrappedLine>,
}

fn layout_cards(
    project: &Project,
    edit: Option<&CaptionEdit>,
    width: f32,
    body_font: &CTFont,
) -> (Vec<CardLayout>, f32) {
    let card_w = (width - PAD * 2.0).max(80.0);
    let text_max_w = f64::from((card_w - CARD_PAD_X * 2.0).max(40.0));
    let mut cards = Vec::new();
    let mut y = HEADER_H + PAD;

    let mut push_card = |cue_index: Option<usize>, range: (u32, u32), text: &str| {
        let lines = wrap_with_offsets(text, body_font, text_max_w);
        let h = (CARD_HEADER_H + 6.0 + lines.len().max(1) as f32 * LINE_H + CARD_BOTTOM_PAD)
            .max(CARD_MIN_H);
        let del_rect = [PAD + card_w - 34.0, y + 4.0, 28.0, 16.0];
        let cut_rect = [PAD + card_w - 70.0, y + 4.0, 32.0, 16.0];
        cards.push(CardLayout {
            cue_index,
            range,
            y,
            h,
            cut_rect,
            del_rect,
            lines,
        });
        y += h + CARD_GAP;
    };

    let mut inserted_new = false;
    for (i, cue) in project.captions.iter().enumerate() {
        if let Some(ed) = edit
            && ed.index.is_none()
            && !inserted_new
            && ed.range.0 < cue.at
        {
            let (display, _) = ed.display_text();
            push_card(None, ed.range, &display);
            inserted_new = true;
        }
        if let Some(ed) = edit
            && ed.index == Some(i)
        {
            let (display, _) = ed.display_text();
            push_card(Some(i), (cue.at, cue.length), &display);
        } else {
            push_card(Some(i), (cue.at, cue.length), &cue.text);
        }
    }
    if let Some(ed) = edit
        && ed.index.is_none()
        && !inserted_new
    {
        let (display, _) = ed.display_text();
        push_card(None, ed.range, &display);
    }

    let content_h = (y - HEADER_H + PAD).max(0.0);
    (cards, content_h)
}

pub(super) fn max_scroll(
    project: &Project,
    edit: Option<&CaptionEdit>,
    width: f32,
    height: f32,
) -> f32 {
    with_autorelease_pool(|| {
        let body_font = new_ui_font_for_language(kCTFontSystemFontType, BODY_FONT_SIZE, None);
        let (_, content_h) = layout_cards(project, edit, width, &body_font);
        let view_h = (height - HEADER_H).max(0.0);
        (content_h - view_h).max(0.0)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn hit_test(
    [x, y]: [f32; 2],
    [width, height]: [f32; 2],
    scroll: f32,
    frame: u32,
    project: &Project,
    edit: Option<&CaptionEdit>,
    whisper: WhisperUiState,
    cut_ui: CutUiState,
) -> SidebarHit {
    if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
        return SidebarHit::Body;
    }
    let (close, add, burn, export) = header_rects(width);
    if in_rect(x, y, close) {
        return SidebarHit::Close;
    }
    if in_rect(x, y, add) {
        return SidebarHit::Add;
    }
    if in_rect(x, y, burn) {
        return SidebarHit::ToggleBurn;
    }
    if in_rect(x, y, export) {
        return SidebarHit::ExportSrt;
    }
    let wrow = whisper_row_rects(width);
    if whisper.active_progress.is_some() {
        if in_rect(x, y, wrow.cancel) {
            return SidebarHit::CancelTranscribe;
        }
    } else if in_rect(x, y, wrow.auto) {
        return SidebarHit::AutoTranscribe;
    } else if in_rect(x, y, wrow.lang) {
        return SidebarHit::CycleLanguage;
    } else if in_rect(x, y, wrow.model) {
        return SidebarHit::CycleModel;
    }
    let crow = cut_row_rects(width);
    if cut_ui.preview_active {
        if in_rect(x, y, crow.apply) {
            return SidebarHit::ApplyCutPreview;
        }
        if in_rect(x, y, crow.mode) {
            return SidebarHit::ToggleCutMode;
        }
        if in_rect(x, y, crow.cancel) {
            return SidebarHit::CancelCutPreview;
        }
    } else if in_rect(x, y, crow.silence) {
        return SidebarHit::PreviewSilence;
    } else if in_rect(x, y, crow.preset) {
        return SidebarHit::CycleSilence;
    }
    if y < HEADER_H {
        return SidebarHit::Body;
    }
    with_autorelease_pool(|| {
        let body_font = new_ui_font_for_language(kCTFontSystemFontType, BODY_FONT_SIZE, None);
        let (cards, _) = layout_cards(project, edit, width, &body_font);
        let active_idx = project.active_caption(frame).map(|(i, _)| i);
        let doc_y = y + scroll;
        let card_w = (width - PAD * 2.0).max(80.0);
        for card in cards {
            if doc_y >= card.y && doc_y < card.y + card.h && x >= PAD && x < PAD + card_w {
                if let Some(idx) = card.cue_index {
                    if cut_ui.preview_active {
                        let apply_rect = [
                            card.cut_rect[0] + 24.0,
                            card.del_rect[1],
                            card.del_rect[2] + 12.0,
                            card.del_rect[3],
                        ];
                        if !cut_ui.preview_cut_mode
                            && cut_ui.preview_cue_index == Some(idx)
                            && in_rect(x, doc_y, apply_rect)
                        {
                            return SidebarHit::ApplyCutPreview;
                        }
                        return SidebarHit::Cue(project.captions[idx].at);
                    }
                    let show_actions =
                        active_idx == Some(idx) || edit.and_then(|e| e.index) == Some(idx);
                    if show_actions && in_rect(x, doc_y, card.cut_rect) {
                        return SidebarHit::CutCue(idx);
                    }
                    if show_actions && in_rect(x, doc_y, card.del_rect) {
                        return SidebarHit::DeleteCue(idx);
                    }
                    return SidebarHit::Cue(project.captions[idx].at);
                }
                return SidebarHit::Body;
            }
        }
        SidebarHit::Body
    })
}

#[derive(PartialEq)]
struct RenderKey {
    size: [u32; 2],
    scale_x100: u32,
    scroll_bits: u32,
    active_idx: Option<usize>,
    captions: Vec<Caption>,
    hide_captions: bool,
    edit: Option<CaptionEdit>,
    whisper: WhisperUiState,
    cut_ui: CutUiState,
}

pub(super) struct CaptionsPanel {
    pipeline: RenderPipeline,
    sampler: Sampler,
    cached: Option<(RenderKey, BindGroup)>,
}

impl CaptionsPanel {
    pub(super) fn new(gpu: &Gpu) -> Self {
        let shader = gpu
            .device
            .create_shader_module(include_wgsl!("../timeline/caption.wgsl"));
        let pipeline = gpu
            .device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("Captions sidebar"),
                layout: None,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    targets: &[Some(ColorTargetState {
                        format: gpu.format,
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                depth_stencil: None,
                primitive: PrimitiveState {
                    topology: PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });
        let sampler = gpu.device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            sampler,
            cached: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(
        &mut self,
        gpu: &Gpu,
        target: &TextureView,
        rect: [f32; 4], // physical pixel rect [x, y, w, h]
        logical: [f32; 2],
        scale: f64,
        scroll: f32,
        frame: u32,
        project: &Project,
        edit: Option<&CaptionEdit>,
        whisper: WhisperUiState,
        cut_ui: CutUiState,
    ) {
        let [px, py, pw, ph] = rect;
        if pw < 2.0 || ph < 2.0 {
            return;
        }
        let tex_w = pw.round().max(1.0) as u32;
        let tex_h = ph.round().max(1.0) as u32;
        let active_idx = project.active_caption(frame).map(|(i, _)| i);
        let key = RenderKey {
            size: [tex_w, tex_h],
            scale_x100: (scale * 100.0).round() as u32,
            scroll_bits: scroll.to_bits(),
            active_idx,
            captions: project.captions.clone(),
            hide_captions: project.hide_captions,
            edit: edit.cloned(),
            whisper,
            cut_ui,
        };
        if self.cached.as_ref().is_none_or(|(k, _)| k != &key) {
            let rgba = rasterize_sidebar(
                logical,
                [tex_w, tex_h],
                scale,
                scroll,
                active_idx,
                project,
                edit,
                whisper,
                cut_ui,
            );
            let tex = gpu.device.create_texture_with_data(
                &gpu.upload.queue,
                &TextureDescriptor {
                    label: Some("Captions sidebar bitmap"),
                    size: Extent3d {
                        width: tex_w,
                        height: tex_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Rgba8Unorm,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                util::TextureDataOrder::LayerMajor,
                &rgba,
            );
            let view = tex.create_view(&Default::default());
            let group = gpu.device.create_bind_group(&BindGroupDescriptor {
                label: Some("Captions sidebar group"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::TextureView(&view),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.cached = Some((key, group));
        }
        let Some((_, group)) = self.cached.as_ref() else {
            return;
        };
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
            pass.set_viewport(px, py, pw, ph, 0.0, 1.0);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..4, 0..1);
        }
        gpu.upload.queue.submit([encoder.finish()]);
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_sidebar(
    [width, height]: [f32; 2],
    [tex_w, tex_h]: [u32; 2],
    scale: f64,
    scroll: f32,
    active_idx: Option<usize>,
    project: &Project,
    edit: Option<&CaptionEdit>,
    whisper: WhisperUiState,
    cut_ui: CutUiState,
) -> Vec<u8> {
    with_autorelease_pool(|| {
        let stride = tex_w as usize * 4;
        let mut ctx = CGContext::create_bitmap_context(
            None,
            tex_w as usize,
            tex_h as usize,
            8,
            stride,
            &CGColorSpace::create_device_rgb(),
            kCGImageAlphaPremultipliedLast,
        );
        ctx.set_should_antialias(true);
        ctx.set_allows_antialiasing(true);
        ctx.set_should_smooth_fonts(false);
        let sx = f64::from(tex_w) / f64::from(width.max(1.0));
        let sy = f64::from(tex_h) / f64::from(height.max(1.0));
        let _ = scale;
        ctx.scale(sx, sy);

        let h = f64::from(height);
        let title_font =
            new_ui_font_for_language(kCTFontEmphasizedSystemFontType, TITLE_FONT_SIZE, None);
        let body_font = new_ui_font_for_language(kCTFontSystemFontType, BODY_FONT_SIZE, None);
        let small_font = new_ui_font_for_language(kCTFontSystemFontType, SMALL_FONT_SIZE, None);
        let btn_font = new_ui_font_for_language(kCTFontEmphasizedSystemFontType, 12.0, None);

        // Sidebar background and left divider.
        rgb(&ctx, 0x10151f, 1.0);
        fill_rect_top(&ctx, h, 0.0, 0.0, width, height);
        rgb(&ctx, 0x263042, 1.0);
        fill_rect_top(&ctx, h, 0.0, 0.0, 1.0, height);

        // Scrollable cue list region clipped below the header.
        let (cards, content_h) = layout_cards(project, edit, width, &body_font);
        let card_w = (width - PAD * 2.0).max(80.0);
        ctx.save();
        ctx.clip_to_rect(CGRect::new(
            &CGPoint::new(0.0, 0.0),
            &CGSize::new(f64::from(width), f64::from((height - HEADER_H).max(0.0))),
        ));
        if cards.is_empty() {
            let (headline, subline) = if whisper.active_progress.is_some() {
                ("Transcribing speech...", "Press Esc or Cancel to stop")
            } else {
                ("No captions yet", "Click Auto, + Add, or drop .srt")
            };
            draw_centered_text(
                &ctx,
                h,
                width * 0.5,
                HEADER_H + 56.0,
                headline,
                &title_font,
                0x8995a6,
            );
            draw_centered_text(
                &ctx,
                h,
                width * 0.5,
                HEADER_H + 78.0,
                subline,
                &small_font,
                0x6f7c91,
            );
        } else {
            let edit_caret = edit.map(|ed| ed.display_text().1);
            for card in &cards {
                let cy = card.y - scroll;
                if cy + card.h < HEADER_H || cy > height {
                    continue;
                }
                let is_editing = match (edit, card.cue_index) {
                    (Some(ed), idx) => ed.index == idx,
                    (None, _) => false,
                };
                let is_active = card.cue_index.is_some() && card.cue_index == active_idx;
                let is_marked_cut = cut_ui.preview_active
                    && !cut_ui.preview_cut_mode
                    && card.cue_index.is_some()
                    && cut_ui.preview_cue_index == card.cue_index;
                let bg = if is_marked_cut {
                    0x2b1820
                } else if is_editing {
                    0x1b2738
                } else if is_active {
                    0x1b2230
                } else {
                    0x161c28
                };
                rgb(&ctx, bg, 1.0);
                fill_rounded_top(&ctx, h, PAD, cy, card_w, card.h, 6.0);
                if is_marked_cut {
                    rgb_stroke(&ctx, 0xe05668, 1.0);
                    stroke_rect_top(
                        &ctx,
                        h,
                        PAD + 0.5,
                        cy + 0.5,
                        card_w - 1.0,
                        card.h - 1.0,
                        1.5,
                    );
                } else if is_editing {
                    rgb_stroke(&ctx, 0x56e0d8, 1.0);
                    stroke_rect_top(
                        &ctx,
                        h,
                        PAD + 0.5,
                        cy + 0.5,
                        card_w - 1.0,
                        card.h - 1.0,
                        1.5,
                    );
                } else if is_active {
                    rgb_stroke(&ctx, 0xffc55b, 1.0);
                    stroke_rect_top(
                        &ctx,
                        h,
                        PAD + 0.5,
                        cy + 0.5,
                        card_w - 1.0,
                        card.h - 1.0,
                        1.2,
                    );
                } else {
                    rgb_stroke(&ctx, 0x252f40, 1.0);
                    stroke_rect_top(
                        &ctx,
                        h,
                        PAD + 0.5,
                        cy + 0.5,
                        card_w - 1.0,
                        card.h - 1.0,
                        1.0,
                    );
                }

                let t0 = format_timestamp(frame_to_ms(card.range.0, project.rate));
                let t1 = format_timestamp(frame_to_ms(
                    card.range.0.saturating_add(card.range.1),
                    project.rate,
                ));
                let ts_label = if card.cue_index.is_none() {
                    format!("New  {t0} - {t1}")
                } else {
                    format!("{t0} - {t1}")
                };
                let mut ts_line = make_ct_line(&ts_label, &small_font);
                let show_actions =
                    !cut_ui.preview_active && card.cue_index.is_some() && (is_active || is_editing);
                if (show_actions || is_marked_cut)
                    && ts_line.get_typographic_bounds().width
                        > f64::from((card.cut_rect[0] - (PAD + CARD_PAD_X + 6.0)).max(60.0))
                {
                    let short0 = t0.strip_prefix("00:").unwrap_or(&t0);
                    let short1 = t1.strip_prefix("00:").unwrap_or(&t1);
                    let compact_ts = if card.cue_index.is_none() {
                        format!("New {short0}-{short1}")
                    } else {
                        format!("{short0} - {short1}")
                    };
                    ts_line = make_ct_line(&compact_ts, &small_font);
                }
                draw_line_top(
                    &ctx,
                    h,
                    PAD + CARD_PAD_X,
                    cy + 16.0,
                    &ts_line,
                    if is_marked_cut {
                        0xff7b8b
                    } else if is_editing {
                        0x56e0d8
                    } else if is_active {
                        0xffc55b
                    } else {
                        0x8fa0b8
                    },
                );

                if is_marked_cut {
                    let dr = [
                        card.cut_rect[0] + 24.0,
                        card.del_rect[1] - scroll,
                        card.del_rect[2] + 12.0,
                        card.del_rect[3],
                    ];
                    rgb(&ctx, 0x276456, 1.0);
                    fill_rounded_top(&ctx, h, dr[0], dr[1], dr[2], dr[3], 3.0);
                    draw_centered_text(
                        &ctx,
                        h,
                        dr[0] + dr[2] * 0.5,
                        dr[1] + dr[3] * 0.5,
                        "Apply",
                        &small_font,
                        0xffffff,
                    );
                } else if show_actions {
                    let cr = [
                        card.cut_rect[0],
                        card.cut_rect[1] - scroll,
                        card.cut_rect[2],
                        card.cut_rect[3],
                    ];
                    rgb(&ctx, 0x3d3522, 1.0);
                    fill_rounded_top(&ctx, h, cr[0], cr[1], cr[2], cr[3], 3.0);
                    draw_centered_text(
                        &ctx,
                        h,
                        cr[0] + cr[2] * 0.5,
                        cr[1] + cr[3] * 0.5,
                        "Cut",
                        &small_font,
                        0xffd480,
                    );

                    let dr = [
                        card.del_rect[0],
                        card.del_rect[1] - scroll,
                        card.del_rect[2],
                        card.del_rect[3],
                    ];
                    rgb(&ctx, 0x4b242c, 1.0);
                    fill_rounded_top(&ctx, h, dr[0], dr[1], dr[2], dr[3], 3.0);
                    draw_centered_text(
                        &ctx,
                        h,
                        dr[0] + dr[2] * 0.5,
                        dr[1] + dr[3] * 0.5,
                        "Del",
                        &small_font,
                        0xffc2cb,
                    );
                }

                let mut caret_drawn = false;
                let text_top = cy + CARD_HEADER_H + 5.0;
                for (li, line_info) in card.lines.iter().enumerate() {
                    let baseline = text_top + li as f32 * LINE_H + body_font.ascent() as f32;
                    if is_editing && line_info.text.is_empty() && card.lines.len() == 1 {
                        let placeholder = make_ct_line("Type caption, Enter to apply", &small_font);
                        draw_line_top(&ctx, h, PAD + CARD_PAD_X, baseline, &placeholder, 0x6f7c91);
                    }
                    let ct_line = make_ct_line(&line_info.text, &body_font);
                    draw_line_top(&ctx, h, PAD + CARD_PAD_X, baseline, &ct_line, 0xf2f5fa);
                    if is_editing
                        && !caret_drawn
                        && let Some(caret_byte) = edit_caret
                        && caret_byte >= line_info.start_byte
                        && (caret_byte <= line_info.end_byte || li + 1 == card.lines.len())
                    {
                        let rel = caret_byte
                            .saturating_sub(line_info.start_byte)
                            .min(line_info.text.len());
                        // Snap to a valid char boundary inside the displayed trimmed slice.
                        let mut safe_rel = rel;
                        while safe_rel > 0 && !line_info.text.is_char_boundary(safe_rel) {
                            safe_rel -= 1;
                        }
                        let utf16_idx = line_info.text[..safe_rel].encode_utf16().count() as isize;
                        let ox = ct_line.get_string_offset_for_string_index(utf16_idx) as f32;
                        rgb(&ctx, 0x56e0d8, 1.0);
                        fill_rect_top(
                            &ctx,
                            h,
                            PAD + CARD_PAD_X + ox,
                            text_top + li as f32 * LINE_H + 1.0,
                            1.8,
                            LINE_H - 2.0,
                        );
                        caret_drawn = true;
                    }
                }
            }
            // Subtle scrollbar indicator when cue list overflows.
            let view_h = (height - HEADER_H).max(1.0);
            if content_h > view_h {
                let max_sc = (content_h - view_h).max(1.0);
                let thumb_h = (view_h * (view_h / content_h)).max(24.0);
                let thumb_y = HEADER_H + (scroll / max_sc).clamp(0.0, 1.0) * (view_h - thumb_h);
                rgb(&ctx, 0x4b5b73, 0.85);
                fill_rounded_top(&ctx, h, width - 5.0, thumb_y, 3.0, thumb_h, 1.5);
            }
        }
        ctx.restore();

        // Header chrome drawn last so scrolling cards pass cleanly underneath.
        rgb(&ctx, 0x151b27, 1.0);
        fill_rect_top(&ctx, h, 1.0, 0.0, width - 1.0, HEADER_H);
        rgb(&ctx, 0x263042, 1.0);
        fill_rect_top(&ctx, h, 0.0, HEADER_H - 1.0, width, 1.0);

        let title = format!("Captions ({})", project.captions.len());
        let title_line = make_ct_line(&title, &title_font);
        draw_line_top(&ctx, h, PAD, 21.0, &title_line, 0xffffff);

        let (close, add, burn, export) = header_rects(width);
        rgb(&ctx, 0x252e3f, 1.0);
        fill_rounded_top(&ctx, h, close[0], close[1], close[2], close[3], 4.0);
        draw_centered_text(
            &ctx,
            h,
            close[0] + close[2] * 0.5,
            close[1] + close[3] * 0.5,
            "x",
            &btn_font,
            0xd2dae6,
        );

        rgb(&ctx, 0x2b3b55, 1.0);
        fill_rounded_top(&ctx, h, add[0], add[1], add[2], add[3], 4.0);
        draw_centered_text(
            &ctx,
            h,
            add[0] + add[2] * 0.5,
            add[1] + add[3] * 0.5,
            "+ Add",
            &btn_font,
            0xffffff,
        );

        let burn_bg = if project.hide_captions {
            0x1d2432
        } else {
            0x276456
        };
        let burn_label = if project.hide_captions {
            "Burn: Off"
        } else {
            "Burn: On"
        };
        rgb(&ctx, burn_bg, 1.0);
        fill_rounded_top(&ctx, h, burn[0], burn[1], burn[2], burn[3], 4.0);
        draw_centered_text(
            &ctx,
            h,
            burn[0] + burn[2] * 0.5,
            burn[1] + burn[3] * 0.5,
            burn_label,
            &btn_font,
            if project.hide_captions {
                0x95a3b8
            } else {
                0xffffff
            },
        );

        let exp_enabled = !project.captions.is_empty();
        rgb(&ctx, if exp_enabled { 0x293241 } else { 0x1b222d }, 1.0);
        fill_rounded_top(&ctx, h, export[0], export[1], export[2], export[3], 4.0);
        draw_centered_text(
            &ctx,
            h,
            export[0] + export[2] * 0.5,
            export[1] + export[3] * 0.5,
            "Save SRT",
            &btn_font,
            if exp_enabled { 0xffffff } else { 0x6f7c91 },
        );

        let WhisperRowRects {
            auto,
            lang,
            model,
            progress,
            cancel,
        } = whisper_row_rects(width);
        if let Some((stage, pct)) = whisper.active_progress {
            rgb(&ctx, 0x1b2636, 1.0);
            fill_rounded_top(
                &ctx,
                h,
                progress[0],
                progress[1],
                progress[2],
                progress[3],
                4.0,
            );
            let fill_ratio = (pct.clamp(4, 100) as f32) / 100.0;
            rgb(&ctx, 0x2d6a78, 1.0);
            fill_rounded_top(
                &ctx,
                h,
                progress[0],
                progress[1],
                progress[2] * fill_ratio,
                progress[3],
                4.0,
            );
            let label = match rust_video_engine::whisper::ProgressStage::from_u8(stage) {
                rust_video_engine::whisper::ProgressStage::PreparingAudio => "Audio...".into(),
                rust_video_engine::whisper::ProgressStage::DownloadingModel => {
                    format!("Model {pct}%")
                }
                rust_video_engine::whisper::ProgressStage::Transcribing => {
                    format!("Whisper {pct}%")
                }
            };
            draw_centered_text(
                &ctx,
                h,
                progress[0] + progress[2] * 0.5,
                progress[1] + progress[3] * 0.5,
                &label,
                &small_font,
                0xffffff,
            );

            rgb(&ctx, 0x5a2630, 1.0);
            fill_rounded_top(&ctx, h, cancel[0], cancel[1], cancel[2], cancel[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                cancel[0] + cancel[2] * 0.5,
                cancel[1] + cancel[3] * 0.5,
                "Cancel",
                &small_font,
                0xffccd5,
            );
        } else {
            rgb(&ctx, 0x244866, 1.0);
            fill_rounded_top(&ctx, h, auto[0], auto[1], auto[2], auto[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                auto[0] + auto[2] * 0.5,
                auto[1] + auto[3] * 0.5,
                "Auto Captions",
                &btn_font,
                0xffffff,
            );

            rgb(&ctx, 0x222c3c, 1.0);
            fill_rounded_top(&ctx, h, lang[0], lang[1], lang[2], lang[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                lang[0] + lang[2] * 0.5,
                lang[1] + lang[3] * 0.5,
                whisper.lang.pill_label(),
                &small_font,
                0x9fe8e2,
            );

            rgb(&ctx, 0x222c3c, 1.0);
            fill_rounded_top(&ctx, h, model[0], model[1], model[2], model[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                model[0] + model[2] * 0.5,
                model[1] + model[3] * 0.5,
                whisper.model.pill_label(),
                &small_font,
                0xffd480,
            );
        }

        let CutRowRects {
            silence,
            preset,
            apply,
            mode,
            cancel: cut_cancel,
        } = cut_row_rects(width);
        if cut_ui.preview_active {
            let apply_label = if width < 265.0 {
                "Apply Cut".to_owned()
            } else {
                format!(
                    "Apply (-{:.1}s)",
                    f64::from(cut_ui.removed_tenths_sec) / 10.0
                )
            };
            rgb(&ctx, 0x276456, 1.0);
            fill_rounded_top(&ctx, h, apply[0], apply[1], apply[2], apply[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                apply[0] + apply[2] * 0.5,
                apply[1] + apply[3] * 0.5,
                &apply_label,
                &small_font,
                0xffffff,
            );

            let (mode_bg, mode_fg, mode_label) = if cut_ui.preview_cut_mode {
                (0x244866, 0x9fe8e2, "B: Cut")
            } else {
                (0x354660, 0xffd480, "A: Orig")
            };
            rgb(&ctx, mode_bg, 1.0);
            fill_rounded_top(&ctx, h, mode[0], mode[1], mode[2], mode[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                mode[0] + mode[2] * 0.5,
                mode[1] + mode[3] * 0.5,
                mode_label,
                &small_font,
                mode_fg,
            );

            rgb(&ctx, 0x5a2630, 1.0);
            fill_rounded_top(
                &ctx,
                h,
                cut_cancel[0],
                cut_cancel[1],
                cut_cancel[2],
                cut_cancel[3],
                4.0,
            );
            draw_centered_text(
                &ctx,
                h,
                cut_cancel[0] + cut_cancel[2] * 0.5,
                cut_cancel[1] + cut_cancel[3] * 0.5,
                "Cancel",
                &small_font,
                0xffccd5,
            );
        } else {
            rgb(&ctx, 0x2a3b52, 1.0);
            fill_rounded_top(&ctx, h, silence[0], silence[1], silence[2], silence[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                silence[0] + silence[2] * 0.5,
                silence[1] + silence[3] * 0.5,
                "Cut Silence",
                &btn_font,
                0xffffff,
            );

            rgb(&ctx, 0x222c3c, 1.0);
            fill_rounded_top(&ctx, h, preset[0], preset[1], preset[2], preset[3], 4.0);
            draw_centered_text(
                &ctx,
                h,
                preset[0] + preset[2] * 0.5,
                preset[1] + preset[3] * 0.5,
                cut_ui.silence_preset.pill_label(),
                &small_font,
                0xffd480,
            );
        }

        ctx.set_line_join(CGLineJoin::CGLineJoinMiter);
        ctx.data().to_vec()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_edit_handles_unicode_ime_and_filters_mac_pua() {
        let mut ed = CaptionEdit::new_cue(0, 60);
        // Filter macOS arrow/function key PUA codepoints and control characters.
        assert_eq!(sanitize_input("a\u{F700}\u{0007}b\r\nc", true), "ab\nc");
        assert_eq!(sanitize_input("a\nb", false), "ab");

        assert_eq!(
            ed.apply_key(KeyCode::KeyX, Some("New "), ModifiersState::empty()),
            EditOutcome::Continue
        );
        assert!(ed.handle_ime(Ime::Preedit("test".into(), Some((4, 4)))));
        assert_eq!(ed.display_text(), ("New test".into(), 8));
        assert!(ed.handle_ime(Ime::Commit("test ắ end".into())));
        assert_eq!(ed.draft, "New test ắ end");

        assert_eq!(
            ed.apply_key(KeyCode::ArrowLeft, None, ModifiersState::empty()),
            EditOutcome::Continue
        );
        assert_eq!(
            ed.apply_key(KeyCode::Backspace, None, ModifiersState::empty()),
            EditOutcome::Continue
        );
        assert_eq!(ed.draft, "New test ắ ed");
        assert_eq!(
            ed.apply_key(KeyCode::Enter, None, ModifiersState::SHIFT),
            EditOutcome::Continue
        );
        assert!(ed.draft.contains('\n'));
        assert_eq!(
            ed.apply_key(KeyCode::Enter, None, ModifiersState::empty()),
            EditOutcome::Commit
        );
        assert_eq!(
            ed.apply_key(KeyCode::Escape, None, ModifiersState::empty()),
            EditOutcome::Cancel
        );
    }

    #[test]
    fn sidebar_hit_test_and_rasterize_work_at_both_window_sizes() {
        let mut p: Project = serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[[{"path":"a.mp4","at":0,"source":0,"length":120,
                "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]],
            "captions":[
                {"at":0,"length":60,"text":"Hello! Test glyphs ắ ệ ư."},
                {"at":60,"length":60,"text":"Glyphs 日 字 한 🐝"}
            ]
        }"#,
        )
        .unwrap();
        let idle = WhisperUiState::default();
        let active = WhisperUiState {
            lang: WhisperLang::Vi,
            model: ModelPreset::Small,
            active_progress: Some((2, 42)),
        };
        let cut_idle = CutUiState::default();
        let cut_active = CutUiState {
            silence_preset: super::super::cut_preview::SilencePreset::Normal05,
            preview_active: true,
            preview_cut_mode: false,
            preview_cue_index: Some(0),
            removed_tenths_sec: 20,
        };
        for [win_w, win_h] in [[800.0_f32, 620.0_f32], [1000.0, 820.0]] {
            let sw = sidebar_width(win_w);
            let sh = win_h - super::super::panel::height(1);
            let (close, add, burn, export) = header_rects(sw);
            let WhisperRowRects {
                auto,
                lang,
                model,
                cancel,
                ..
            } = whisper_row_rects(sw);
            let CutRowRects {
                silence,
                preset,
                apply,
                mode,
                cancel: cut_cancel,
            } = cut_row_rects(sw);
            assert_eq!(
                hit_test(
                    [close[0] + 4.0, close[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::Close
            );
            assert_eq!(
                hit_test(
                    [add[0] + 4.0, add[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::Add
            );
            assert_eq!(
                hit_test(
                    [burn[0] + 4.0, burn[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::ToggleBurn
            );
            assert_eq!(
                hit_test(
                    [export[0] + 4.0, export[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::ExportSrt
            );
            assert_eq!(
                hit_test(
                    [auto[0] + 4.0, auto[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::AutoTranscribe
            );
            assert_eq!(
                hit_test(
                    [lang[0] + 4.0, lang[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::CycleLanguage
            );
            assert_eq!(
                hit_test(
                    [model[0] + 4.0, model[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::CycleModel
            );
            assert_eq!(
                hit_test(
                    [cancel[0] + 4.0, cancel[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    active,
                    cut_idle
                ),
                SidebarHit::CancelTranscribe
            );
            assert_eq!(
                hit_test(
                    [silence[0] + 4.0, silence[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::PreviewSilence
            );
            assert_eq!(
                hit_test(
                    [preset[0] + 4.0, preset[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::CycleSilence
            );
            assert_eq!(
                hit_test(
                    [apply[0] + 4.0, apply[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_active
                ),
                SidebarHit::ApplyCutPreview
            );
            assert_eq!(
                hit_test(
                    [mode[0] + 4.0, mode[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_active
                ),
                SidebarHit::ToggleCutMode
            );
            assert_eq!(
                hit_test(
                    [cut_cancel[0] + 4.0, cut_cancel[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_active
                ),
                SidebarHit::CancelCutPreview
            );
            // Active card exposes Cut beside Del when idle, and Apply during A: Orig preview.
            let body_font = new_ui_font_for_language(kCTFontSystemFontType, BODY_FONT_SIZE, None);
            let (cards, _) = layout_cards(&p, None, sw, &body_font);
            assert_eq!(
                hit_test(
                    [cards[0].cut_rect[0] + 4.0, cards[0].cut_rect[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::CutCue(0)
            );
            assert_eq!(
                hit_test(
                    [cards[0].del_rect[0] + 4.0, cards[0].del_rect[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::DeleteCue(0)
            );
            assert_eq!(
                hit_test(
                    [cards[0].del_rect[0] + 4.0, cards[0].del_rect[1] + 4.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_active
                ),
                SidebarHit::ApplyCutPreview
            );
            assert_eq!(
                hit_test(
                    [sw * 0.5, HEADER_H + 30.0],
                    [sw, sh],
                    0.0,
                    10,
                    &p,
                    None,
                    idle,
                    cut_idle
                ),
                SidebarHit::Cue(0)
            );
            // The target must survive a pending delete or insert above it.
            let mut edited = p.clone();
            let mut pending = CaptionEdit::existing(0, &edited.captions[0]);
            pending.draft.clear();
            let hit = hit_test(
                [sw * 0.5, HEADER_H + 100.0],
                [sw, sh],
                0.0,
                0,
                &edited,
                Some(&pending),
                idle,
                cut_idle,
            );
            let SidebarHit::Cue(at) = hit else {
                panic!("Expected the second cue")
            };
            assert_eq!(at, 60);
            edited.remove_caption_index(0).unwrap();
            assert_eq!(edited.active_caption(at), Some((0, &p.captions[1])));
            edited.add_caption(0, 20, "Inserted").unwrap();
            assert_eq!(edited.active_caption(at), Some((1, &p.captions[1])));
            let ed = CaptionEdit::existing(0, &p.captions[0]);
            let rgba = rasterize_sidebar(
                [sw, sh],
                [sw as u32, sh as u32],
                1.0,
                0.0,
                Some(0),
                &p,
                Some(&ed),
                idle,
                cut_idle,
            );
            assert_eq!(rgba.len(), sw as usize * sh as usize * 4);
            assert!(
                rgba.chunks_exact(4)
                    .any(|px| px[0] > 200 && px[1] > 200 && px[2] > 200)
            );
            let rgba_active = rasterize_sidebar(
                [sw, sh],
                [sw as u32, sh as u32],
                1.0,
                0.0,
                Some(0),
                &p,
                None,
                active,
                cut_active,
            );
            assert_eq!(rgba_active.len(), sw as usize * sh as usize * 4);
            p.hide_captions = true;
            p.hide_captions = false;
        }
    }
}
