use std::{fs::File, io, ops::Range, os::fd::AsRawFd, path::Path};

use crate::slab::{SlabElem, aligned_slice_at};
use crate::sys::{self, RawMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmapAdvice {
    Normal,
    Random,
    Sequential,
    WillNeed,
}

pub struct SealedMmapRo(RawMap);

#[rustfmt::skip]
impl SealedMmapRo {
    pub fn open(path: &Path, advice: MmapAdvice) -> io::Result<Self> { Self::from_file(File::open(path)?, advice) }

    pub(crate) fn from_file(file: File, advice: MmapAdvice) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() { return Err(io::ErrorKind::InvalidInput.into()); }
        let len = usize::try_from(meta.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        // SAFETY: file is an open read-only regular file of length len; PROT_READ=1, MAP_PRIVATE=2.
        let map = unsafe { RawMap::map(len, 1, 2, file.as_raw_fd(), 0)? };
        let code = advice as i32;
        // SAFETY: map.0..map.0+len is a valid mapping owned by map.
        if len > 0 && code > 0 { unsafe { let _ = sys::madvise(map.0.as_ptr().cast(), len, code); } }
        Ok(Self(map))
    }

    pub fn len(&self) -> usize { self.0.1 }
    pub fn is_empty(&self) -> bool { self.0.1 == 0 }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: map.0 is valid for immutable reads of map.1 bytes for &self.
        if self.0.1 == 0 { &[] } else { unsafe { std::slice::from_raw_parts(self.0.0.as_ptr(), self.0.1) } }
    }

    pub fn get(&self, range: Range<usize>) -> Option<&[u8]> { self.as_slice().get(range) }

    pub fn as_slice_at<T: SlabElem>(&self, byte_offset: usize, byte_len: usize) -> Option<&[T]> {
        // SAFETY: map.0 is valid for immutable reads of map.1 bytes for &self.
        unsafe { aligned_slice_at(self.0.0.as_ptr(), self.0.1, byte_offset, byte_len) }
    }
}

#[cfg(test)]
mod tests {
    use super::{MmapAdvice, SealedMmapRo};
    use std::io::Write;

    #[test]
    fn empty_and_regular_file_mmap() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let empty_path = dir.join(format!("norma_sys_empty_{pid}.bin"));
        std::fs::File::create(&empty_path).expect("create empty");
        let empty = SealedMmapRo::open(&empty_path, MmapAdvice::Normal).expect("open empty");
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.get(0..1), None);
        let _ = std::fs::remove_file(&empty_path);

        let data_path = dir.join(format!("norma_sys_ro_{pid}.bin"));
        {
            let mut f = std::fs::File::create(&data_path).expect("create data");
            f.write_all(b"norma-sealed-mmap-ro-payload").expect("write");
        }
        for adv in [
            MmapAdvice::Normal,
            MmapAdvice::Random,
            MmapAdvice::Sequential,
            MmapAdvice::WillNeed,
        ] {
            let map = SealedMmapRo::open(&data_path, adv).expect("open ro");
            assert_eq!(map.as_slice(), b"norma-sealed-mmap-ro-payload");
            assert_eq!(map.get(6..12), Some(&b"sealed"[..]));
            assert_eq!(map.get(100..105), None);
        }
        let map = SealedMmapRo::open(&data_path, MmapAdvice::Random).expect("open ro");
        let _ = std::fs::remove_file(&data_path);
        assert_eq!(map.as_slice(), b"norma-sealed-mmap-ro-payload");
        let u32_path = dir.join(format!("norma_sys_u32_{pid}.bin"));
        {
            let mut f = std::fs::File::create(&u32_path).expect("create u32");
            for v in [10u32, 20, 30, 40] {
                f.write_all(&v.to_le_bytes()).expect("write u32");
            }
        }
        let u32_map = SealedMmapRo::open(&u32_path, MmapAdvice::Sequential).expect("open u32");
        let _ = std::fs::remove_file(&u32_path);
        assert_eq!(
            u32_map.as_slice_at::<u32>(0, 16),
            Some(&[10u32, 20, 30, 40][..])
        );
        assert!(u32_map.as_slice_at::<u32>(1, 4).is_none());
    }
}
