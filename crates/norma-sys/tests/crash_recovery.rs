use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use norma_sys::shm::{ShmEpochPage, ShmRingAdaptive};
use norma_sys::uring::{IoUringPool, ReadReq};

struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn make_frame(iter: u32, seq: u32) -> [u8; 64] {
    let mut frame = [0u8; 64];
    frame[0..4].copy_from_slice(&iter.to_le_bytes());
    frame[4..8].copy_from_slice(&seq.to_le_bytes());
    for (i, slot) in frame[8..56].iter_mut().enumerate() {
        *slot = ((iter as usize + seq as usize + i * 7) & 0xFF) as u8;
    }
    let sum = fnv1a(&frame[0..56]);
    frame[56..64].copy_from_slice(&sum.to_le_bytes());
    frame
}

fn verify_frame(buf: &[u8]) {
    assert_eq!(buf.len(), 64, "unexpected frame length {}", buf.len());
    let expected = fnv1a(&buf[0..56]);
    let got = u64::from_le_bytes(buf[56..64].try_into().expect("8"));
    assert_eq!(got, expected, "corrupt frame observed after SIGKILL");
}

fn drain_valid_frames(ring: &ShmRingAdaptive, dst: &mut [u8]) {
    while let Ok(Some(n)) = ring.try_pop_copy(dst) {
        verify_frame(&dst[..n]);
    }
}

fn run_child(mode: &str, path: &Path, iter: u32) {
    match mode {
        "epoch" => {
            let page = ShmEpochPage::open_file(path).expect("child open epoch");
            page.store_writer_id(u64::from(iter) + 1);
            loop {
                page.fetch_add_epoch();
            }
        }
        "ring" => {
            let ring = ShmRingAdaptive::open_file(path, 4096).expect("child open ring");
            let mut seq = 0u32;
            loop {
                let frame = make_frame(iter, seq);
                match ring.push_and_wake(&frame) {
                    Ok(true) => seq = seq.wrapping_add(1),
                    Ok(false) => std::thread::yield_now(),
                    Err(e) => panic!("child push error: {e}"),
                }
            }
        }
        "uring" => {
            let file = std::fs::File::open(path).expect("child open data");
            let fd = file.as_raw_fd();
            let mut pool = IoUringPool::new(16, iter.is_multiple_of(2));
            let mut buf = [0u8; 4096];
            let mut off = 0u64;
            loop {
                let mut reqs = [ReadReq {
                    offset: off,
                    buf: &mut buf,
                }];
                pool.read_batch(fd, &mut reqs).expect("child uring read");
                off = (off + 4096) % (64 * 1024);
            }
        }
        _ => panic!("unknown mode {mode}"),
    }
}

#[test]
fn child_entrypoint() {
    if let (Ok(mode), Ok(path), Ok(iter_s)) = (
        std::env::var("NORMA_CRASH_MODE"),
        std::env::var("NORMA_CRASH_PATH"),
        std::env::var("NORMA_CRASH_ITER"),
    ) {
        let iter: u32 = iter_s.parse().expect("iter");
        run_child(&mode, Path::new(&path), iter);
    }
}

#[test]
fn sigkill_200_iterations_crash_recovery() {
    if std::env::var_os("NORMA_CRASH_MODE").is_some() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("norma_sys_sigkill_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let _guard = CleanupDir(dir.clone());

    let epoch_path = dir.join("epoch.shm");
    let ring_path = dir.join("ring.shm");
    let data_path = dir.join("data.bin");

    let epoch_page = ShmEpochPage::open_file(&epoch_path).expect("init epoch");
    let ring = ShmRingAdaptive::open_file(&ring_path, 4096).expect("init ring");
    let expected_data: Vec<u8> = (0..64 * 1024).map(|i| (i * 17 + 3) as u8).collect();
    {
        let mut f = std::fs::File::create(&data_path).expect("create data");
        f.write_all(&expected_data).expect("write data");
        f.sync_all().expect("sync data");
    }

    let exe = std::env::current_exe().expect("current_exe");
    let mut last_epoch = epoch_page.load_epoch();
    let mut dst = [0u8; 256];
    let mut rng = 0x55AA_1234_9988_7766u64;

    for iter in 0..200u32 {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        let delay_us = 100 + (rng % 400);
        let (mode, target_path) = match iter % 3 {
            0 => ("epoch", &epoch_path),
            1 => ("ring", &ring_path),
            _ => ("uring", &data_path),
        };

        let mut child = Command::new(&exe)
            .arg("--exact")
            .arg("child_entrypoint")
            .arg("--quiet")
            .env("NORMA_CRASH_MODE", mode)
            .env("NORMA_CRASH_PATH", target_path)
            .env("NORMA_CRASH_ITER", iter.to_string())
            .spawn()
            .expect("spawn child");

        if mode == "ring" {
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_micros(delay_us) {
                if let Ok(Some(n)) = ring.try_pop_copy(&mut dst) {
                    verify_frame(&dst[..n]);
                }
                std::thread::yield_now();
            }
        } else {
            std::thread::sleep(Duration::from_micros(delay_us));
        }

        let _ = child.kill();
        let _ = child.wait();

        match mode {
            "epoch" => {
                let cur = epoch_page.load_epoch();
                assert!(cur >= last_epoch, "epoch regressed: {cur} < {last_epoch}");
                last_epoch = epoch_page.fetch_add_epoch();
            }
            "ring" => {
                drain_valid_frames(&ring, &mut dst);
                let probe = make_frame(iter, u32::MAX);
                assert_eq!(ring.try_push(&probe), Ok(true), "ring stuck after SIGKILL");
                drain_valid_frames(&ring, &mut dst);
            }
            _ => {
                let f = std::fs::File::open(&data_path).expect("open data");
                let mut pool = IoUringPool::new(16, false);
                let mut check = vec![0u8; 4096];
                let off = ((iter as usize * 4096) % (64 * 1024)) as u64;
                pool.read_batch(
                    f.as_raw_fd(),
                    &mut [ReadReq {
                        offset: off,
                        buf: &mut check,
                    }],
                )
                .expect("parent uring read after child SIGKILL");
                assert_eq!(
                    &check[..],
                    &expected_data[off as usize..off as usize + 4096]
                );
            }
        }
    }
}
