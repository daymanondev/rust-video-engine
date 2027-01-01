//! Session-local, fixed-size slots for previously edited frames.
//! Indexes never survive a decoder, so clips cannot share or reuse stale data.
use std::{collections::VecDeque, fs::File, io, os::unix::fs::FileExt};

struct Slot {
    index: u32,
    pts: i64,
    offset: u64,
    crc: u32,
}

pub(crate) struct Spill {
    file: Option<File>,
    slots: VecDeque<Slot>,
    stride: usize,
    capacity: usize,
}

impl Spill {
    pub(crate) fn new(stride: usize, budget: usize) -> Self {
        Self {
            file: None,
            slots: VecDeque::new(),
            stride,
            capacity: (budget / stride).min(4096),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.slots.len() * self.stride
    }

    pub(crate) fn put(&mut self, index: u32, pts: i64, data: &[u8]) -> io::Result<()> {
        if self.capacity == 0 || self.slots.iter().any(|s| s.index == index) {
            return Ok(());
        }
        if data.len() != self.stride {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let offset = if self.slots.len() == self.capacity {
            self.slots.pop_front().expect("full spill").offset
        } else {
            self.bytes() as u64
        };
        // An anonymous scratch file is created only on the first eviction.
        if self.file.is_none() {
            self.file = Some(tempfile::tempfile()?);
        }
        self.file.as_ref().unwrap().write_all_at(data, offset)?;
        self.slots.push_back(Slot {
            index,
            pts,
            offset,
            crc: crc32fast::hash(data),
        });
        Ok(())
    }

    pub(crate) fn get(&mut self, index: u32) -> io::Result<Option<(i64, Vec<u8>)>> {
        let Some(pos) = self.slots.iter().position(|s| s.index == index) else {
            return Ok(None);
        };
        let slot = self.slots.remove(pos).expect("matched slot");
        let mut data = vec![0; self.stride];
        self.file
            .as_ref()
            .unwrap()
            .read_exact_at(&mut data, slot.offset)?;
        if crc32fast::hash(&data) != slot.crc {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let pts = slot.pts;
        self.slots.push_back(slot);
        Ok(Some((pts, data)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slots_are_lazy_bounded_and_reused_in_lru_order() -> io::Result<()> {
        let mut small = Spill::new(4, 3);
        small.put(0, 0, &[1; 4])?;
        assert!(small.file.is_none());
        let mut s = Spill::new(4, 9);
        assert!(s.file.is_none());
        s.put(1, 100, &[1; 4])?;
        s.put(2, 200, &[2; 4])?;
        assert_eq!(s.get(1)?, Some((100, vec![1; 4])));
        s.put(3, 300, &[3; 4])?;
        assert!(s.get(2)?.is_none());
        assert_eq!(s.get(3)?, Some((300, vec![3; 4])));
        assert_eq!(s.get(1)?, Some((100, vec![1; 4])));
        assert_eq!(s.file.as_ref().unwrap().metadata()?.len(), 8);
        Ok(())
    }

    #[test]
    fn damaged_data_is_rejected() -> io::Result<()> {
        let mut s = Spill::new(4, 4);
        s.put(9, 12, &[9; 4])?;
        s.file.as_ref().unwrap().write_all_at(&[0; 4], 0)?;
        assert_eq!(s.get(9).unwrap_err().kind(), io::ErrorKind::InvalidData);
        Ok(())
    }
}
