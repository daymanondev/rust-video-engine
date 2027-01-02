mod staging;
use crate::decode::{Frame, Info};
use anyhow::{Context, Result, ensure};
pub(crate) use staging::Staging;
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

enum Mode {
    Video,
    Native,
    NativeLayer,
    Layer,
}

pub struct Gpu {
    pub device: Device,
    pub adapter: Adapter,
    pub upload: Upload,
    pipeline: RenderPipeline,
    group: BindGroup,
    sampler: Sampler,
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
        Ok(Self::on_device(
            device,
            queue,
            adapter,
            format,
            info,
            Mode::Video,
        ))
    }
    /// Independent YUV planes on the same adapter and presentation queue.
    pub fn for_input(&self, info: Info) -> Self {
        Self::on_device(
            self.device.clone(),
            self.upload.queue.clone(),
            self.adapter.clone(),
            self.format,
            info,
            Mode::Video,
        )
    }
    pub(crate) fn layer(&self, info: Info, native: bool) -> Self {
        Self::on_device(
            self.device.clone(),
            self.upload.queue.clone(),
            self.adapter.clone(),
            self.format,
            info,
            if native {
                Mode::NativeLayer
            } else {
                Mode::Layer
            },
        )
    }

    fn on_device(
        device: Device,
        queue: Queue,
        adapter: Adapter,
        format: TextureFormat,
        info: Info,
        mode: Mode,
    ) -> Self {
        let nv12 = matches!(mode, Mode::Native | Mode::NativeLayer);
        // Native inputs bind imported textures before their first draw.
        // Keep placeholder bindings small to avoid a second full image.
        let [width, height] = if nv12 { [2, 2] } else { info.coded_size() };
        let planes = std::array::from_fn(|i| {
            let shift = usize::from(i > 0);
            texture(
                &device,
                width >> shift,
                height >> shift,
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
        let mut target = ColorTargetState::from(format);
        if matches!(mode, Mode::Layer | Mode::NativeLayer) {
            target.blend = Some(BlendState {
                color: BlendComponent {
                    src_factor: BlendFactor::Constant,
                    dst_factor: BlendFactor::OneMinusConstant,
                    operation: BlendOperation::Add,
                },
                alpha: BlendComponent::REPLACE,
            });
        }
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
                entry_point: Some(if nv12 { "fs_nv12" } else { "fs" }),
                targets: &[Some(target)],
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
            sampler,
            info,
            format,
        }
    }
    pub(crate) fn native_input(&self) -> Self {
        Self::on_device(
            self.device.clone(),
            self.upload.queue.clone(),
            self.adapter.clone(),
            self.format,
            self.info,
            Mode::Native,
        )
    }
    pub(crate) fn bind_nv12(&mut self, y: TextureView, uv: TextureView) {
        // Both chroma bindings refer to the same interleaved RG texture.
        self.group = self.device.create_bind_group(&BindGroupDescriptor {
            label: Some("Core Video NV12"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&y),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(&uv),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(&uv),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        });
    }
    pub(crate) fn info(&self) -> Info {
        self.info
    }
    pub(crate) fn source_size(&self) -> [u32; 2] {
        self.info.size(0)
    }
    pub(crate) fn coded_size(&self) -> [u32; 2] {
        self.info.coded_size()
    }
    pub fn target(&self, turn: u32) -> Texture {
        self.target_size(self.info.size(turn))
    }
    pub fn target_size(&self, [w, h]: [u32; 2]) -> Texture {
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
        self.encode(&mut encoder, view, size, turn, None);
        let submitted = self.upload.queue.submit([encoder.finish()]);
        if wait {
            self.device
                .poll(PollType::WaitForSubmissionIndex(submitted))?;
        }
        Ok(())
    }
    fn encode(
        &self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        size: [u32; 2],
        turn: u32,
        timestamp_writes: Option<RenderPassTimestampWrites<'_>>,
    ) {
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                timestamp_writes,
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
            self.draw_in_pass(&mut pass, size, turn);
        }
    }

    /// Encode the video into an existing pass so the transport and image
    /// can share the same attachment, command encoder and submission.
    pub fn draw_in_pass(&self, pass: &mut RenderPass<'_>, size: [u32; 2], turn: u32) {
        self.draw_rect(pass, [0., 0., size[0] as f32, size[1] as f32], turn);
    }

    pub(crate) fn draw_rect(&self, pass: &mut RenderPass<'_>, [x, y, vw, vh]: [f32; 4], turn: u32) {
        let [w, h] = self.info.size(turn).map(|v| v as f32);
        let scale = (vw / w).min(vh / h);
        let (dw, dh) = ((w * scale).min(vw), (h * scale).min(vh));
        pass.set_viewport(x + (vw - dw) / 2., y + (vh - dh) / 2., dw, dh, 0., 1.);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        let instance = self.info.shader_flags(turn);
        pass.draw(0..3, instance..instance + 1);
    }

    /// Isolated steady-state pass timings. Keep timestamp features and query
    /// readback off both the normal player and the wall-clock benchmark.
    pub fn profile_render(&self, frame: &Frame<'_>) -> Result<Vec<f64>> {
        ensure!(
            self.adapter.features().contains(Features::TIMESTAMP_QUERY),
            "GPU timestamps unavailable"
        );
        let (device, queue) = pollster::block_on(self.adapter.request_device(&DeviceDescriptor {
            required_features: Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))?;
        let g = Self::on_device(
            device,
            queue,
            self.adapter.clone(),
            self.format,
            self.info,
            Mode::Video,
        );
        let tex = g.target(0);
        let view = tex.create_view(&Default::default());
        g.upload.write(frame);
        let set = g.device.create_query_set(&QuerySetDescriptor {
            label: None,
            ty: QueryType::Timestamp,
            count: 2,
        });
        let buffer = |usage| {
            g.device.create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        let resolved = buffer(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC);
        let read = buffer(BufferUsages::MAP_READ | BufferUsages::COPY_DST);
        let mut samples = Vec::new();
        for i in 0..110 {
            let mut encoder = g.device.create_command_encoder(&Default::default());
            g.encode(
                &mut encoder,
                &view,
                self.info.size(0),
                0,
                Some(RenderPassTimestampWrites {
                    query_set: &set,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: Some(1),
                }),
            );
            // Resolve in a second submission. Same-buffer resolves returned a
            // zero end timestamp on the tested M4 Pro with wgpu 26.
            let submitted = g.upload.queue.submit([encoder.finish()]);
            g.device.poll(PollType::WaitForSubmissionIndex(submitted))?;
            let mut encoder = g.device.create_command_encoder(&Default::default());
            encoder.resolve_query_set(&set, 0..2, &resolved, 0);
            encoder.copy_buffer_to_buffer(&resolved, 0, &read, 0, 16);
            g.upload.queue.submit([encoder.finish()]);
            let data = g.map(&read)?;
            let start = u64::from_ne_bytes(data[..8].try_into()?);
            let end = u64::from_ne_bytes(data[8..].try_into()?);
            drop(data);
            read.unmap();
            ensure!(end > start, "Invalid timestamp range {start}..{end}");
            if i >= 10 {
                samples.push(
                    (end - start) as f64 * f64::from(g.upload.queue.get_timestamp_period()) / 1e6,
                );
            }
        }
        Ok(samples)
    }

    fn map<'a>(&self, buf: &'a Buffer) -> Result<BufferView<'a>> {
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(PollType::Wait)?;
        rx.recv()??;
        Ok(buf.slice(..).get_mapped_range())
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
        let mut out = Vec::with_capacity((row * target.height()) as usize);
        for line in self.map(&buf)?.chunks_exact(stride as usize) {
            out.extend_from_slice(&line[..row as usize]);
        }
        buf.unmap();
        Ok(out)
    }
}
