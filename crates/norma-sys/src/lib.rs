#![deny(unsafe_op_in_unsafe_fn)]

pub mod mmap_ro;
pub mod shm;
pub mod simd;
pub mod slab;
pub mod uring;

/// Returns the effective user ID of the current process via POSIX `geteuid(2)`.
#[must_use]
pub fn current_euid() -> u32 {
    // SAFETY: POSIX `geteuid(2)` takes no arguments, has no preconditions, never fails,
    // and returns the process effective UID (`uid_t`, which is `u32` on Unix targets).
    unsafe { sys::geteuid() }
}

#[rustfmt::skip]
pub(crate) mod sys {
    use std::{ffi::{CStr, c_void}, fs::File, io, os::fd::{FromRawFd, RawFd}, ptr::NonNull};

    #[repr(align(64))]
    struct Align64([u8; 64]);
    static EMPTY64: Align64 = Align64([0; 64]);

    pub(crate) fn empty64_ptr() -> NonNull<u8> { NonNull::from(&EMPTY64.0).cast() }

    // SAFETY-FFI: Standard POSIX/Linux C ABI symbols; errno-reporting syscalls never unwind.
    unsafe extern "C" {
        pub(crate) fn syscall(n: i64, ...) -> i64;
        pub(crate) fn mmap(a: *mut c_void, l: usize, p: i32, f: i32, fd: i32, o: i64) -> *mut c_void;
        pub(crate) fn munmap(a: *mut c_void, l: usize) -> i32;
        pub(crate) fn madvise(a: *mut c_void, l: usize, adv: i32) -> i32;
        pub(crate) fn pread(fd: i32, b: *mut c_void, c: usize, o: i64) -> isize;
        pub(crate) fn geteuid() -> u32;
    }

    pub(crate) struct RawMap(pub(crate) NonNull<u8>, pub(crate) usize);
    // SAFETY: RawMap exclusively owns its virtual memory mapping.
    unsafe impl Send for RawMap {}
    // SAFETY: Callers uphold Rust aliasing or atomic synchronization rules over mapped bytes.
    unsafe impl Sync for RawMap {}

    impl RawMap {
        pub(crate) unsafe fn map(l: usize, p: i32, f: i32, fd: RawFd, o: i64) -> io::Result<Self> {
            if l == 0 { return Ok(Self(NonNull::from(&EMPTY64.0).cast(), 0)); }
            // SAFETY: Caller guarantees valid fd/off/prot/flags for non-zero mmap.
            let ptr = unsafe { mmap(std::ptr::null_mut(), l, p, f, fd, o) };
            if ptr == usize::MAX as *mut c_void || ptr.is_null() { return Err(io::Error::last_os_error()); }
            Ok(Self(NonNull::new(ptr.cast()).ok_or_else(|| io::Error::other("null"))?, l))
        }
    }

    impl Drop for RawMap {
        fn drop(&mut self) {
            // SAFETY: ptr and len match the exact mmap region created in RawMap::map.
            if self.1 > 0 { unsafe { let _ = munmap(self.0.as_ptr().cast(), self.1); } }
        }
    }

    pub(crate) fn sc(r: i64) -> io::Result<i64> {
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
    }

    pub(crate) fn memfd(name: &CStr, flags: u32) -> io::Result<File> {
        // SAFETY: name is a valid NUL-terminated CStr for SYS_memfd_create (319).
        let fd = sc(unsafe { syscall(319, name.as_ptr() as i64, flags as i64) })?;
        // SAFETY: fd >= 0 is a newly created memfd owned by File.
        Ok(unsafe { File::from_raw_fd(fd as RawFd) })
    }
}

#[cfg(test)]
mod tests {
    use super::current_euid;
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    #[test]
    fn current_euid_matches_new_file_owner_and_id_cmd() {
        let uid = current_euid();
        assert_eq!(uid, current_euid());

        let path = std::env::temp_dir().join(format!("norma_sys_euid_{}.tmp", std::process::id()));
        std::fs::File::create(&path).expect("create temp file for euid check");
        let file_uid = std::fs::metadata(&path)
            .expect("stat temp file for euid check")
            .uid();
        let _ = std::fs::remove_file(&path);
        assert_eq!(uid, file_uid);

        let out = Command::new("id")
            .arg("-u")
            .output()
            .expect("run `id -u` for euid check");
        assert!(out.status.success());
        let id_uid: u32 = String::from_utf8(out.stdout)
            .expect("valid UTF-8 from `id -u`")
            .trim()
            .parse()
            .expect("parse UID from `id -u`");
        assert_eq!(uid, id_uid);
    }
}
