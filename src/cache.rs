//! Per-decoder, byte-bounded frame history. Only tightly packed, visible YUV
//! rows are kept. We never pin FFmpeg's decoded frames or VideoToolbox surfaces.
use crate::decode::{Decoder, Frame, Info, Plane};
use anyhow::Result;
use std::collections::VecDeque;

pub const SOURCE_BYTES: usize = 96 << 20;
pub const PROXY_BYTES: usize = 16 << 20;

struct Entry {
    index: u32,
    pts: i64,
    data: Vec<u8>,
}

impl Entry {
    fn view(&self, info: Info) -> Frame<'_> {
        let luma = (info.width * info.height) as usize;
        let (y, uv) = self.data.split_at(luma);
        let (u, v) = uv.split_at(luma / 4);
        let planes = std::array::from_fn(|i| {
            let shift = usize::from(i != 0);
            let width = info.width >> shift;
            Plane {
                bytes: [y, u, v][i],
                width,
                height: info.height >> shift,
                stride: width,
            }
        });
        Frame {
            pts: self.pts,
            planes,
        }
    }
}

pub struct CachedDecoder {
    decoder: Decoder,
    slots: VecDeque<Entry>,
    capacity: usize,
    bytes: usize,
    last: Option<u32>,
    ahead: Option<(u32, u32)>,
    pub hits: u64,
}

impl CachedDecoder {
    pub fn new(decoder: Decoder, limit: usize) -> Self {
        let info = decoder.info();
        let bytes = (info.width * info.height) as usize * 3 / 2;
        Self {
            decoder,
            slots: VecDeque::new(),
            capacity: (limit / bytes).min(128),
            bytes,
            last: None,
            ahead: None,
            hits: 0,
        }
    }

    pub fn resident_bytes(&self) -> usize {
        self.slots.len() * self.bytes
    }
    pub fn has_prefetch(&self) -> bool {
        self.ahead.is_some()
    }

    fn insert(&mut self, index: u32) -> Result<()> {
        let f = self.decoder.read(index)?;
        let mut data = if self.slots.len() == self.capacity {
            self.slots.pop_front().expect("nonempty cache").data
        } else {
            Vec::with_capacity(self.bytes)
        };
        data.clear();
        for p in &f.planes {
            for row in p.bytes.chunks(p.stride as usize) {
                data.extend_from_slice(&row[..p.width as usize]);
            }
        }
        self.slots.push_back(Entry {
            index,
            pts: f.pts,
            data,
        });
        Ok(())
    }

    /// Call once per idle worker tick. Never seek speculatively.
    pub fn prefetch_one(&mut self) -> Result<()> {
        if let Some((next, end)) = self.ahead.take() {
            if self.slots.iter().any(|e| e.index == next) {
                return Ok(());
            }
            self.insert(next)?;
            if next + 1 < end {
                self.ahead = Some((next + 1, end));
            }
        }
        Ok(())
    }

    pub fn read(&mut self, index: u32) -> Result<Frame<'_>> {
        if self.capacity == 0 {
            return self.decoder.read(index);
        }
        let info = self.decoder.info();
        let backwards = self
            .last
            .is_some_and(|last| index < last && last - index <= 8);
        self.last = Some(index);
        if backwards {
            self.ahead = None;
        }
        if let Some(pos) = self.slots.iter().position(|e| e.index == index) {
            self.hits += 1;
            let slot = self.slots.remove(pos).expect("position in deque");
            self.slots.push_back(slot);
        } else {
            self.ahead = None;
            // On a small backward miss, decode one short run in display order
            // and retain preceding frames for continued reverse stepping.
            if backwards {
                let count = (self.capacity - 1).min(6) as u32;
                for i in index.saturating_sub(count)..index {
                    if !self.slots.iter().any(|e| e.index == i) {
                        self.insert(i)?;
                    }
                }
            }
            self.insert(index)?;
            if !backwards {
                let end = info
                    .frames
                    .min(index.saturating_add(1 + (self.capacity / 3).min(5) as u32));
                if index + 1 < end {
                    self.ahead = Some((index + 1, end));
                }
            }
        }
        Ok(self.slots.back().expect("requested frame").view(info))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    #[test]
    #[ignore = "set VIDEO_SAMPLE to the reference clip"]
    fn cached_pixels_match_and_memory_is_bounded() -> Result<()> {
        let path = std::env::var("VIDEO_SAMPLE")?;
        let path = Path::new(&path);
        let mut reference = Decoder::open(path)?;
        let info = reference.info();
        let bytes = info.width as usize * info.height as usize * 3 / 2;
        for cap in [0, 1, 4, 12] {
            let mut cached = CachedDecoder::new(Decoder::open(path)?, bytes * cap);
            for idx in [
                0, 1, 2, 3, 4, 5, 6, 7, 6, 5, 4, 3, 2, 1, 0, 41, 42, 41, 42, 43, 44, 45,
            ] {
                let a = reference.read(idx)?;
                let b = cached.read(idx)?;
                assert_eq!(a.pts, b.pts);
                for (u, v) in a.planes.iter().zip(&b.planes) {
                    for (x, y) in u
                        .bytes
                        .chunks(u.stride as usize)
                        .zip(v.bytes.chunks(v.stride as usize))
                    {
                        assert!(x[..u.width as usize] == y[..v.width as usize]);
                    }
                }
                while cached.has_prefetch() {
                    cached.prefetch_one()?;
                }
                assert!(cached.resident_bytes() <= bytes * cap);
            }
            if cap >= 4 {
                assert!(cached.hits > 0);
            }
        }
        Ok(())
    }
}
