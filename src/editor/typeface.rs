//! Rasterize the timeline's English UI alphabet once per display scale.
//! All labels share one grayscale coverage texture, including the frame counter.
use core_graphics::{
    color_space::CGColorSpace,
    context::CGContext,
    geometry::{CGPoint, CGSize},
};
use core_text::{
    font::{kCTFontEmphasizedSystemFontType, kCTFontSystemFontType, new_ui_font_for_language},
    font_descriptor::kCTFontOrientationHorizontal,
};
use wgpu::{util::DeviceExt, *};

#[derive(Clone, Copy)]
pub enum Style {
    Button,
    Body,
    Hint,
}

pub const CELL: usize = 24;
pub const PADDING: usize = 4;
const COLUMNS: usize = 16;
const COUNT: usize = 96;
const FACES: [(u32, f64); 3] = [
    (kCTFontEmphasizedSystemFontType, 14.),
    (kCTFontSystemFontType, 14.),
    (kCTFontSystemFontType, 13.),
];

pub struct Typeface {
    pub group: BindGroup,
    pub scale: f32,
    advances: [[f32; COUNT]; FACES.len()],
}

fn index(ch: char) -> usize {
    match ch {
        ' '..='~' => ch as usize - 32,
        '…' => COUNT - 1,
        _ => '?' as usize - 32,
    }
}

fn rasterize(scale: usize) -> (CGContext, [[f32; COUNT]; FACES.len()]) {
    let cell = CELL * scale;
    let width = COLUMNS * cell;
    let height = FACES.len() * COUNT / COLUMNS * cell;
    let ctx = CGContext::create_bitmap_context(
        None,
        width,
        height,
        8,
        width,
        &CGColorSpace::create_device_gray(),
        0,
    );
    ctx.set_gray_fill_color(1., 1.);
    ctx.set_should_antialias(true);
    ctx.set_should_smooth_fonts(false);
    let chars: [u16; COUNT] = std::array::from_fn(|i| {
        if i == COUNT - 1 {
            0x2026
        } else {
            32 + i as u16
        }
    });
    let mut advances = [[0.; COUNT]; FACES.len()];
    for (row, (weight, size)) in FACES.into_iter().enumerate() {
        let font = new_ui_font_for_language(weight, size * scale as f64, None);
        let mut glyphs = [0; COUNT];
        let mut sizes = [CGSize::new(0., 0.); COUNT];
        // SAFETY: all three arrays have COUNT elements. Every character is
        // represented by exactly one UTF-16 code unit, including the ellipsis.
        unsafe {
            font.get_glyphs_for_characters(chars.as_ptr(), glyphs.as_mut_ptr(), COUNT as _);
            font.get_advances_for_glyphs(
                kCTFontOrientationHorizontal,
                glyphs.as_ptr(),
                sizes.as_mut_ptr(),
                COUNT as _,
            );
        }
        let baseline = ((cell as f64 + font.ascent() - font.descent()) / 2.).round();
        // Reserve equal width for digits so frame numbers never shift the counter.
        let digits = index('0')..=index('9');
        let digit_width = sizes[digits.clone()]
            .iter()
            .map(|s| s.width)
            .fold(0., f64::max);
        let mut points = Vec::with_capacity(COUNT);
        for (i, size) in sizes.into_iter().enumerate() {
            let slot = row * COUNT + i;
            let width = if digits.contains(&i) {
                digit_width
            } else {
                size.width
            };
            let left = (slot % COLUMNS * cell + PADDING * scale) as f64
                + ((width - size.width) / 2.).round();
            let top = (height - slot / COLUMNS * cell) as f64;
            points.push(CGPoint::new(left, top - baseline));
            advances[row][i] = width as f32 / scale as f32;
        }
        font.draw_glyphs(&glyphs, &points, ctx.clone());
    }
    (ctx, advances)
}

impl Typeface {
    pub fn new(gpu: &crate::gpu::Gpu, pipeline: &RenderPipeline, scale: f64) -> Self {
        let scale = scale.round().clamp(1., 3.) as usize;
        let (mut ctx, advances) = rasterize(scale);
        let texture = gpu.device.create_texture_with_data(
            &gpu.upload.queue,
            &TextureDescriptor {
                label: Some("Timeline system font"),
                size: Extent3d {
                    width: ctx.width() as u32,
                    height: ctx.height() as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::R8Unorm,
                usage: TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            util::TextureDataOrder::LayerMajor,
            ctx.data(),
        );
        let group = gpu.device.create_bind_group(&BindGroupDescriptor {
            label: Some("Timeline glyphs"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&texture.create_view(&Default::default())),
            }],
        });
        Self {
            group,
            scale: scale as f32,
            advances,
        }
    }

    pub fn advance(&self, style: Style, ch: char) -> f32 {
        self.advances[style as usize][index(ch)]
    }

    pub fn width(&self, style: Style, text: &str) -> f32 {
        text.chars().map(|ch| self.advance(style, ch)).sum()
    }

    pub fn glyph(&self, style: Style, ch: char) -> [f32; 4] {
        let slot = style as usize * COUNT + index(ch);
        let cell = CELL as f32 * self.scale;
        [
            (slot % COLUMNS) as f32 * cell,
            (slot / COLUMNS) as f32 * cell,
            cell,
            cell,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_font_contains_antialiased_body_and_button_text() {
        for scale in [1, 2] {
            let (mut ctx, widths) = rasterize(scale);
            for face in widths {
                assert_eq!(face[index('1')], face[index('8')]);
                assert!(face[index('i')] < face[index('W')]);
                assert!(face.into_iter().all(|width| width > 0. && width < 20.));
            }
            let bytes = ctx.data();
            for layer in bytes.chunks_exact(bytes.len() / FACES.len()) {
                assert!(layer.iter().any(|&a| a > 0 && a < 255));
                assert!(layer.contains(&255));
            }
        }
    }
}
