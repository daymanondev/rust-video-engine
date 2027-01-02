//! Per-decoder, byte-bounded frame history. Only tightly packed, visible YUV
//! rows are kept. We never pin FFmpeg's decoded frames or VideoToolbox surfaces.
use crate::decode::{Decoder, Frame, Info, Plane};
use crate::spill::Spill;
use anyhow::Result;
use std::collections::VecDeque;

pub const EDIT_DISK_BYTES: usize = 128 << 20;
pub const SOURCE_BYTES: usize = 48 << 20;
pub const PROXY_BYTES: usize = 8 << 20;

struct Entry {
    index: u32,
    pts: i64,
    data: Vec<u8>,
    edited: bool,
}

impl Entry {
    fn view(&self, info: Info) -> Frame<'_> {
        let [cw, ch] = info.coded_size();
        let luma = (cw * ch) as usize;
        let (y, uv) = self.data.split_at(luma);
        let (u, v) = uv.split_at(luma / 4);
        let planes = std::array::from_fn(|i| {
            let shift = usize::from(i != 0);
            let width = cw >> shift;
            Plane {
                bytes: [y, u, v][i],
                width,
                height: ch >> shift,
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
    ahead: Option<(u32, u32, bool)>,
    spill: Option<Spill>,
    pub disk_hits: u64,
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
            disk_hits: 0,
            spill: None,
        }
    }

    /// One resident random-access frame per lane at most. Sequential reads
    /// borrow the decoder directly, without packing or writing a history.
    pub(crate) fn timeline(decoder: Decoder, lanes: usize) -> Self {
        let info = decoder.info();
        let bytes = (info.width * info.height) as usize * 3 / 2;
        Self::new(decoder, bytes.min((32 << 20) / lanes)).with_edit_cache((192 << 20) / lanes)
    }

    pub(crate) fn timeline_frame(&mut self, index: u32) -> Result<Frame<'_>> {
        if !self.slots.iter().any(|e| e.index == index)
            && self
                .last
                .is_none_or(|last| index >= last && index - last <= 4)
        {
            self.last = Some(index);
            return self.decoder.read(index);
        }
        self.read_edit(index)
    }

    /// The spare belongs to this lane and has already reached the requested
    /// start. Keep edit history and counters on the active cache.
    pub(crate) fn resume_from(&mut self, start: u32, spare: &mut Decoder) -> bool {
        if self.last != Some(start) || self.decoder.info() != spare.info() {
            return false;
        }
        std::mem::swap(&mut self.decoder, spare);
        true
    }

    /// Catch up behind already rendered pictures. A superseding seek may
    /// interrupt the operation without installing a partial decoder position.
    pub(crate) fn catch_up(&mut self, index: u32, busy: impl FnMut() -> bool) {
        if let Ok(Some(_)) = self.decoder.advance(index, false, busy) {
            self.last = Some(index);
        }
    }

    pub(crate) fn prime(&mut self, index: u32) {
        self.decoder.prime(index);
    }

    pub fn resident_bytes(&self) -> usize {
        self.slots.len() * self.bytes
    }
    pub fn has_prefetch(&self) -> bool {
        self.ahead.is_some()
    }

    pub fn with_edit_cache(mut self, budget: usize) -> Self {
        self.spill = Some(Spill::new(self.bytes, budget));
        self
    }

    pub fn disk_bytes(&self) -> usize {
        self.spill.as_ref().map_or(0, Spill::bytes)
    }

    fn evict(&mut self) -> Entry {
        let old = self.slots.pop_front().expect("nonempty cache");
        if old.edited
            && let Some(spill) = self.spill.as_mut()
            && let Err(e) = spill.put(old.index, old.pts, &old.data)
        {
            eprintln!("Disabling edit cache after write failure: {e}");
            self.spill = None;
        }
        old
    }

    fn restore(&mut self, index: u32) -> bool {
        let Some(spill) = self.spill.as_mut() else {
            return false;
        };
        match spill.get(index) {
            Ok(Some((pts, data))) => {
                if self.slots.len() == self.capacity {
                    self.evict();
                }
                self.slots.push_back(Entry {
                    index,
                    pts,
                    data,
                    edited: true,
                });
                self.disk_hits += 1;
                true
            }
            Ok(None) => false,
            Err(e) => {
                eprintln!("Disabling edit cache after read failure: {e}");
                self.spill = None;
                false
            }
        }
    }

    fn insert(&mut self, index: u32, edited: bool) -> Result<()> {
        let mut data = if self.slots.len() == self.capacity {
            self.evict().data
        } else {
            Vec::with_capacity(self.bytes)
        };
        let f = self.decoder.read(index)?;
        data.clear();
        for p in &f.planes {
            for row in p.bytes.chunks(p.stride as usize) {
                data.extend_from_slice(&row[..p.width as usize]);
            }
        }
        self.slots.push_back(Entry {
            index,
            pts: f.pts,
            edited,
            data,
        });
        Ok(())
    }

    /// Call once per idle worker tick. Never seek speculatively.
    pub fn prefetch_one(&mut self) -> Result<()> {
        if let Some((next, end, edited)) = self.ahead.take() {
            if self.slots.iter().any(|e| e.index == next) {
                return Ok(());
            }
            self.insert(next, edited)?;
            if next + 1 < end {
                self.ahead = Some((next + 1, end, edited));
            }
        }
        Ok(())
    }

    pub fn read(&mut self, index: u32) -> Result<Frame<'_>> {
        self.request(index, false)
    }

    /// A settled seek or step. Only edited regions are eligible for disk reuse.
    pub fn read_edit(&mut self, index: u32) -> Result<Frame<'_>> {
        self.request(index, true)
    }

    fn request(&mut self, index: u32, edited: bool) -> Result<Frame<'_>> {
        if self.capacity == 0 {
            return self.decoder.read(index);
        }
        let info = self.decoder.info();
        let backwards = self
            .last
            .is_some_and(|last| index < last && last - index <= 8);
        self.last = Some(index);
        if backwards || edited {
            self.ahead = None;
        }
        if let Some(pos) = self.slots.iter().position(|e| e.index == index) {
            self.hits += 1;
            let mut slot = self.slots.remove(pos).expect("position in deque");
            slot.edited |= edited;
            self.slots.push_back(slot);
        } else {
            self.ahead = None;
            if edited && self.restore(index) {
                return Ok(self.slots.back().expect("restored frame").view(info));
            }
            // On a small backward miss, decode one short run in display order
            // and retain preceding frames for continued reverse stepping.
            if backwards {
                let count = (self.capacity - 1).min(6) as u32;
                for i in index.saturating_sub(count)..index {
                    if !self.slots.iter().any(|e| e.index == i) {
                        self.insert(i, edited)?;
                    }
                }
            }
            self.insert(index, edited)?;
            if !backwards {
                let end = info
                    .frames
                    .min(index.saturating_add(1 + (self.capacity / 3).min(5) as u32));
                if index + 1 < end {
                    self.ahead = Some((index + 1, end, edited));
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
    #[ignore = "Requires VIDEO_SAMPLE"]
    fn timeline_spills_jumps_only_and_recovers_playback() -> Result<()> {
        let path = std::env::var_os("VIDEO_SAMPLE").unwrap();
        let path = Path::new(&path);
        let mut fast = CachedDecoder::timeline(Decoder::open_layer(path, 8)?, 8);
        let mut reference = Decoder::open(path)?;
        for i in 0..15 {
            fast.timeline_frame(i)?;
        }
        assert_eq!(fast.disk_bytes() + fast.resident_bytes(), 0);
        for i in [130, 41, 210, 130, 131, 132, 41, 41] {
            let a = fast.timeline_frame(i)?;
            let b = reference.read(i)?;
            assert_eq!(a.pts, b.pts);
            for (x, y) in a.planes.iter().zip(&b.planes) {
                for (l, r) in x
                    .bytes
                    .chunks(x.stride as usize)
                    .zip(y.bytes.chunks(y.stride as usize))
                {
                    assert!(l[..x.width as usize] == r[..y.width as usize]);
                }
            }
        }
        assert_eq!(fast.hits, 1);
        assert_eq!(fast.disk_hits, 2);
        assert!(fast.resident_bytes() <= 4 << 20 && fast.disk_bytes() <= 24 << 20);
        Ok(())
    }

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

    #[test]
    #[ignore = "set VIDEO_SAMPLE to the reference clip"]
    fn only_edits_spill_and_reloaded_frames_are_exact() -> Result<()> {
        let path = std::env::var("VIDEO_SAMPLE")?;
        let path = Path::new(&path);
        let mut reference = Decoder::open(path)?;
        let info = reference.info();
        let size = info.width as usize * info.height as usize * 3 / 2;
        let mut reader =
            CachedDecoder::new(Decoder::open(path)?, size * 3).with_edit_cache(size * 4);
        for i in 0..12 {
            reader.read(i)?;
        }
        assert_eq!(reader.disk_bytes(), 0);
        reader.read_edit(30)?;
        reader.prefetch_one()?;
        for i in 32..39 {
            reader.read(i)?;
        }
        assert_eq!(reader.disk_bytes(), 2 * size);
        for i in [31, 30] {
            let a = reference.read(i)?;
            let b = reader.read_edit(i)?;
            assert_eq!(a.pts, b.pts);
            for (x, y) in a.planes.iter().zip(&b.planes) {
                for (left, right) in x
                    .bytes
                    .chunks(x.stride as usize)
                    .zip(y.bytes.chunks(y.stride as usize))
                {
                    assert!(left[..x.width as usize] == right[..y.width as usize]);
                }
            }
        }
        assert_eq!(reader.disk_hits, 2);
        for i in 40..54 {
            reader.read_edit(i)?;
        }
        assert_eq!(reader.disk_bytes(), size * 4);
        reader.read_edit(30)?;
        assert_eq!(reader.disk_hits, 2);
        Ok(())
    }
}
