#[rustfmt::skip]
use std::{ffi::OsStr, io, os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd}, sync::atomic::{AtomicU32, Ordering}};

use crate::sys::{self, RawMap};

pub struct ReadReq<'a> {
    pub offset: u64,
    pub buf: &'a mut [u8],
}

#[rustfmt::skip]
struct RingInner {
    maps: (RawMap, Option<RawMap>, RawMap), cq_ptr: *mut u8,
    p: [u32; 30], masks: (u32, u32), sqpoll: bool, fd: OwnedFd,
}

// SAFETY: RingInner owns its io_uring fd and RawMaps exclusively; &mut IoUringPool serializes access.
unsafe impl Send for RingInner {}

#[rustfmt::skip]
impl RingInner {
    fn sq(&self, i: usize) -> &AtomicU32 {
        // SAFETY: p[10+i] points to an aligned AtomicU32 field inside mapped SQ ring.
        unsafe { &*self.maps.0.0.as_ptr().add(self.p[10 + i] as usize).cast() }
    }
    fn cq(&self, i: usize) -> &AtomicU32 {
        // SAFETY: p[20+i] points to an aligned AtomicU32 field inside mapped CQ ring.
        unsafe { &*self.cq_ptr.add(self.p[20 + i] as usize).cast() }
    }
}

pub struct IoUringPool {
    ring: Option<RingInner>,
    depth: u32,
}

#[rustfmt::skip]
impl IoUringPool {
    pub fn new(depth: u32, sqpoll: bool) -> Self {
        let d = depth.clamp(1, 64);
        // The syscall numbers below belong to Linux. Other hosts use pread.
        if !cfg!(target_os = "linux") || std::env::var_os("NORMA_DISABLE_URING").as_deref() == Some(OsStr::new("1")) {
            return Self { ring: None, depth: d };
        }
        let ring = Self::setup(d, sqpoll)
            .or_else(|_| if sqpoll { Self::setup(d, false) } else { Err(io::ErrorKind::Unsupported.into()) });
        Self { ring: ring.ok(), depth: d }
    }

    pub fn is_uring_active(&self) -> bool { self.ring.is_some() }

    pub fn register_files(&self, fds: &[RawFd]) -> io::Result<()> {
        let Some(r) = &self.ring else { return Ok(()); };
        // SAFETY: fds pointer and count are valid for SYS_io_uring_register (427, IORING_REGISTER_FILES=2).
        sys::sc(unsafe { sys::syscall(427, r.fd.as_raw_fd() as i64, 2i64, fds.as_ptr() as i64, fds.len() as i64) })?;
        Ok(())
    }

    pub fn unregister_files(&self) -> io::Result<()> {
        let Some(r) = &self.ring else { return Ok(()); };
        // SAFETY: Valid io_uring fd with IORING_UNREGISTER_FILES (3).
        sys::sc(unsafe { sys::syscall(427, r.fd.as_raw_fd() as i64, 3i64, 0i64, 0i64) })?;
        Ok(())
    }

    fn setup(depth: u32, sqpoll: bool) -> io::Result<RingInner> {
        let mut p = [0u32; 30];
        if sqpoll { (p[2], p[4]) = (2, 1000); }
        // SAFETY: p is a valid 120-byte io_uring_params buffer for SYS_io_uring_setup (425).
        let raw = sys::sc(unsafe { sys::syscall(425, depth as i64, p.as_mut_ptr() as i64) })?;
        // SAFETY: raw >= 0 is a newly created io_uring fd owned exclusively here.
        let fd = unsafe { OwnedFd::from_raw_fd(raw as RawFd) };
        let (sq_sz, cq_sz, single) = (p[16] as usize + p[0] as usize * 4, p[25] as usize + p[1] as usize * 16, p[5] & 1 != 0);
        let rfd = fd.as_raw_fd();
        // SAFETY: rfd is a valid io_uring fd; PROT_READ|PROT_WRITE=3, MAP_SHARED=1.
        let sq = unsafe { RawMap::map(if single { sq_sz.max(cq_sz) } else { sq_sz }, 3, 1, rfd, 0)? };
        // SAFETY: Mapping CQ ring at IORING_OFF_CQ_RING (0x8000000) when single_mmap is absent.
        let cq = if single { None } else { Some(unsafe { RawMap::map(cq_sz, 3, 1, rfd, 0x800_0000)? }) };
        let cq_ptr = cq.as_ref().map_or(sq.0.as_ptr(), |m| m.0.as_ptr());
        // SAFETY: Mapping SQEs at IORING_OFF_SQES (0x10000000).
        let sqes = unsafe { RawMap::map(p[0] as usize * 64, 3, 1, rfd, 0x1000_0000)? };
        // SAFETY: ring_mask offsets p[12] and p[22] lie inside mapped SQ and CQ rings.
        let masks = unsafe { (*sq.0.as_ptr().add(p[12] as usize).cast(), *cq_ptr.add(p[22] as usize).cast()) };
        Ok(RingInner { maps: (sq, cq, sqes), cq_ptr, p, masks, sqpoll, fd })
    }

    pub fn read_batch(&mut self, fd: RawFd, reqs: &mut [ReadReq<'_>]) -> io::Result<()> {
        if reqs.is_empty() { return Ok(()); }
        let Some(ring) = &mut self.ring else { return pread_batch(fd, reqs); };
        for c in reqs.chunks_mut((ring.p[0] as usize).min(self.depth as usize).max(1)) { submit_chunk(ring, fd, c)?; }
        Ok(())
    }
}

#[rustfmt::skip]
fn reap(r: &RingInner, chunk: &[ReadReq<'_>], reaped: &mut u32, err: &mut Option<io::Error>) {
    let (mut head, tail) = (r.cq(0).load(Ordering::Relaxed), r.cq(1).load(Ordering::Acquire));
    // SAFETY: p[25] is CQEs array offset inside cq_ptr.
    let cqes = unsafe { r.cq_ptr.add(r.p[25] as usize).cast::<[u64; 2]>() };
    while head != tail {
        // SAFETY: Masked index lies within mapped CQEs ring.
        let c = unsafe { *cqes.add((head & r.masks.1) as usize) };
        let res = c[1] as i32;
        if res < 0 { err.get_or_insert_with(|| io::Error::from_raw_os_error(-res)); }
        else if let Some(req) = chunk.get(c[0] as usize) && (res as usize) < req.buf.len() {
            err.get_or_insert_with(|| io::ErrorKind::UnexpectedEof.into());
        }
        head = head.wrapping_add(1);
        *reaped = reaped.wrapping_add(1);
    }
    r.cq(0).store(head, Ordering::Release);
}

#[rustfmt::skip]
fn submit_chunk(r: &mut RingInner, fd: RawFd, chunk: &mut [ReadReq<'_>]) -> io::Result<()> {
    if chunk.iter().any(|req| u32::try_from(req.buf.len()).is_err()) { return Err(io::ErrorKind::InvalidInput.into()); }
    let (n, sq_t, sq_h0) = (chunk.len() as u32, r.sq(1).load(Ordering::Relaxed), r.sq(0).load(Ordering::Acquire));
    // SAFETY: p[16] is SQ array offset within sq_map.
    let arr = unsafe { r.maps.0.0.as_ptr().add(r.p[16] as usize).cast::<u32>() };
    let sqes = r.maps.2.0.as_ptr().cast::<[u64; 8]>();
    let op_fd = 22 | ((fd as u32 as u64) << 32);
    for (i, req) in chunk.iter_mut().enumerate() {
        let idx = (sq_t.wrapping_add(i as u32) & r.masks.0) as usize;
        let sqe = [op_fd, req.offset, req.buf.as_mut_ptr() as u64, req.buf.len() as u64, i as u64, 0, 0, 0];
        // SAFETY: idx is masked by sq_mask within sqes and arr.
        unsafe { *sqes.add(idx) = sqe; *arr.add(idx) = idx as u32; }
    }
    r.sq(1).store(sq_t.wrapping_add(n), Ordering::Release);
    let (mut sub, mut reaped, mut err, rfd) = (0u32, 0u32, None::<io::Error>, r.fd.as_raw_fd() as i64);
    while sub < n || reaped < sub {
        let to_sub = if err.is_some() { 0 } else { n - sub };
        let min_c = (if to_sub > 0 { n } else { sub } - reaped) as i64;
        let flags = 1i64 | if r.sqpoll && to_sub > 0 && (r.sq(4).load(Ordering::Acquire) & 1) != 0 { 2 } else { 0 };
        // SAFETY: Ring and caller chunk buffers remain valid until all submitted CQEs are drained.
        let rc = unsafe { sys::syscall(426, rfd, to_sub as i64, min_c, flags, 0, 0) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if matches!(e.raw_os_error(), Some(4 | 11 | 16)) { std::hint::spin_loop(); }
            else if err.is_none() { err = Some(e); } else { break; }
        } else if to_sub > 0 { sub = sub.saturating_add(rc as u32).min(n); }
        if r.sqpoll { sub = sub.max(r.sq(0).load(Ordering::Acquire).wrapping_sub(sq_h0).min(n)); }
        reap(r, chunk, &mut reaped, &mut err);
        if err.is_some() && reaped >= sub { break; }
    }
    err.map_or(Ok(()), Err)
}

#[rustfmt::skip]
fn pread_batch(fd: RawFd, reqs: &mut [ReadReq<'_>]) -> io::Result<()> {
    for req in reqs {
        let mut done = 0usize;
        while let Some(rest) = req.buf.get_mut(done..) {
            if rest.is_empty() { break; }
            let off = i64::try_from(req.offset + done as u64).map_err(|_| io::ErrorKind::InvalidInput)?;
            // SAFETY: fd is caller-owned and rest is a valid exclusive mutable slice.
            let n = unsafe { sys::pread(fd, rest.as_mut_ptr().cast(), rest.len(), off) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(4) { continue; }
                return Err(e);
            }
            if n == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            done += n as usize;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{IoUringPool, ReadReq, pread_batch};
    use std::io::Write;
    use std::os::fd::AsRawFd;

    fn make_test_file(name: &str, size: usize) -> (std::path::PathBuf, Vec<u8>) {
        let path =
            std::env::temp_dir().join(format!("norma_uring_{}_{}.bin", std::process::id(), name));
        let data: Vec<u8> = (0..size)
            .map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8)
            .collect();
        let mut f = std::fs::File::create(&path).expect("create test file");
        f.write_all(&data).expect("write test file");
        f.sync_all().expect("sync");
        (path, data)
    }

    #[test]
    fn uring_sqpoll_and_fallback_read_batch() {
        let (path, expected) = make_test_file("rw", 128 * 1024);
        let file = std::fs::File::open(&path).expect("open");
        let fd = file.as_raw_fd();

        for sqpoll in [false, true] {
            let mut pool = IoUringPool::new(16, sqpoll);
            // Keep native Linux verification strict. An explicit portable run
            // must exercise the same requests through the public pread path.
            let native = cfg!(target_os = "linux")
                && std::env::var_os("NORMA_DISABLE_URING").as_deref()
                    != Some(std::ffi::OsStr::new("1"));
            assert_eq!(
                pool.is_uring_active(),
                native,
                "unexpected I/O backend (sqpoll={sqpoll})"
            );
            assert!(pool.register_files(&[fd]).is_ok());
            assert!(pool.unregister_files().is_ok());

            let mut bufs = vec![vec![0u8; 512]; 40];
            let mut reqs: Vec<ReadReq<'_>> = bufs
                .iter_mut()
                .enumerate()
                .map(|(i, b)| ReadReq {
                    offset: (i * 1024) as u64,
                    buf: b.as_mut_slice(),
                })
                .collect();
            pool.read_batch(fd, &mut reqs).expect("read_batch");
            for (i, b) in bufs.iter().enumerate() {
                assert_eq!(b.as_slice(), &expected[i * 1024..i * 1024 + 512]);
            }
        }

        let mut fb_bufs = vec![vec![0u8; 1024]; 4];
        let mut fb_reqs: Vec<ReadReq<'_>> = fb_bufs
            .iter_mut()
            .enumerate()
            .map(|(i, b)| ReadReq {
                offset: (i * 4096) as u64,
                buf: b.as_mut_slice(),
            })
            .collect();
        pread_batch(fd, &mut fb_reqs).expect("pread fallback");
        for (i, b) in fb_bufs.iter().enumerate() {
            assert_eq!(b.as_slice(), &expected[i * 4096..i * 4096 + 1024]);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn forced_cqe_drain_on_error_leaves_pool_clean() {
        let (path, expected) = make_test_file("drain", 8192);
        let file = std::fs::File::open(&path).expect("open");
        let fd = file.as_raw_fd();
        let mut pool = IoUringPool::new(16, false);

        let mut bad_bufs = vec![vec![0u8; 64]; 8];
        let mut bad_reqs: Vec<ReadReq<'_>> = bad_bufs
            .iter_mut()
            .enumerate()
            .map(|(i, b)| ReadReq {
                offset: (i * 64) as u64,
                buf: b.as_mut_slice(),
            })
            .collect();
        assert!(pool.read_batch(-1, &mut bad_reqs).is_err());

        let mut b0 = vec![0u8; 128];
        let mut b1 = vec![0u8; 128];
        let mut mixed = [
            ReadReq {
                offset: 0,
                buf: &mut b0,
            },
            ReadReq {
                offset: 16384,
                buf: &mut b1,
            },
        ];
        assert!(pool.read_batch(fd, &mut mixed).is_err());
        assert_eq!(&b0[..], &expected[..128]);

        let mut ok_buf = vec![0u8; 256];
        pool.read_batch(
            fd,
            &mut [ReadReq {
                offset: 512,
                buf: &mut ok_buf,
            }],
        )
        .expect("reuse after drain");
        assert_eq!(&ok_buf[..], &expected[512..768]);
        let _ = std::fs::remove_file(&path);
    }
}
