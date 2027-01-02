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

fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Fold Unicode filenames and error text into the ASCII UI atlas while keeping
/// full UTF-8 paths intact on disk.
pub fn ascii_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if (' '..='~').contains(&ch) || ch == '…' {
            out.push(ch);
            continue;
        }
        if is_combining_mark(ch) {
            continue;
        }
        match ch {
            '\t' | '\n' | '\r' => out.push(' '),
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ'
            | 'ẩ' | 'ẫ' | 'ậ' | 'ä' | 'å' | 'ā' | 'ą' => out.push('a'),
            'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ'
            | 'Ẩ' | 'Ẫ' | 'Ậ' | 'Ä' | 'Å' | 'Ā' | 'Ą' => out.push('A'),
            'đ' | 'ð' => out.push('d'),
            'Đ' | 'Ð' => out.push('D'),
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'ë' | 'ē' | 'ę'
            | 'ě' => out.push('e'),
            'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' | 'Ë' | 'Ē' | 'Ę'
            | 'Ě' => out.push('E'),
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'î' | 'ï' | 'ī' | 'į' => out.push('i'),
            'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' | 'Î' | 'Ï' | 'Ī' | 'Į' => out.push('I'),
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ'
            | 'ở' | 'ỡ' | 'ợ' | 'ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ'
            | 'Ở' | 'Ỡ' | 'Ợ' | 'Ö' | 'Ø' | 'Ō' | 'Ő' => out.push('O'),
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'û' | 'ü' | 'ū'
            | 'ů' | 'ű' | 'ų' => out.push('u'),
            'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' | 'Û' | 'Ü' | 'Ū'
            | 'Ů' | 'Ű' | 'Ų' => out.push('U'),
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'ÿ' => out.push('y'),
            'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'Ÿ' => out.push('Y'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'Ñ' | 'Ń' | 'Ň' => out.push('N'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'Ç' | 'Ć' | 'Č' => out.push('C'),
            'ś' | 'š' | 'ş' => out.push('s'),
            'Ś' | 'Š' | 'Ş' => out.push('S'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            'Ź' | 'Ż' | 'Ž' => out.push('Z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            'œ' => out.push_str("oe"),
            'Œ' => out.push_str("OE"),
            '–' | '—' => out.push('-'),
            '·' => out.push('|'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            _ => out.push('_'),
        }
    }
    out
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

    #[test]
    fn ascii_label_folds_vietnamese_nfc_and_macos_nfd_without_question_marks() {
        let nfc = "Bản dựng thử Đắk Lắk — lần 2.mp4";
        let folded_nfc = ascii_label(nfc);
        assert_eq!(folded_nfc, "Ban dung thu Dak Lak - lan 2.mp4");
        assert!(!folded_nfc.contains('?'));

        let nfd = "Ba\u{0309}n du\u{031B}\u{0323}ng thu\u{031B}\u{0309}.mp4";
        let folded_nfd = ascii_label(nfd);
        assert_eq!(folded_nfd, "Ban dung thu.mp4");
        assert!(!folded_nfd.contains('?'));

        let mixed = "clip · “test” ‘ok’ 日本";
        let folded_mixed = ascii_label(mixed);
        assert_eq!(folded_mixed, "clip | \"test\" 'ok' __");
        assert!(!folded_mixed.contains('?'));
    }
}
