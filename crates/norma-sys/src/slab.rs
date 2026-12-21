use std::{
    alloc::{Layout, alloc_zeroed, dealloc},
    io,
    ptr::NonNull,
};

use crate::sys::{self, RawMap, empty64_ptr};

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
    impl Sealed for i32 {}
    impl Sealed for i64 {}
    impl Sealed for [u32; 2] {}
}

pub trait SlabElem: Copy + sealed::Sealed {}
impl SlabElem for u8 {}
impl SlabElem for u16 {}
impl SlabElem for u32 {}
impl SlabElem for u64 {}
impl SlabElem for i32 {}
impl SlabElem for i64 {}
impl SlabElem for [u32; 2] {}

pub(crate) unsafe fn aligned_slice_at<'a, T: SlabElem>(
    base: *const u8,
    total_len: usize,
    byte_offset: usize,
    byte_len: usize,
) -> Option<&'a [T]> {
    if !cfg!(target_endian = "little") {
        return None;
    }
    let sz = size_of::<T>();
    if sz == 0 || !byte_len.is_multiple_of(sz) {
        return None;
    }
    let end = byte_offset.checked_add(byte_len)?;
    if end > total_len {
        return None;
    }
    if byte_len == 0 {
        return Some(&[]);
    }
    // SAFETY: Caller guarantees base..base+total_len is valid and end <= total_len.
    let ptr = unsafe { base.add(byte_offset) };
    if !(ptr as usize).is_multiple_of(align_of::<T>()) {
        return None;
    }
    // SAFETY: Alignment, bounds, non-zero size, little-endian POD type, and lifetime 'a are upheld.
    Some(unsafe { std::slice::from_raw_parts(ptr.cast::<T>(), byte_len / sz) })
}

pub struct AlignedSlab {
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
}

// SAFETY: AlignedSlab exclusively owns its 64-byte-aligned heap allocation.
unsafe impl Send for AlignedSlab {}
// SAFETY: Shared references to AlignedSlab only allow immutable reads.
unsafe impl Sync for AlignedSlab {}

impl AlignedSlab {
    pub fn new(byte_len: usize) -> io::Result<Self> {
        if byte_len == 0 {
            return Ok(Self {
                ptr: empty64_ptr(),
                len: 0,
                cap: 0,
            });
        }
        let cap = byte_len
            .checked_add(63)
            .ok_or(io::ErrorKind::InvalidInput)?
            & !63;
        let layout = Layout::from_size_align(cap, 64).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: layout has non-zero size cap and power-of-two alignment 64.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).ok_or(io::ErrorKind::OutOfMemory)?;
        Ok(Self {
            ptr,
            len: byte_len,
            cap,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr is valid for self.len initialized bytes (or static sentinel when len == 0).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            // SAFETY: ptr is valid for self.len initialized bytes and &mut self guarantees exclusivity.
            unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
    }

    pub fn as_slice_at<T: SlabElem>(&self, byte_offset: usize, byte_len: usize) -> Option<&[T]> {
        // SAFETY: self.ptr is valid for immutable reads of self.len bytes for &self.
        unsafe { aligned_slice_at(self.ptr.as_ptr(), self.len, byte_offset, byte_len) }
    }
}

impl Drop for AlignedSlab {
    fn drop(&mut self) {
        if self.cap > 0
            && let Ok(layout) = Layout::from_size_align(self.cap, 64)
        {
            // SAFETY: self.ptr was allocated by alloc_zeroed with the exact same 64-byte layout.
            unsafe { dealloc(self.ptr.as_ptr(), layout) };
        }
    }
}

pub struct AnonHugeSlab(RawMap, usize);

#[rustfmt::skip]
impl AnonHugeSlab {
    pub fn new(byte_len: usize) -> io::Result<Self> {
        if byte_len == 0 {
            // SAFETY: Zero-length RawMap returns a 64B-aligned static sentinel without mmap.
            return Ok(Self(unsafe { RawMap::map(0, 0, 0, -1, 0)? }, 0));
        }
        let aligned = byte_len.checked_add(4095).ok_or(io::ErrorKind::InvalidInput)? & !4095;
        // SAFETY: Private anonymous rw mapping (PROT_READ|PROT_WRITE=3, MAP_PRIVATE|MAP_ANONYMOUS=34).
        let map = unsafe { RawMap::map(aligned, 3, 34, -1, 0)? };
        // SAFETY: map.0..map.0+aligned is an active private mapping; MADV_HUGEPAGE=14.
        unsafe { let _ = sys::madvise(map.0.as_ptr().cast(), aligned, 14); }
        Ok(Self(map, byte_len))
    }

    pub fn len(&self) -> usize { self.1 }
    pub fn is_empty(&self) -> bool { self.1 == 0 }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: map.0 points to at least self.1 valid bytes (or 64B-aligned static for len=0).
        unsafe { std::slice::from_raw_parts(self.0.0.as_ptr(), self.1) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: map.0 points to self.1 initialized bytes and &mut self ensures exclusivity.
        if self.1 == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(self.0.0.as_ptr(), self.1) } }
    }

    pub fn as_aligned_slice<T: Copy>(&self) -> Option<&[T]> {
        let (sz, p) = (size_of::<T>(), self.0.0.as_ptr());
        if sz == 0 || !(p as usize).is_multiple_of(align_of::<T>()) || !self.1.is_multiple_of(sz) { return None; }
        // SAFETY: Alignment, non-zero size, exact length multiple, and zero-init bytes are verified.
        Some(if self.1 == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p.cast(), self.1 / sz) } })
    }

    pub fn as_slice_at<T: SlabElem>(&self, byte_offset: usize, byte_len: usize) -> Option<&[T]> {
        // SAFETY: map.0 is valid for immutable reads of self.1 bytes for &self.
        unsafe { aligned_slice_at(self.0.0.as_ptr(), self.1, byte_offset, byte_len) }
    }

    pub fn anon_huge_pages_kib() -> Option<u64> {
        let t = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
        t.lines().find_map(|l| l.strip_prefix("AnonHugePages:"))?.split_whitespace().next()?.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::AnonHugeSlab;

    #[test]
    fn zero_len_slab_is_64b_aligned() {
        let mut s = AnonHugeSlab::new(0).expect("zero slab");
        assert!(s.is_empty());
        assert_eq!(s.len(), 0);
        assert!(s.as_slice().is_empty());
        assert!(s.as_mut_slice().is_empty());
        assert_eq!((s.as_slice().as_ptr() as usize) % 64, 0);
        assert_eq!(s.as_aligned_slice::<u64>(), Some(&[][..]));
    }

    #[test]
    fn aligned_slice_and_read_write() {
        let unaligned = AnonHugeSlab::new(4100).expect("unaligned u64 slab");
        assert_eq!((unaligned.as_slice().as_ptr() as usize) % 4096, 0);
        assert!(unaligned.as_aligned_slice::<u64>().is_none());

        let mut slab = AnonHugeSlab::new(4096).expect("4k slab");
        let bytes = slab.as_mut_slice();
        for (i, chunk) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            chunk.copy_from_slice(&(i as u64 * 0x101).to_le_bytes());
        }
        let u64s = slab.as_aligned_slice::<u64>().expect("aligned u64 slice");
        assert_eq!(u64s.len(), 512);
        assert_eq!(u64s[7], 7 * 0x101);
        assert_eq!(u64s[511], 511 * 0x101);
    }

    #[test]
    fn large_slab_faults_cleanly() {
        let mut slab = AnonHugeSlab::new(4 * 1024 * 1024).expect("4MiB slab");
        let buf = slab.as_mut_slice();
        for i in (0..buf.len()).step_by(4096) {
            buf[i] = 0xA5;
        }
        assert_eq!(buf[0], 0xA5);
        assert_eq!(buf[4 * 1024 * 1024 - 4096], 0xA5);
        assert!(AnonHugeSlab::anon_huge_pages_kib().is_some());
    }

    #[test]
    fn aligned_slab_64b_and_typed_subslice_projection() {
        let empty = super::AlignedSlab::new(0).expect("empty aligned slab");
        assert!(empty.is_empty());
        assert_eq!((empty.as_slice().as_ptr() as usize) % 64, 0);
        assert_eq!(empty.as_slice_at::<u64>(0, 0), Some(&[][..]));

        let mut slab = super::AlignedSlab::new(192).expect("192B slab");
        assert_eq!((slab.as_slice().as_ptr() as usize) % 64, 0);
        let dst = slab.as_mut_slice();
        dst[0..8].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        dst[64..68].copy_from_slice(&42u32.to_le_bytes());
        dst[68..72].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(
            slab.as_slice_at::<u64>(0, 8),
            Some(&[0x1122_3344_5566_7788u64][..])
        );
        assert_eq!(
            slab.as_slice_at::<[u32; 2]>(64, 8),
            Some(&[[42u32, 99u32]][..])
        );
        assert!(slab.as_slice_at::<u64>(1, 8).is_none());
        assert!(slab.as_slice_at::<u64>(192, 8).is_none());
    }
}
