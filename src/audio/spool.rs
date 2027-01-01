//! Lossless, page-addressable stereo storage. Layout metadata stays in
//! memory. Stereo blocks never expand and only the worker accesses the file.
use super::Stereo;
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::FileExt,
};

pub(super) const PAGE: usize = 8192;
const BLOCK: usize = PAGE / 64;

struct Layout {
    offset: u64,
    mono: u64,
    silent: u64,
}

pub(super) struct Spool {
    file: File,
    layout: Vec<Layout>,
    packed: Vec<f32>,
    bytes: u64,
}

impl Spool {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            file: tempfile::tempfile()?,
            layout: vec![],
            packed: Vec::with_capacity(PAGE * 2),
            bytes: 0,
        })
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn append(&mut self, samples: &[Stereo]) -> io::Result<()> {
        assert!((1..=PAGE).contains(&samples.len()));
        let mut layout = Layout {
            offset: self.bytes,
            mono: 0,
            silent: 0,
        };
        self.packed.clear();
        for (index, block) in samples.chunks(BLOCK).enumerate() {
            let flag = 1u64 << index;
            if block.iter().all(|s| s[0].to_bits() == s[1].to_bits()) {
                if block.iter().all(|s| s[0].to_bits() == 0) {
                    layout.silent |= flag;
                } else {
                    layout.mono |= flag;
                    self.packed.extend(block.iter().map(|s| s[0]));
                }
            } else {
                self.packed.extend_from_slice(block.as_flattened());
            }
        }
        let data = bytemuck::cast_slice(&self.packed);
        self.file.write_all(data)?;
        self.bytes += data.len() as u64;
        self.layout.push(layout);
        Ok(())
    }

    pub fn read(&mut self, index: usize, out: &mut [Stereo]) -> io::Result<()> {
        let layout = &self.layout[index];
        let end = self.layout.get(index + 1).map_or(self.bytes, |p| p.offset);
        let count = (end - layout.offset) as usize / size_of::<f32>();
        self.packed.resize(count, 0.);
        self.file
            .read_exact_at(bytemuck::cast_slice_mut(&mut self.packed), layout.offset)?;
        let mut data = self.packed.as_slice();
        for (i, block) in out.chunks_mut(BLOCK).enumerate() {
            let flag = 1u64 << i;
            if layout.silent & flag != 0 {
                block.fill([0.; 2]);
            } else if layout.mono & flag != 0 {
                for (dst, x) in block.iter_mut().zip(data) {
                    *dst = [*x; 2];
                }
                data = &data[block.len()..];
            } else {
                let (src, rest) = data.split_at(block.len() * 2);
                block.as_flattened_mut().copy_from_slice(src);
                data = rest;
            }
        }
        debug_assert!(data.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mono_silence_stereo_and_partial_blocks_round_trip_exactly() -> io::Result<()> {
        let mut spool = Spool::new()?;
        let mut samples = vec![[0.; 2]; PAGE];
        samples[..BLOCK].fill([1.25; 2]);
        samples[BLOCK] = [-0., 0.];
        samples[PAGE - 1] = [-1., 0.75];
        spool.append(&samples)?;
        assert_eq!(spool.bytes(), (5 * BLOCK * 4) as u64);
        spool.append(&[[0.; 2]; PAGE])?;
        spool.append(&[[0.125; 2]; 7])?;
        assert_eq!(spool.bytes(), (5 * BLOCK * 4 + 28) as u64);
        assert_eq!(spool.file.metadata()?.len(), spool.bytes());
        let mut out = vec![[42.; 2]; PAGE];
        spool.read(2, &mut out[..7])?;
        assert_eq!(out[..7], [[0.125; 2]; 7]);
        spool.read(1, &mut out)?;
        assert!(out.iter().all(|s| *s == [0.; 2]));
        spool.read(0, &mut out)?;
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&out),
            bytemuck::cast_slice::<_, u8>(&samples)
        );
        Ok(())
    }
}
