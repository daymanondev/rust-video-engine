//! Full-Unicode burned-in caption rasterizer using CoreText + CoreGraphics and Metal blending.
use crate::gpu::Gpu;
use core_foundation::{
    attributed_string::CFMutableAttributedString,
    base::{CFRange, TCFType},
    boolean::CFBoolean,
    string::CFString,
};
use core_graphics::{
    base::kCGImageAlphaPremultipliedLast,
    color_space::CGColorSpace,
    context::{CGContext, CGLineJoin, CGTextDrawingMode},
};
use core_text::{
    font::{kCTFontEmphasizedSystemFontType, new_ui_font_for_language},
    line::CTLine,
    string_attributes::{kCTFontAttributeName, kCTForegroundColorFromContextAttributeName},
};
use std::{ffi::c_void, sync::Mutex};
use wgpu::{util::DeviceExt, *};

const MAX_LINES: usize = 6;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

pub fn with_autorelease_pool<T>(render: impl FnOnce() -> T) -> T {
    let _pool = AutoreleasePool::new();
    render()
}

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    pub(crate) fn new() -> Self {
        // SAFETY: paired push/pop on the same thread for CoreText/CoreGraphics objects.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: matches the push in `new` on the same thread.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

pub struct RasterizedCaption {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn make_ct_line(text: &str, font: &core_text::font::CTFont) -> CTLine {
    let mut attr = CFMutableAttributedString::new();
    let cf = CFString::new(text);
    attr.replace_str(&cf, CFRange::init(0, 0));
    // CoreFoundation uses UTF-16 code-unit lengths, never UTF-8 byte lengths.
    let range = CFRange::init(0, attr.char_len());
    // SAFETY: valid static CoreText attribute keys paired with matching CF types.
    unsafe {
        attr.set_attribute(range, kCTFontAttributeName, font);
        attr.set_attribute(
            range,
            kCTForegroundColorFromContextAttributeName,
            &CFBoolean::true_value(),
        );
    }
    CTLine::new_with_attributed_string(attr.as_concrete_TypeRef())
}

pub fn fill_rounded_rect(ctx: &CGContext, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let k = 0.5522847498 * r;
    ctx.begin_path();
    ctx.move_to_point(x + r, y);
    ctx.add_line_to_point(x + w - r, y);
    ctx.add_curve_to_point(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    ctx.add_line_to_point(x + w, y + h - r);
    ctx.add_curve_to_point(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    ctx.add_line_to_point(x + r, y + h);
    ctx.add_curve_to_point(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    ctx.add_line_to_point(x, y + r);
    ctx.add_curve_to_point(x, y + r - k, x + r - k, y, x + r, y);
    ctx.close_path();
    ctx.fill_path();
}

fn wrap_text(text: &str, font: &core_text::font::CTFont, max_width: f64) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        if lines.len() >= MAX_LINES {
            break;
        }
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        let full_w = make_ct_line(para, font).get_typographic_bounds().width;
        if full_w <= max_width {
            lines.push(para.to_owned());
            continue;
        }
        let mut current = String::new();
        for word in para.split_whitespace() {
            if lines.len() >= MAX_LINES {
                break;
            }
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if make_ct_line(&candidate, font)
                .get_typographic_bounds()
                .width
                <= max_width
            {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                if lines.len() >= MAX_LINES {
                    break;
                }
            }
            if make_ct_line(word, font).get_typographic_bounds().width <= max_width {
                current = word.to_owned();
                continue;
            }
            // Split overlong unspaced tokens (such as CJK sentences) on char boundaries.
            let mut chunk = String::new();
            for ch in word.chars() {
                if lines.len() >= MAX_LINES {
                    break;
                }
                chunk.push(ch);
                let w = make_ct_line(&chunk, font).get_typographic_bounds().width;
                if w > max_width && chunk.chars().count() > 1 {
                    chunk.pop();
                    lines.push(std::mem::take(&mut chunk));
                    chunk.push(ch);
                }
            }
            current = chunk;
        }
        if !current.is_empty() && lines.len() < MAX_LINES {
            lines.push(current);
        }
    }
    lines
}

/// Rasterize a UTF-8 caption cue into a premultiplied RGBA bitmap sized for a `[dw, dh]` canvas.
pub fn rasterize_caption(text: &str, [dw, dh]: [u32; 2]) -> Option<RasterizedCaption> {
    let trimmed = text.trim();
    if trimmed.is_empty() || dw < 16 || dh < 16 {
        return None;
    }
    let _pool = AutoreleasePool::new();
    let font_size = (f64::from(dw.min(dh)) * 0.042).clamp(13.0, 160.0);
    let max_text_w = (f64::from(dw) * 0.84).max(font_size * 3.0);
    let font = new_ui_font_for_language(kCTFontEmphasizedSystemFontType, font_size, None);
    let wrapped = wrap_text(trimmed, &font, max_text_w);
    if wrapped.is_empty() {
        return None;
    }
    let stroke_w = (font_size * 0.09).max(1.5);
    let pad_x = (font_size * 0.50).round();
    let pad_y = (font_size * 0.30).round();
    let line_gap = (font_size * 0.18).round();

    let mut lines = Vec::with_capacity(wrapped.len());
    let mut max_line_w = 0.0_f64;
    let mut ascent = font.ascent();
    let mut descent = font.descent();
    for line_text in &wrapped {
        let line = make_ct_line(line_text, &font);
        let bounds = line.get_typographic_bounds();
        max_line_w = max_line_w.max(bounds.width);
        ascent = ascent.max(bounds.ascent);
        descent = descent.max(bounds.descent);
        lines.push((line, bounds.width));
    }

    let line_h = (ascent + descent).ceil();
    let content_h = line_h * lines.len() as f64 + line_gap * lines.len().saturating_sub(1) as f64;
    let box_w = ((max_line_w + pad_x * 2.0 + stroke_w * 2.0).ceil() as u32).clamp(1, dw);
    let box_h = ((content_h + pad_y * 2.0 + stroke_w).ceil() as u32).clamp(1, dh);
    let stride = box_w as usize * 4;
    let mut ctx = CGContext::create_bitmap_context(
        None,
        box_w as usize,
        box_h as usize,
        8,
        stride,
        &CGColorSpace::create_device_rgb(),
        kCGImageAlphaPremultipliedLast,
    );
    ctx.set_should_antialias(true);
    ctx.set_allows_antialiasing(true);
    ctx.set_should_smooth_fonts(false);

    // Translucent dark rounded pill for legibility over bright or busy video frames.
    ctx.set_rgb_fill_color(0.04, 0.055, 0.086, 0.74);
    fill_rounded_rect(
        &ctx,
        0.0,
        0.0,
        f64::from(box_w),
        f64::from(box_h),
        (font_size * 0.32).round(),
    );

    ctx.set_line_join(CGLineJoin::CGLineJoinRound);
    ctx.set_line_width(stroke_w);
    let mut cg_y = f64::from(box_h) - pad_y - stroke_w * 0.5 - ascent;
    for (line, width) in &lines {
        let line_x = (f64::from(box_w) - *width) * 0.5;
        // CoreText advances the text pen after drawing; reset position for both stroke and fill.
        ctx.set_text_position(line_x, cg_y);
        ctx.set_text_drawing_mode(CGTextDrawingMode::CGTextStroke);
        ctx.set_rgb_stroke_color(0.0, 0.0, 0.0, 0.90);
        line.draw(&ctx);

        ctx.set_text_position(line_x, cg_y);
        ctx.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
        ctx.set_rgb_fill_color(1.0, 1.0, 1.0, 1.0);
        line.draw(&ctx);

        cg_y -= line_h + line_gap;
    }

    let rgba = ctx.data().to_vec();
    Some(RasterizedCaption {
        width: box_w,
        height: box_h,
        rgba,
    })
}

struct CachedCaption {
    text: String,
    canvas: [u32; 2],
    size: [u32; 2],
    group: BindGroup,
}

pub(crate) struct CaptionOverlay {
    pipeline: RenderPipeline,
    sampler: Sampler,
    cached: Mutex<Option<CachedCaption>>,
}

impl CaptionOverlay {
    pub(crate) fn new(gpu: &Gpu) -> Self {
        let shader = gpu
            .device
            .create_shader_module(include_wgsl!("caption.wgsl"));
        let pipeline = gpu
            .device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("Burned-in caption overlay"),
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
            cached: Mutex::new(None),
        }
    }

    pub(crate) fn draw(
        &self,
        gpu: &Gpu,
        pass: &mut RenderPass<'_>,
        text: &str,
        canvas_rect: [f32; 4],
    ) {
        let [cx, cy, cw, ch] = canvas_rect;
        let canvas = [cw.round().max(1.0) as u32, ch.round().max(1.0) as u32];
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let needs_rebuild = guard
            .as_ref()
            .is_none_or(|c| c.text != text || c.canvas != canvas);
        if needs_rebuild {
            *guard = rasterize_caption(text, canvas).map(|img| {
                let tex = gpu.device.create_texture_with_data(
                    &gpu.upload.queue,
                    &TextureDescriptor {
                        label: Some("Caption bitmap"),
                        size: Extent3d {
                            width: img.width,
                            height: img.height,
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
                    &img.rgba,
                );
                let view = tex.create_view(&Default::default());
                let group = gpu.device.create_bind_group(&BindGroupDescriptor {
                    label: Some("Caption texture group"),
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
                CachedCaption {
                    text: text.to_owned(),
                    canvas,
                    size: [img.width, img.height],
                    group,
                }
            });
        }
        let Some(cached) = guard.as_ref() else {
            return;
        };
        let bw = (cached.size[0] as f32).min(cw);
        let bh = (cached.size[1] as f32).min(ch);
        let margin = (ch * 0.065).round();
        let x = cx + (cw - bw) * 0.5;
        let y = (cy + ch - margin - bh).max(cy);
        pass.set_viewport(x, y, bw, bh, 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &cached.group, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coretext_rasterizes_vietnamese_nfc_nfd_and_cjk_with_premultiplied_alpha() {
        let samples = [
            "Hello! Test glyphs ắ ệ ư.",
            "Combining marks a\u{0309} u\u{031B}\u{0323} u\u{031B}\u{0309} Đ ắ",
            "Glyphs 日 あ 字 한",
            "Line one\nLine two wraps gracefully over a portrait canvas frame",
        ];
        for text in samples {
            let img = rasterize_caption(text, [640, 960]).expect("expected rasterized caption");
            assert!(img.width > 40 && img.width <= 640);
            assert!(img.height > 20 && img.height <= 960);
            let mut opaque_white = 0usize;
            let mut translucent_bg = 0usize;
            for px in img.rgba.chunks_exact(4) {
                let [r, g, b, a] = [px[0], px[1], px[2], px[3]];
                assert!(
                    r <= a && g <= a && b <= a,
                    "pixel not premultiplied: {px:?}"
                );
                if a == 255 && r > 220 && g > 220 && b > 220 {
                    opaque_white += 1;
                } else if a > 100 && a < 230 {
                    translucent_bg += 1;
                }
            }
            assert!(opaque_white > 100, "missing glyph fill for {text:?}");
            assert!(translucent_bg > 200, "missing pill background for {text:?}");
        }
        assert!(rasterize_caption("   \n  ", [640, 360]).is_none());
        assert!(rasterize_caption("Hi", [8, 8]).is_none());
    }
}
