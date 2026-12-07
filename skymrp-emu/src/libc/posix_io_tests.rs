//! Invalid descriptors are ordinary guest failures, not host panics.
use super::*;
use crate::{dsm, hosted::Host, options::Options, window::Window};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestHost;
impl Host for TestHost {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
}

fn environment() -> Environment {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "skymrp-posix-io-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("io.mrp");
    std::fs::write(&path, package).unwrap();
    let options = Options::default();
    let window = Window::hosted(Box::new(TestHost), &options);
    Environment::with_window(path, options, window).unwrap()
}

fn assert_invalid_fd(env: &mut Environment, fd: FileDescriptor) {
    // Deliberately unusable buffers: fd validation must precede guest memory access.
    assert_eq!(read(env, fd, MutVoidPtr::from_bits(u32::MAX), 16), -1);
    assert_eq!(write(env, fd, ConstVoidPtr::from_bits(u32::MAX), 16), -1);
    assert_eq!(lseek(env, fd, 0, SEEK_SET), -1);
    assert_eq!(close(env, fd), -1);
    assert!(!is_socket(env, fd));

    // Exercise fcntl through its actual C ABI, including commands which used to
    // accept empty slots and commands which used to unwrap them.
    use crate::abi::CallFromGuest;
    let call: fn(&mut Environment, FileDescriptor, FileControlCommand, DotDotDot) -> i32 = fcntl;
    for cmd in [F_GETFD, F_SETFD, F_GETFL, F_SETFL] {
        env.cpu.set_reg(0, fd as u32);
        env.cpu.set_reg(1, cmd as u32);
        env.cpu.set_reg(2, 0);
        call.call_from_guest(env).unwrap();
        assert_eq!(env.cpu.reg(0) as i32, -1);
    }
}

#[test]
fn descriptor_index_rejects_negative_and_reserved_values_without_overflow() {
    for fd in [i32::MIN, -1, 0, 1, 2] {
        assert_eq!(fd_to_file_idx(fd), None);
    }
    assert_eq!(fd_to_file_idx(3), Some(0));
    assert_eq!(fd_to_file_idx(i32::MAX), Some((i32::MAX - 3) as usize));
}

#[test]
fn hosted_invalid_and_closed_descriptors_fail_before_memory_access() {
    let mut env = environment();
    for fd in [i32::MIN, -1, 0, 1, 2, 3, i32::MAX] {
        assert_invalid_fd(&mut env, fd);
    }
    let path = env.mem.alloc_and_write_cstr(b"descriptor.sav").cast_const();
    let fd = open_direct(&mut env, path, O_RDWR | O_CREAT);
    assert!(fd >= NORMAL_FILENO_BASE);
    assert_eq!(close(&mut env, fd), 0);
    // Exact regression: the descriptor is in bounds but its slot is None.
    assert_invalid_fd(&mut env, fd);
}

#[test]
fn hosted_missing_save_and_mr_stale_handles_return_failure() {
    let mut env = environment();
    let path = env.mem.alloc_and_write_cstr(b"missing.sav").cast_const();
    assert_eq!(open_direct(&mut env, path, O_RDONLY), -1);
    assert_eq!(dsm::mr_open(&mut env, path, 1), 0);
    // Failed open is handle zero in the MR ABI, not POSIX -1.
    for handle in [0, 1, 5, 7, i32::MAX as u32, u32::MAX] {
        assert_eq!(dsm::mr_close(&mut env, handle), -1);
        assert_eq!(dsm::mr_read(&mut env, handle, MutVoidPtr::from_bits(u32::MAX), 4), -1);
        assert_eq!(dsm::mr_write(&mut env, handle, ConstVoidPtr::from_bits(u32::MAX), 4), -1);
        assert_eq!(dsm::mr_seek(&mut env, handle, 0, SEEK_SET), -1);
    }
    let handle = dsm::mr_open(&mut env, path, 4 | 8); // MR_FILE_RDWR | MR_FILE_CREATE
    assert!(handle > 0);
    assert_eq!(dsm::mr_close(&mut env, handle as u32), 0);
    assert_eq!(dsm::mr_close(&mut env, handle as u32), -1);
    assert_eq!(dsm::mr_seek(&mut env, handle as u32, 0, SEEK_CUR), -1);
}

#[test]
fn hosted_valid_io_seek_and_descriptor_reuse_are_preserved() {
    let mut env = environment();
    let path = env.mem.alloc_and_write_cstr(b"roundtrip.sav").cast_const();
    let fd = open_direct(&mut env, path, O_RDWR | O_CREAT);
    assert!(fd >= NORMAL_FILENO_BASE);
    let buffer = env.mem.alloc_and_write_cstr(b"save").cast_void();
    assert_eq!(write(&mut env, fd, buffer.cast_const(), 4), 4);
    assert_eq!(lseek(&mut env, fd, 0, SEEK_CUR), 4);
    assert_eq!(lseek(&mut env, fd, -1, SEEK_SET), -1);
    assert_eq!(lseek(&mut env, fd, 0, 99), -1);
    assert_eq!(lseek(&mut env, fd, -2, SEEK_END), 2);
    assert_eq!(lseek(&mut env, fd, -2, SEEK_CUR), 0);
    assert_eq!(read(&mut env, fd, buffer, 4), 4);
    assert_eq!(env.mem.bytes_at(buffer.cast(), 4), b"save");
    assert_eq!(read(&mut env, fd, buffer, 4), 0);
    assert_eq!(close(&mut env, fd), 0);
    assert_eq!(close(&mut env, fd), -1);
    let reopened = open_direct(&mut env, path, O_RDONLY);
    assert_eq!(reopened, fd);
    assert_eq!(read(&mut env, reopened, buffer, 4), 4);
    assert_eq!(env.mem.bytes_at(buffer.cast(), 4), b"save");
    // A real host I/O error remains a failure, not a fabricated successful write.
    assert_eq!(write(&mut env, reopened, buffer.cast_const(), 4), -1);
    assert_eq!(close(&mut env, reopened), 0);
}
