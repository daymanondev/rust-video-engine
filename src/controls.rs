use rust_video_engine::audio::BINS;
use wgpu::*;

pub const HEIGHT: f32 = 80.;

pub fn slider(width: f64, x: f64, two: bool, bed: bool) -> u8 {
    let start = if bed { width / 2. + 8. } else { 52. };
    let end = if two && !bed {
        width / 2. - 8.
    } else {
        width - 20.
    };
    (100. * ((x - start) / (end - start).max(1.)).clamp(0., 1.)).round() as u8
}

pub struct Controls {
    pipeline: RenderPipeline,
    buffer: Buffer,
    peaks: Buffer,
    group: BindGroup,
}
impl Controls {
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let shader = device.create_shader_module(include_wgsl!("controls.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Transport"),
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
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            depth_stencil: None,
            primitive: Default::default(),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let buffer = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 32,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let peaks = device.create_buffer(&BufferDescriptor {
            label: Some("Track peaks"),
            size: (BINS * 8) as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: peaks.as_entire_binding(),
                },
            ],
        });
        Self {
            pipeline,
            buffer,
            peaks,
            group,
        }
    }
    pub fn set_peaks(&self, queue: &Queue, peaks: &[[f32; 2]]) {
        assert_eq!(peaks.len(), BINS);
        queue.write_buffer(&self.peaks, 0, bytemuck::cast_slice(peaks));
    }
    pub fn draw(
        &self,
        device: &Device,
        queue: &Queue,
        view: &TextureView,
        size: [u32; 2],
        state: [f32; 8],
        video: Option<(&crate::gpu::Gpu, u32)>,
    ) {
        let bytes = state.map(f32::to_ne_bytes);
        queue.write_buffer(&self.buffer, 0, bytes.as_flattened());
        let mut e = device.create_command_encoder(&Default::default());
        {
            let mut p = e.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: Operations {
                        load: if video.is_some() {
                            LoadOp::Clear(Color::BLACK)
                        } else {
                            LoadOp::Load
                        },
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let h = HEIGHT * state[1];
            if let Some((gpu, turn)) = video {
                gpu.draw_in_pass(&mut p, [size[0], size[1] - h as u32], turn);
            }
            p.set_viewport(0., size[1] as f32 - h, size[0] as f32, h, 0., 1.);
            p.set_pipeline(&self.pipeline);
            p.set_bind_group(0, &self.group, &[]);
            p.draw(0..3, 0..1);
        }
        queue.submit([e.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gain_tracks_clamp_drag_outside_their_own_lane() {
        assert_eq!(slider(452., 242., false, false), 50);
        assert_eq!(slider(452., 135., true, false), 50);
        assert_eq!(slider(452., 333., true, true), 50);
        assert_eq!(slider(452., 600., true, false), 100);
        assert_eq!(slider(452., 5., true, true), 0);
    }
    #[test]
    #[ignore = "Requires a Metal adapter"]
    fn render_two_tracks_and_mute() -> anyhow::Result<()> {
        let info = crate::decode::Info {
            width: 904,
            height: 160,
            frames: 30,
            rate: [30, 1],
            rotation: 0,
            full_range: false,
            matrix: crate::decode::ColorMatrix::Bt709,
        };
        let gpu = crate::gpu::Gpu::new(&crate::gpu::instance(), info, None)?;
        let ui = Controls::new(&gpu.device, gpu.format);
        let queue = &gpu.upload.queue;
        let peaks: Vec<_> = (0..BINS)
            .map(|i| [(i % 71) as f32 / 71., (i % 113) as f32 / 113.])
            .collect();
        ui.set_peaks(queue, &peaks);
        let target = gpu.target(0);
        let view = target.create_view(&Default::default());
        for muted in [false, true] {
            ui.draw(
                &gpu.device,
                queue,
                &view,
                [904, 160],
                [452., 2., 0.4, 1., 0.8, 0.2, muted as u8 as f32, 2.],
                None,
            );
            let pixels = gpu.readback(&target)?;
            let pixel = |x: usize, y: usize| &pixels[4 * (y * 904 + x)..][..3];
            for (x, y) in [(200, 28), (200, 128), (200, 68), (488, 128)] {
                let c = pixel(x, y);
                if muted {
                    assert!(c[0].abs_diff(c[1]) < 5);
                } else if y == 68 || x == 488 {
                    assert!(c[1] > c[0]);
                } else {
                    assert!(c[0] > c[1]);
                }
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn combined_pass_matches_the_separate_video_and_controls() -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let mut decoder = crate::decode::Decoder::open(std::path::Path::new(&path))?;
        let info = decoder.info();
        let gpu = crate::gpu::Gpu::new(&crate::gpu::instance(), info, None)?;
        let ui = Controls::new(&gpu.device, gpu.format);
        gpu.upload.write(&decoder.read(41)?);
        let size = info.size(0);
        let reference = gpu.target(0);
        let combined = gpu.target(0);
        let a = reference.create_view(&Default::default());
        let b = combined.create_view(&Default::default());
        let state = [size[0] as f32, 1., 0.3, 1., 1., 0., 0., 1.];
        for turn in [0, 1] {
            gpu.draw(&a, [size[0], size[1] - HEIGHT as u32], turn, false)?;
            ui.draw(&gpu.device, &gpu.upload.queue, &a, size, state, None);
            ui.draw(
                &gpu.device,
                &gpu.upload.queue,
                &b,
                size,
                state,
                Some((&gpu, turn)),
            );
            assert!(gpu.readback(&reference)? == gpu.readback(&combined)?);
        }
        Ok(())
    }
}
