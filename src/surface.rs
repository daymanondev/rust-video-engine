//! macOS-only zero-copy handoff from a decoded VideoToolbox surface to wgpu.
//! Only NV12 IOSurfaces (video-range `420v` or full-range `420f`) are accepted. No CPU base-address lock.
use crate::gpu::Gpu;
use anyhow::{Context, Result, ensure};
use foreign_types::{ForeignType, ForeignTypeRef};
use metal::{MTLPixelFormat, MTLTextureType, TextureRef};
use std::{ffi::c_void, sync::Arc};
use wgpu::{TextureFormat, TextureView, hal};

type Ptr = *mut c_void;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(value: Ptr) -> Ptr;
    fn CFRelease(value: Ptr);
}
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetPixelFormatType(image: Ptr) -> u32;
    fn CVPixelBufferGetPlaneCount(image: Ptr) -> usize;
    fn CVPixelBufferGetWidthOfPlane(image: Ptr, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(image: Ptr, plane: usize) -> usize;
    fn CVPixelBufferGetIOSurface(image: Ptr) -> Ptr;
    fn CVMetalTextureCacheCreate(
        allocator: Ptr,
        attributes: Ptr,
        device: Ptr,
        texture_attributes: Ptr,
        out: *mut Ptr,
    ) -> i32;
    fn CVMetalTextureCacheCreateTextureFromImage(
        allocator: Ptr,
        cache: Ptr,
        image: Ptr,
        attributes: Ptr,
        format: u64,
        width: usize,
        height: usize,
        plane: usize,
        out: *mut Ptr,
    ) -> i32;
    fn CVMetalTextureGetTexture(texture: Ptr) -> Ptr;
}

struct Owned(Ptr);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: each value is a non-null +1 Core Foundation reference.
        unsafe { CFRelease(self.0) }
    }
}

pub struct PixelBuffer(Owned);
// SAFETY: only immutable, fully decoded buffers are retained. Ownership moves
// to the renderer and FFmpeg cannot recycle a retained CVPixelBuffer.
unsafe impl Send for PixelBuffer {}
impl PixelBuffer {
    /// Caller must keep a valid CVPixelBuffer alive through this call.
    pub(crate) unsafe fn retain(raw: Ptr) -> Result<Self> {
        ensure!(!raw.is_null(), "Missing VideoToolbox buffer");
        unsafe {
            let fmt = CVPixelBufferGetPixelFormatType(raw);
            ensure!(
                (fmt == u32::from_be_bytes(*b"420v") || fmt == u32::from_be_bytes(*b"420f"))
                    && CVPixelBufferGetPlaneCount(raw) == 2
                    && !CVPixelBufferGetIOSurface(raw).is_null(),
                "Expected IOSurface-backed 8-bit NV12"
            );
            Ok(Self(Owned(CFRetain(raw))))
        }
    }
}

// Keep the decoded image and both Core Video wrappers alive until the
// last GPU submission that references this particular image completes.
pub(crate) struct NativeFrame {
    _planes: [Owned; 2],
    _image: PixelBuffer,
}

// SAFETY: the wrappers and decoded image are immutable after import. No
// pointer is exposed. The last Arc may release them on a completion thread.
unsafe impl Send for NativeFrame {}
unsafe impl Sync for NativeFrame {}

pub(crate) struct NativeInput {
    current: Option<Arc<NativeFrame>>,
    cache: Owned,
}

// SAFETY: the Core Video cache is device-bound, has no thread affinity
// and is only used through one owner. Binding requires exclusive access.
unsafe impl Send for NativeInput {}

impl NativeInput {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self> {
        let mut ptr = std::ptr::null_mut();
        // SAFETY: create the cache on the exact MTLDevice behind this wgpu device.
        unsafe {
            let hal = gpu
                .device
                .as_hal::<hal::api::Metal>()
                .context("Expected Metal")?;
            let device = hal.raw_device().lock();
            let nil = std::ptr::null_mut();
            let code = CVMetalTextureCacheCreate(nil, nil, device.as_ptr().cast(), nil, &mut ptr);
            ensure!(
                code == 0 && !ptr.is_null(),
                "Metal texture cache error {code}"
            );
        }
        Ok(Self {
            current: None,
            cache: Owned(ptr),
        })
    }

    fn plane(&self, gpu: &Gpu, image: &PixelBuffer, i: usize) -> Result<(Owned, TextureView)> {
        let [w, h] = gpu.coded_size().map(|n| n >> i);
        let (format, native) = if i == 0 {
            (TextureFormat::R8Unorm, MTLPixelFormat::R8Unorm)
        } else {
            (TextureFormat::Rg8Unorm, MTLPixelFormat::RG8Unorm)
        };
        let mut ptr = std::ptr::null_mut();
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        // SAFETY: retained NV12 has two initialized planes. The cache belongs
        // to this device. Verify the texture matches the HAL descriptor before
        // taking an independent Metal retain for wgpu.
        unsafe {
            let raw = image.0.0;
            ensure!(
                CVPixelBufferGetWidthOfPlane(raw, i) == w as usize
                    && CVPixelBufferGetHeightOfPlane(raw, i) == h as usize,
                "Unexpected plane size"
            );
            let nil = std::ptr::null_mut();
            let code = CVMetalTextureCacheCreateTextureFromImage(
                nil,
                self.cache.0,
                raw,
                nil,
                native as u64,
                w as usize,
                h as usize,
                i,
                &mut ptr,
            );
            ensure!(
                code == 0 && !ptr.is_null(),
                "Metal plane {i} import error {code}"
            );
            let owner = Owned(ptr);
            let tex = CVMetalTextureGetTexture(ptr);
            ensure!(!tex.is_null(), "Missing Metal texture");
            let m = TextureRef::from_ptr(tex.cast());
            ensure!(
                m.texture_type() == MTLTextureType::D2
                    && m.pixel_format() == native
                    && m.width() == u64::from(w)
                    && m.height() == u64::from(h)
                    && m.mipmap_level_count() == 1
                    && m.array_length() == 1
                    && m.sample_count() == 1,
                "Unexpected Metal texture"
            );
            let imported = hal::metal::Device::texture_from_raw(
                m.to_owned(),
                format,
                MTLTextureType::D2,
                1,
                1,
                size.into(),
            );
            let texture = gpu.device.create_texture_from_hal::<hal::api::Metal>(
                imported,
                &wgpu::TextureDescriptor {
                    label: Some("Core Video plane"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            );
            Ok((owner, texture.create_view(&Default::default())))
        }
    }

    pub(crate) fn bind(&mut self, gpu: &mut Gpu, buffer: PixelBuffer) -> Result<()> {
        let (a, y) = self.plane(gpu, &buffer, 0)?;
        let (b, uv) = self.plane(gpu, &buffer, 1)?;
        gpu.bind_nv12(y, uv);
        self.current = Some(Arc::new(NativeFrame {
            _planes: [a, b],
            _image: buffer,
        }));
        Ok(())
    }

    pub(crate) fn retain(&self) -> Result<Arc<NativeFrame>> {
        self.current.clone().context("Missing native frame")
    }
}

pub struct NativeRenderer {
    gpu: Gpu,
    input: NativeInput,
}

impl NativeRenderer {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        Ok(Self {
            gpu: gpu.native_input(),
            input: NativeInput::new(gpu)?,
        })
    }

    pub fn bind(&mut self, buffer: PixelBuffer) -> Result<()> {
        self.input.bind(&mut self.gpu, buffer)
    }

    pub fn draw(&self, target: &TextureView, size: [u32; 2], turn: u32) -> Result<()> {
        ensure!(self.input.current.is_some(), "No native frame");
        // Wait before the next bind can release resources to the decoder pool.
        self.gpu.draw(target, size, turn, true)
    }
}
