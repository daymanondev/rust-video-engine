use crate::decode::{Frame, Info};
use anyhow::{Context, Result, ensure};
use wgpu::*;

#[derive(Clone)]
pub struct Upload {
    pub queue: Queue,
    planes: [Texture; 3],
}
impl Upload {
    pub fn write(&self, frame: &Frame<'_>) {
        for (texture, plane) in self.planes.iter().zip(&frame.planes) {
            self.queue.write_texture(
                texture.as_image_copy(),
                plane.bytes,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(plane.stride),
                    rows_per_image: None,
                },
                extent(plane.width, plane.height),
            );
        }
    }
}

pub struct Gpu {
    pub device: Device,
    pub adapter: Adapter,
    pub upload: Upload,
    pipeline: RenderPipeline,
    group: BindGroup,
    info: Info,
    pub format: TextureFormat,
}

fn extent(width: u32, height: u32) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}
fn texture(
    device: &Device,
    w: u32,
    h: u32,
    format: TextureFormat,
    usage: TextureUsages,
) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: None,
        size: extent(w, h),
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}
pub fn instance() -> Instance {
    Instance::new(&InstanceDescriptor {
        backends: Backends::METAL,
        ..Default::default()
    })
}
impl Gpu {
    pub fn new(ins: &Instance, info: Info, surface: Option<&Surface<'_>>) -> Result<Self> {
        let adapter = pollster::block_on(ins.request_adapter(&RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        }))?;
        let id = adapter.get_info();
        ensure!(id.backend == Backend::Metal, "Expected Metal");
        let format = if let Some(s) = surface {
            s.get_capabilities(&adapter)
                .formats
                .into_iter()
                .find(|f| matches!(f, TextureFormat::Bgra8Unorm | TextureFormat::Rgba8Unorm))
                .context("No non-sRGB 8-bit surface")?
        } else {
            TextureFormat::Rgba8Unorm
        };
        eprintln!("{} / {:?} / {:?}", id.name, id.backend, format);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
        Ok(Self::on_device(device, queue, adapter, format, info))
    }
    /// Independent YUV planes on the same adapter and presentation queue.
    pub fn for_input(&self, info: Info) -> Self {
        Self::on_device(
            self.device.clone(),
            self.upload.queue.clone(),
            self.adapter.clone(),
            self.format,
            info,
        )
    }
    fn on_device(
        device: Device,
        queue: Queue,
        adapter: Adapter,
        format: TextureFormat,
        info: Info,
    ) -> Self {
        let planes = std::array::from_fn(|i| {
            let shift = usize::from(i > 0);
            texture(
                &device,
                info.width >> shift,
                info.height >> shift,
                TextureFormat::R8Unorm,
                TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            )
        });
        let views = planes
            .each_ref()
            .map(|t| t.create_view(&Default::default()));
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let shader = device.create_shader_module(include_wgsl!("video.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("BT.709 + rotation"),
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
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&views[0]),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(&views[1]),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(&views[2]),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            device,
            adapter,
            upload: Upload { queue, planes },
            pipeline,
            group,
            info,
            format,
        }
    }
    pub fn target(&self, turn: u32) -> Texture {
        let [w, h] = self.info.size(turn);
        texture(
            &self.device,
            w,
            h,
            self.format,
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        )
    }
    pub fn draw(&self, view: &TextureView, size: [u32; 2], turn: u32, wait: bool) -> Result<()> {
        ensure!(
            turn < 4 && !size.contains(&0),
            "Invalid rotation or viewport"
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let [vw, vh] = size.map(|v| v as f32);
        let [w, h] = self.info.size(turn).map(|v| v as f32);
        let scale = (vw / w).min(vh / h);
        let (dw, dh) = ((w * scale).min(vw), (h * scale).min(vh));
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport((vw - dw) / 2., (vh - dh) / 2., dw, dh, 0., 1.);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.draw(0..3, turn..turn + 1);
        }
        let submitted = self.upload.queue.submit([encoder.finish()]);
        if wait {
            self.device
                .poll(PollType::WaitForSubmissionIndex(submitted))?;
        }
        Ok(())
    }
    pub fn readback(&self, target: &Texture) -> Result<Vec<u8>> {
        let row = target.width() * 4;
        let stride = row.next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = self.device.create_buffer(&BufferDescriptor {
            label: None,
            size: stride as u64 * target.height() as u64,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut e = self.device.create_command_encoder(&Default::default());
        e.copy_texture_to_buffer(
            target.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buf,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        self.upload.queue.submit([e.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(PollType::Wait)?;
        rx.recv()??;
        let mut out = Vec::with_capacity((row * target.height()) as usize);
        for line in buf
            .slice(..)
            .get_mapped_range()
            .chunks_exact(stride as usize)
        {
            out.extend_from_slice(&line[..row as usize]);
        }
        buf.unmap();
        Ok(out)
    }
}
