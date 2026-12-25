#[rustfmt::skip]
use std::{ffi::CStr, fmt, fs::{File, OpenOptions}, io::{self, Write}, os::fd::{AsRawFd, RawFd}, os::unix::fs::OpenOptionsExt, path::Path, sync::atomic::{AtomicU32, AtomicU64, Ordering}, time::{Duration, Instant}};

use crate::{
    mmap_ro::{MmapAdvice, SealedMmapRo},
    sys::{self, RawMap},
};

const RING_MAGIC: u64 = 0x4E52_4D33_5348_4D31;
const HDR_PAGE: usize = 4096;

pub struct ShmEpochPage(RawMap, File, bool);

#[rustfmt::skip]
impl ShmEpochPage {
    pub fn new_memfd() -> io::Result<Self> { Self::from_file(sys::memfd(c"norma-epoch", 1)?) }

    pub fn open_file(path: &Path) -> io::Result<Self> {
        let mut o = OpenOptions::new();
        o.read(true).write(true).create(true).mode(0o600);
        Self::from_file(o.open(path)?)
    }

    pub fn from_file(file: File) -> io::Result<Self> {
        if file.metadata()?.len() < HDR_PAGE as u64 { file.set_len(HDR_PAGE as u64)?; }
        // SAFETY: file has length >= 4096 and is opened rw; PROT_READ|PROT_WRITE=3, MAP_SHARED=1.
        Ok(Self(unsafe { RawMap::map(HDR_PAGE, 3, 1, file.as_raw_fd(), 0)? }, file, true))
    }

    pub fn from_file_ro(file: File) -> io::Result<Self> {
        if file.metadata()?.len() < HDR_PAGE as u64 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        // SAFETY: file has length >= 4096 and is opened readable; PROT_READ=1, MAP_SHARED=1.
        Ok(Self(unsafe { RawMap::map(HDR_PAGE, 1, 1, file.as_raw_fd(), 0)? }, file, false))
    }

    fn words(&self) -> &[AtomicU64; 2] {
        // SAFETY: map.0 points to an aligned 4096-byte page valid for &self.
        unsafe { &*self.0.0.as_ptr().cast::<[AtomicU64; 2]>() }
    }
    pub fn load_epoch(&self) -> u64 { self.words()[0].load(Ordering::Acquire) }
    pub fn store_epoch(&self, ep: u64) { if self.2 { self.words()[0].store(ep, Ordering::Release); } }
    pub fn fetch_add_epoch(&self) -> u64 { if self.2 { self.words()[0].fetch_add(1, Ordering::AcqRel) + 1 } else { self.load_epoch() } }
    pub fn load_writer_id(&self) -> u64 { self.words()[1].load(Ordering::Acquire) }
    pub fn store_writer_id(&self, id: u64) { if self.2 { self.words()[1].store(id, Ordering::Release); } }
    pub fn as_raw_fd(&self) -> RawFd { self.1.as_raw_fd() }
}

pub struct SealedMemfdRo(File, usize);

#[rustfmt::skip]
impl SealedMemfdRo {
    pub fn create(name: &CStr, data: &[u8]) -> io::Result<Self> {
        let mut f = sys::memfd(name, 3)?;
        f.write_all(data)?;
        let fd = f.as_raw_fd() as i64;
        // SAFETY: f is an open memfd with MFD_ALLOW_SEALING; F_ADD_SEALS(1033) applies all seals(15).
        sys::sc(unsafe { sys::syscall(72, fd, 1033, 15) })?;
        Ok(Self(f, data.len()))
    }
    pub fn as_raw_fd(&self) -> RawFd { self.0.as_raw_fd() }
    pub fn len(&self) -> usize { self.1 }
    pub fn is_empty(&self) -> bool { self.1 == 0 }
    pub fn map_ro(&self) -> io::Result<SealedMmapRo> { SealedMmapRo::from_file(self.0.try_clone()?, MmapAdvice::Sequential) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShmError {
    FrameTooLarge,
    BufferTooSmall(usize),
    CorruptFrame,
}

impl fmt::Display for ShmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ShmError {}

#[repr(C)]
struct RingHeader([AtomicU64; 24], AtomicU32);

pub struct ShmRingAdaptive(RawMap, usize, File);

#[rustfmt::skip]
impl ShmRingAdaptive {
    pub fn create_memfd(capacity: usize) -> io::Result<Self> {
        Self::init_file(sys::memfd(c"norma-shm", 1)?, capacity)
    }

    pub fn open_file(path: &Path, capacity: usize) -> io::Result<Self> {
        let mut o = OpenOptions::new();
        o.read(true).write(true).create(true).mode(0o600);
        let f = o.open(path)?;
        if f.metadata()?.len() == 0 { Self::init_file(f, capacity) } else { Self::from_file(f) }
    }

    fn init_file(f: File, capacity: usize) -> io::Result<Self> {
        if capacity < 64 || !capacity.is_power_of_two() { return Err(io::ErrorKind::InvalidInput.into()); }
        let total = HDR_PAGE + capacity;
        f.set_len(total as u64)?;
        // SAFETY: f is an open file sized to total; PROT_READ|PROT_WRITE=3, MAP_SHARED=1.
        let map = unsafe { RawMap::map(total, 3, 1, f.as_raw_fd(), 0)? };
        // SAFETY: map.0 points to zeroed 4096-byte aligned RingHeader before sharing.
        unsafe { let h = &*map.0.as_ptr().cast::<RingHeader>(); h.0[0].store(RING_MAGIC, Ordering::Relaxed); h.0[1].store(capacity as u64, Ordering::Release); }
        Ok(Self(map, capacity, f))
    }

    pub fn from_file(file: File) -> io::Result<Self> {
        let len = usize::try_from(file.metadata()?.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        if len < HDR_PAGE + 64 { return Err(io::ErrorKind::InvalidData.into()); }
        // SAFETY: file is an open rw file of length len; PROT_READ|PROT_WRITE=3, MAP_SHARED=1.
        let map = unsafe { RawMap::map(len, 3, 1, file.as_raw_fd(), 0)? };
        // SAFETY: map.0 points to at least HDR_PAGE + 64 mapped bytes.
        let (magic, cap) = unsafe { let h = &*map.0.as_ptr().cast::<RingHeader>(); (h.0[0].load(Ordering::Acquire), h.0[1].load(Ordering::Acquire) as usize) };
        if magic != RING_MAGIC || cap < 64 || !cap.is_power_of_two() || len < HDR_PAGE + cap {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(map, cap, file))
    }

    pub fn as_raw_fd(&self) -> RawFd { self.2.as_raw_fd() }
    pub fn capacity(&self) -> usize { self.1 }
    fn hdr(&self) -> &RingHeader {
        // SAFETY: map.0 points to aligned RingHeader for &self.
        unsafe { &*self.0.0.as_ptr().cast::<RingHeader>() }
    }

    fn copy_ring(&self, off: u64, buf: *mut u8, len: usize, to: bool) {
        if len == 0 { return; }
        let s = (off as usize) & (self.1 - 1);
        let f = len.min(self.1 - s);
        // SAFETY: data base + s..s+f and 0..len-f lie inside mapped ring; buf is private valid memory.
        unsafe {
            let b = self.0.0.as_ptr().add(HDR_PAGE);
            if to { std::ptr::copy_nonoverlapping(buf, b.add(s), f); std::ptr::copy_nonoverlapping(buf.add(f), b, len - f); }
            else { std::ptr::copy_nonoverlapping(b.add(s), buf, f); std::ptr::copy_nonoverlapping(b, buf.add(f), len - f); }
        }
    }

    fn push_inner(&self, data: &[u8], ord: Ordering) -> Result<bool, ShmError> {
        let pad = data.len().checked_add(11).map(|v| v & !7).ok_or(ShmError::FrameTooLarge)?;
        let (t, h) = (self.hdr().0[8].load(Ordering::Relaxed), self.hdr().0[16].load(Ordering::Acquire));
        let used = t.wrapping_sub(h);
        if pad > self.1 { return Err(ShmError::FrameTooLarge); }
        if used > self.1 as u64 { return Err(ShmError::CorruptFrame); }
        if (self.1 as u64 - used) < pad as u64 { return Ok(false); }
        self.copy_ring(t, (data.len() as u32).to_le_bytes().as_mut_ptr(), 4, true);
        self.copy_ring(t.wrapping_add(4), data.as_ptr().cast_mut(), data.len(), true);
        self.hdr().0[8].store(t.wrapping_add(pad as u64), ord);
        Ok(true)
    }

    pub fn try_push(&self, data: &[u8]) -> Result<bool, ShmError> { self.push_inner(data, Ordering::Release) }

    pub fn push_and_wake(&self, data: &[u8]) -> Result<bool, ShmError> {
        let ok = self.push_inner(data, Ordering::SeqCst)?;
        if ok && self.hdr().1.load(Ordering::SeqCst) != 0 && self.hdr().1.swap(0, Ordering::SeqCst) == 1 {
            let addr = (&raw const self.hdr().1) as i64;
            // SAFETY: futex word (hdr.1) is an aligned AtomicU32 inside mapped SHM.
            unsafe { let _ = sys::syscall(202, addr, 1, 1, 0, 0, 0); }
        }
        Ok(ok)
    }

    fn pop_inner(&self, dst: &mut [u8], ord: Ordering) -> Result<Option<usize>, ShmError> {
        let (t, h) = (self.hdr().0[8].load(ord), self.hdr().0[16].load(Ordering::Relaxed));
        let avail = t.wrapping_sub(h);
        if avail == 0 { return Ok(None); }
        if avail > self.1 as u64 || avail < 8 { return Err(ShmError::CorruptFrame); }
        let mut hdr = [0u8; 4];
        self.copy_ring(h, hdr.as_mut_ptr(), 4, false);
        let len = u32::from_le_bytes(hdr) as usize;
        let pad = len.checked_add(11).map(|v| v & !7).ok_or(ShmError::CorruptFrame)?;
        if pad as u64 > avail { return Err(ShmError::CorruptFrame); }
        let Some(slice) = dst.get_mut(..len) else { return Err(ShmError::BufferTooSmall(len)); };
        self.copy_ring(h.wrapping_add(4), slice.as_mut_ptr(), len, false);
        self.hdr().0[16].store(h.wrapping_add(pad as u64), Ordering::Release);
        Ok(Some(len))
    }

    pub fn try_pop_copy(&self, dst: &mut [u8]) -> Result<Option<usize>, ShmError> { self.pop_inner(dst, Ordering::Acquire) }

    pub fn pop_adaptive(&self, dst: &mut [u8], spin_us: u32, timeout_ms: Option<u32>) -> Result<Option<usize>, ShmError> {
        if let Some(n) = self.try_pop_copy(dst)? { return Ok(Some(n)); }
        let (spin, t0, mut k) = (Duration::from_micros(spin_us.clamp(20, 50) as u64), Instant::now(), 0u32);
        while (k & 63) != 0 || t0.elapsed() < spin {
            std::hint::spin_loop();
            if let Some(n) = self.try_pop_copy(dst)? { return Ok(Some(n)); }
            k = k.wrapping_add(1);
        }
        let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms as u64));
        loop {
            self.hdr().1.store(1, Ordering::SeqCst);
            if let Some(n) = self.pop_inner(dst, Ordering::SeqCst)? { self.hdr().1.store(0, Ordering::Release); return Ok(Some(n)); }
            let ts;
            let tsp = if let Some(d) = deadline {
                let rem = d.saturating_duration_since(Instant::now());
                if rem.is_zero() { self.hdr().1.store(0, Ordering::Release); return Ok(None); }
                ts = [rem.as_secs() as i64, rem.subsec_nanos() as i64];
                ts.as_ptr() as i64
            } else { 0 };
            let addr = (&raw const self.hdr().1) as i64;
            // SAFETY: futex word (hdr.1) is an aligned AtomicU32 in mapped SHM; tsp is valid or null.
            let r = unsafe { sys::syscall(202, addr, 0, 1, tsp, 0, 0) };
            self.hdr().1.store(0, Ordering::Release);
            if let Some(n) = self.try_pop_copy(dst)? { return Ok(Some(n)); }
            if r < 0 && io::Error::last_os_error().raw_os_error() == Some(110) { return Ok(None); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RING_MAGIC, RingHeader, SealedMemfdRo, ShmEpochPage, ShmError, ShmRingAdaptive};
    use std::io::Write;
    use std::os::fd::FromRawFd;
    use std::sync::{Arc, atomic::Ordering};

    #[test]
    fn sealed_memfd_enforces_write_seal() {
        let sealed =
            SealedMemfdRo::create(c"norma-seal-test", b"immutable-nmkp-bytes").expect("create");
        let ro = sealed.map_ro().expect("map_ro");
        assert_eq!(ro.as_slice(), b"immutable-nmkp-bytes");
        // SAFETY: Duping sealed fd into an owned File strictly to verify write seal rejection.
        let dup_fd = unsafe { crate::sys::syscall(32, sealed.as_raw_fd() as i64) };
        assert!(dup_fd >= 0);
        // SAFETY: dup_fd >= 0 is owned by this test File.
        let mut f = unsafe { std::fs::File::from_raw_fd(dup_fd as i32) };
        assert!(f.write_all(b"x").is_err());
        assert!(f.set_len(1).is_err());
    }

    #[test]
    fn epoch_page_multithread_acquire_release() {
        let page = Arc::new(ShmEpochPage::new_memfd().expect("epoch memfd"));
        page.store_writer_id(42);
        assert_eq!(page.load_writer_id(), 42);
        let p2 = Arc::clone(&page);
        let h = std::thread::spawn(move || {
            for i in 1..=2000u64 {
                p2.store_epoch(i);
            }
        });
        let mut prev = 0u64;
        while prev < 2000 {
            let cur = page.load_epoch();
            assert!(cur >= prev);
            prev = cur;
        }
        h.join().expect("join");
        assert_eq!(page.fetch_add_epoch(), 2001);
    }

    #[test]
    fn shm_ring_spsc_wrap_futex_and_toctou() {
        let ring = Arc::new(ShmRingAdaptive::create_memfd(256).expect("create ring"));
        assert_eq!(ring.capacity(), 256);
        let mut tmp = [0u8; 32];
        assert_eq!(ring.try_pop_copy(&mut tmp), Ok(None));
        assert_eq!(ring.try_push(&[0u8; 300]), Err(ShmError::FrameTooLarge));

        assert_eq!(ring.try_push(b"0123456789abcdef"), Ok(true));
        let mut tiny = [0u8; 4];
        assert_eq!(
            ring.try_pop_copy(&mut tiny),
            Err(ShmError::BufferTooSmall(16))
        );
        assert_eq!(ring.try_pop_copy(&mut tmp), Ok(Some(16)));
        assert_eq!(&tmp[..16], b"0123456789abcdef");

        assert_eq!(ring.try_push(b""), Ok(true));
        assert_eq!(ring.try_pop_copy(&mut tmp), Ok(Some(0)));
        assert_eq!(ring.try_push(b"x"), Ok(true));
        assert_eq!(ring.try_pop_copy(&mut tmp), Ok(Some(1)));
        assert_eq!(&tmp[..1], b"x");

        let prod = Arc::clone(&ring);
        let cons = Arc::clone(&ring);
        let t_prod = std::thread::spawn(move || {
            for seq in 0..3000u32 {
                let len = ((seq as usize * 13) % 73) + 4;
                let mut msg = vec![(seq & 0xFF) as u8; len];
                msg[0..4].copy_from_slice(&seq.to_le_bytes());
                if len >= 8 {
                    msg[4..8].copy_from_slice(&seq.to_be_bytes());
                }
                while !prod.push_and_wake(&msg).expect("push") {
                    std::thread::yield_now();
                }
            }
        });
        let t_cons = std::thread::spawn(move || {
            let mut dst = [0u8; 128];
            for seq in 0..3000u32 {
                let n = cons
                    .pop_adaptive(&mut dst, 25, Some(2000))
                    .expect("pop")
                    .expect("expected frame");
                assert_eq!(u32::from_le_bytes(dst[0..4].try_into().expect("4")), seq);
                assert_eq!(n, ((seq as usize * 13) % 73) + 4);
            }
        });
        t_prod.join().expect("prod");
        t_cons.join().expect("cons");

        let waiter = Arc::clone(&ring);
        let waker = Arc::clone(&ring);
        let tw = std::thread::spawn(move || {
            let mut dst = [0u8; 64];
            let n = waiter
                .pop_adaptive(&mut dst, 20, Some(2000))
                .expect("wait")
                .expect("wake");
            assert_eq!(&dst[..n], b"after-futex-sleep");
        });
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(waker.push_and_wake(b"after-futex-sleep"), Ok(true));
        tw.join().expect("tw");

        let mut timeout_buf = [0u8; 16];
        assert_eq!(ring.pop_adaptive(&mut timeout_buf, 20, Some(5)), Ok(None));

        let bad = ShmRingAdaptive::create_memfd(64).expect("toctou ring");
        assert_eq!(bad.try_push(b"good-data"), Ok(true));
        let mut out = [0u8; 32];
        assert_eq!(bad.try_pop_copy(&mut out), Ok(Some(9)));
        assert_eq!(&out[..9], b"good-data");
        bad.hdr().0[0].store(RING_MAGIC, Ordering::Relaxed);
        bad.hdr().0[8].store(1000, Ordering::Release);
        bad.hdr().0[16].store(0, Ordering::Release);
        assert_eq!(bad.try_pop_copy(&mut out), Err(ShmError::CorruptFrame));
        bad.hdr().0[8].store(16, Ordering::Release);
        let mut corrupt_len = u32::MAX.to_le_bytes();
        bad.copy_ring(0, corrupt_len.as_mut_ptr(), 4, true);
        assert_eq!(bad.try_pop_copy(&mut out), Err(ShmError::CorruptFrame));
        let _ = std::mem::size_of::<RingHeader>();
    }
}
