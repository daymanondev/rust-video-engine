//! A single bounded run of exact video pixels. The UI is always drawn live.
use super::{Gpu, Project};
use wgpu::*;

const BUDGET: u64 = 48 << 20;
pub(super) const COPIES: TextureUsages = TextureUsages::COPY_SRC.union(TextureUsages::COPY_DST);

#[derive(Clone, Copy)]
struct Region {
    origin: Origin3d,
    size: Extent3d,
}

impl Region {
    fn fit([w, h]: [u32; 2], [cw, ch]: [u32; 2]) -> Self {
        // Include boundary pixels when the fitted canvas has fractional edges.
        let scale = (w as f32 / cw as f32).min(h as f32 / ch as f32);
        let x = ((w as f32 - cw as f32 * scale) * 0.5).floor() as u32;
        let y = ((h as f32 - ch as f32 * scale) * 0.5).floor() as u32;
        Self {
            origin: Origin3d { x, y, z: 0 },
            size: Extent3d {
                width: w - 2 * x,
                height: h - 2 * y,
                depth_or_array_layers: 1,
            },
        }
    }

    fn fits(self, count: u32) -> bool {
        u64::from(self.size.width) * u64::from(self.size.height) * 4 * u64::from(count) <= BUDGET
    }

    fn copy(self, gpu: &Gpu, surface: &Texture, saved: &Texture, restore: bool) {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let mut screen = surface.as_image_copy();
        screen.origin = self.origin;
        if restore {
            // Restore the letterbox and the area under the controls as well.
            let view = surface.create_view(&Default::default());
            encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            encoder.copy_texture_to_texture(saved.as_image_copy(), screen, self.size);
        } else {
            encoder.copy_texture_to_texture(screen, saved.as_image_copy(), self.size);
        }
        gpu.upload.queue.submit([encoder.finish()]);
    }
}

pub(super) struct Replay {
    project: Project,
    viewport: [u32; 2],
    start: u32,
    limit: u32,
    region: Region,
    pictures: Vec<Texture>,
}

impl Replay {
    pub fn new(project: &Project, start: u32, viewport: [u32; 2]) -> Option<Self> {
        let limit = (project.info().fps() * 0.45).ceil() as u32;
        let region = Region::fit(viewport, project.size);
        if !region.fits(limit)
            || start == 0
            || project.tracks.len() < 4
            || !(0..project.tracks.len()).all(|i| {
                project
                    .active(i, start)
                    .is_some_and(|c| !c.audio_only && c.opacity > 0. && c.end() - start > limit + 1)
            })
        {
            return None;
        }
        Some(Self {
            project: project.clone(),
            viewport,
            start,
            region,
            limit,
            pictures: Vec::new(),
        })
    }

    pub fn matches(&self, project: &Project, viewport: [u32; 2], start: u32) -> bool {
        self.start == start && self.viewport == viewport && &self.project == project
    }

    pub fn last(&self) -> u32 {
        self.start + self.pictures.len() as u32
    }

    pub fn picture(&self, frame: u32) -> Option<&Texture> {
        self.pictures
            .get(frame.checked_sub(self.start + 1)? as usize)
    }

    pub fn restore(&self, gpu: &Gpu, surface: &Texture, frame: u32) -> bool {
        if let Some(saved) = self.picture(frame) {
            self.region.copy(gpu, surface, saved, true);
            return true;
        }
        false
    }

    pub fn record(&mut self, gpu: &Gpu, surface: &Texture, frame: u32) {
        if frame != self.last() + 1 || frame - self.start > self.limit {
            return;
        }
        let saved = gpu.device.create_texture(&TextureDescriptor {
            label: Some("Replay video pixels"),
            size: self.region.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: surface.format(),
            usage: COPIES,
            view_formats: &[],
        });
        self.region.copy(gpu, surface, &saved, false);
        self.pictures.push(saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_video_engine::{gpu, timeline::video::Compositor};
    use std::path::Path;

    #[test]
    fn fractional_edges_and_budget() {
        let fit = Region::fit([2000, 1044], [1080, 1920]);
        assert_eq!(fit.origin.x, 706);
        assert_eq!(fit.size.width, 588);
        assert!(fit.fits(14));
        assert!(!Region::fit([4096, 2160], [3840, 2160]).fits(14));
    }

    #[test]
    #[ignore = "Requires VIDEO_SAMPLE and Metal"]
    fn replay_matches_the_entire_surface_and_resumes_exactly() -> anyhow::Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let p = Project::demo(Path::new(&path), 8, 300, false)?;
        let gpu = Gpu::new(&gpu::instance(), p.info(), None)?;
        let mut live = Compositor::new(gpu);
        let size = [701, 477];
        let screen = live.gpu.device.create_texture(&TextureDescriptor {
            label: Some("Replay test surface"),
            size: Extent3d {
                width: 701,
                height: 581,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: live.gpu.format,
            usage: COPIES | TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = screen.create_view(&Default::default());
        let mut saved = Replay::new(&p, 170, size).unwrap();
        assert!(!saved.matches(&p, [700, 477], 170));
        assert!(!saved.matches(&p, size, 171));
        let mut edited = p.clone();
        edited.tracks[1][0].opacity = 0.125;
        assert!(!saved.matches(&edited, size, 170));
        assert!(Replay::new(&p, 295, size).is_none());
        assert!(Replay::new(&p, 170, [4096, 4096]).is_none());

        live.prepare(&p, 170)?;
        assert!(live.use_rendered_replay());
        let mut expected = vec![];
        for frame in 171..=185 {
            live.prepare_playback(&p, frame)?;
            live.draw(&view, size, false)?;
            saved.record(&live.gpu, &screen, frame);
            expected.push(live.gpu.readback(&screen)?);
        }
        assert_eq!(saved.last(), 184);
        for frame in [99, 100, 170] {
            live.prepare(&p, frame)?;
        }
        live.catch_up(&p, saved.last())?;
        for (index, pixels) in expected.iter().enumerate() {
            let frame = 171 + index as u32;
            let restored = saved.restore(&live.gpu, &screen, frame);
            assert_eq!(restored, frame <= 184);
            if !restored {
                live.prepare_playback(&p, frame)?;
                live.draw(&view, size, false)?;
            }
            assert!(
                *pixels == live.gpu.readback(&screen)?,
                "Changed pixels at {frame}"
            );
        }
        Ok(())
    }
}
