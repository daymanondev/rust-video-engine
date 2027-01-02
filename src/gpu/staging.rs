//! One reusable, aligned YUV upload per timeline lane.
use super::{Frame, Upload};
use std::sync::mpsc::Sender;
use wgpu::*;

fn pitch(width: u32) -> u32 {
    width.next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT)
}

pub(crate) struct Staging(Buffer);

impl Staging {
    pub fn new(device: &Device, upload: &Upload, lanes: usize) -> Option<Self> {
        let size: u64 = upload
            .planes
            .iter()
            .map(|p| u64::from(pitch(p.width())) * u64::from(p.height()))
            .sum();
        if size > (128 << 20) / lanes as u64 || size > device.limits().max_buffer_size {
            return None;
        }
        Some(Self(device.create_buffer(&BufferDescriptor {
            label: Some("Timeline YUV staging"),
            size,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })))
    }

    pub fn write(&self, frame: &Frame<'_>) {
        {
            let mut dst = self.0.slice(..).get_mapped_range_mut();
            let mut offset = 0;
            for p in &frame.planes {
                let width = p.width as usize;
                let stride = pitch(p.width) as usize;
                for row in p.bytes.chunks(p.stride as usize).take(p.height as usize) {
                    dst[offset..offset + width].copy_from_slice(&row[..width]);
                    offset += stride;
                }
            }
            debug_assert_eq!(offset, dst.len());
        }
    }

    pub fn encode(&self, encoder: &mut CommandEncoder, upload: &Upload) {
        // A speculative upload may be overwritten after a seek. Keep it
        // writable until the compositor commits the exact requested picture.
        self.0.unmap();
        let mut offset = 0;
        for plane in &upload.planes {
            let stride = pitch(plane.width());
            encoder.copy_buffer_to_texture(
                TexelCopyBufferInfo {
                    buffer: &self.0,
                    layout: TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(stride),
                        rows_per_image: None,
                    },
                },
                plane.as_image_copy(),
                plane.size(),
            );
            offset += u64::from(stride) * u64::from(plane.height());
        }
    }

    // Ownership returns to this lane only after all three copies complete.
    pub fn recycle(self, sender: Sender<Self>) {
        self.0
            .clone()
            .slice(..)
            .map_async(MapMode::Write, move |result| {
                if result.is_ok() {
                    let _ = sender.send(self);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode::Decoder, gpu};
    use std::{path::Path, sync::mpsc};

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn recycled_planes_match_direct_upload_exactly() -> anyhow::Result<()> {
        let source = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut decoder = Decoder::open(Path::new(&source))?;
        let info = decoder.info();
        let g = gpu::Gpu::new(&gpu::instance(), info, None)?;
        let target = g.target(0);
        let view = target.create_view(&Default::default());
        let (tx, rx) = mpsc::channel();
        assert!(Staging::new(&g.device, &g.upload, usize::MAX).is_none());
        let mut buffer = Staging::new(&g.device, &g.upload, 8).unwrap();
        for index in [0, 1, 61, 41, 42] {
            let frame = decoder.read(index)?;
            g.upload.write(&frame);
            g.draw(&view, info.size(0), 0, true)?;
            let direct = g.readback(&target)?;
            // Overwrite the same textures first, so a missing copy cannot pass.
            g.upload.write(&decoder.read(index + 1)?);
            // A new seek can replace a prediction before its copy is encoded.
            buffer.write(&decoder.read(index + 1)?);
            buffer.write(&decoder.read(index)?);
            let mut encoder = g.device.create_command_encoder(&Default::default());
            buffer.encode(&mut encoder, &g.upload);
            g.upload.queue.submit([encoder.finish()]);
            buffer.recycle(tx.clone());
            g.draw(&view, info.size(0), 0, true)?;
            assert!(direct == g.readback(&target)?, "Output changed at {index}");
            buffer = rx.try_recv()?;
        }
        Ok(())
    }
}
