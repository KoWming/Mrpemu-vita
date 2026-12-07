/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
pub mod stat;

use crate::abi::DotDotDot;
use crate::encoding;
use crate::fs::{GuestFile, GuestOpenOptions, GuestPath};
use crate::libc::sys::socket::close_socket;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestISize, GuestUSize, MutVoidPtr};
use crate::Environment;
use std::io::{Read, Seek, SeekFrom, Write};

#[derive(Default)]
pub struct State {
    /// File descriptors _other than stdin, stdout, and stderr_
    files: Vec<Option<PosixFileHostObject>>,
}
impl State {
    fn file_slot_for_fd(&mut self, fd: FileDescriptor) -> Option<&mut Option<PosixFileHostObject>> {
        self.files.get_mut(fd_to_file_idx(fd)?)
    }

    fn file_for_fd(&mut self, fd: FileDescriptor) -> Option<&mut PosixFileHostObject> {
        self.file_slot_for_fd(fd)?.as_mut()
    }

    fn take_file_for_fd(&mut self, fd: FileDescriptor) -> Option<PosixFileHostObject> {
        self.file_slot_for_fd(fd)?.take()
    }
}

pub(crate) fn close_all(env: &mut Environment) {
    let files = std::mem::take(&mut env.libc_state.posix_io.files);
    for (idx, slot) in files.into_iter().enumerate() {
        let Some(mut obj) = slot else { continue };
        match obj.file {
            GuestFile::Directory => {}
            GuestFile::Socket => {
                close_socket(env, file_idx_to_fd(idx));
            }
            _ => {
                if obj.needs_flush {
                    let _ = obj.file.flush();
                }
            }
        }
    }
}

struct PosixFileHostObject {
    file: GuestFile,
    needs_flush: bool,
    reached_eof: bool,
    flags: i32,
}

// TODO: stdin/stdout/stderr handling somehow
fn file_idx_to_fd(idx: usize) -> FileDescriptor {
    FileDescriptor::try_from(idx)
        .unwrap()
        .checked_add(NORMAL_FILENO_BASE)
        .unwrap()
}
fn fd_to_file_idx(fd: FileDescriptor) -> Option<usize> {
    usize::try_from(fd.checked_sub(NORMAL_FILENO_BASE)?).ok()
}

fn bad_fd(operation: &str, fd: FileDescriptor) -> i32 {
    // There is no guest errno storage yet. Keep the POSIX failure return and
    // identify EBADF explicitly rather than treating it as a successful no-op.
    log!(
        "Warning: {}({}) failed: EBADF (invalid or closed descriptor), returning -1",
        operation,
        fd
    );
    -1
}

/// File descriptor type. This alias is for readability, POSIX just uses `int`.
pub type FileDescriptor = i32;
#[allow(dead_code)]
pub const STDIN_FILENO: FileDescriptor = 0;
#[allow(dead_code)]
pub const STDOUT_FILENO: FileDescriptor = 1;
pub const STDERR_FILENO: FileDescriptor = 2;
const NORMAL_FILENO_BASE: FileDescriptor = STDERR_FILENO + 1;

/// Flags bitfield for `open`. This alias is for readability, POSIX just uses
/// `int`.
pub type OpenFlag = i32;
pub const O_RDONLY: OpenFlag = 0x0;
pub const O_WRONLY: OpenFlag = 0x1;
pub const O_RDWR: OpenFlag = 0x2;
pub const O_ACCMODE: OpenFlag = O_RDWR | O_WRONLY | O_RDONLY;

pub const O_NONBLOCK: OpenFlag = 0x4;
pub const O_APPEND: OpenFlag = 0x8;
pub const O_NOFOLLOW: OpenFlag = 0x100;
pub const O_CREAT: OpenFlag = 0x200;
pub const O_TRUNC: OpenFlag = 0x400;
pub const O_EXCL: OpenFlag = 0x800;

/// File control command flags.
/// This alias is for readability, POSIX just uses `int`.
pub type FileControlCommand = i32;
const F_GETFD: FileControlCommand = 1;
const F_SETFD: FileControlCommand = 2;
const F_GETFL: FileControlCommand = 3;
const F_SETFL: FileControlCommand = 4;

/// File Descriptor flags.
/// This alias is for readability, POSIX just uses `int`.
pub type FDFlag = i32;
pub const FD_CLOEXEC: FDFlag = 1;

pub(crate) fn open(
    env: &mut Environment,
    path: ConstPtr<u8>,
    flags: i32,
    _args: DotDotDot,
) -> FileDescriptor {
    self::open_direct(env, path, flags)
}
pub(crate) fn open_direct(env: &mut Environment, path: ConstPtr<u8>, flags: i32) -> FileDescriptor {
    if ![O_RDONLY, O_WRONLY, O_RDWR].contains(&(flags & O_ACCMODE)) {
        log!("Warning: open_direct invalid access mode flags={flags:#x}, returning -1");
        return -1;
    }

    // Track actual writes (`dirty` via `needs_flush`) so opening O_RDWR without writing
    // never pays a flush on close.
    let needs_flush = false;
    let mut options = GuestOpenOptions::new();
    match flags & O_ACCMODE {
        O_RDONLY => {
            options.read();
        }
        O_WRONLY => {
            options.write();
        }
        O_RDWR => {
            options.read().write();
        }
        _ => return -1,
    };
    if (flags & O_APPEND) != 0 {
        options.append();
    }
    if (flags & O_CREAT) != 0 {
        options.create();
    }
    if (flags & O_TRUNC) != 0 {
        options.truncate();
    }

    let path_cow = encoding::gb_to_utf8_string(env.mem.cstr_at(path));
    match env.fs.open_with_options(GuestPath::new(&path_cow), options) {
        Ok(file) => {
            let host_object = PosixFileHostObject {
                file,
                needs_flush,
                reached_eof: false,
                flags: flags & (O_ACCMODE | O_NONBLOCK | O_APPEND),
            };

            let idx = if let Some(free_idx) = env
                .libc_state
                .posix_io
                .files
                .iter()
                .position(|f| f.is_none())
            {
                env.libc_state.posix_io.files[free_idx] = Some(host_object);
                free_idx
            } else {
                let idx = env.libc_state.posix_io.files.len();
                env.libc_state.posix_io.files.push(Some(host_object));
                idx
            };
            let fd = file_idx_to_fd(idx);
            log_dbg!("open({:?}, {:#x}) => {:?}", path_cow, flags, fd);
            fd
        }
        Err(()) => {
            // TODO: set errno
            // A game probing for an optional resource can hit this path every frame, so
            // keep the diagnostic but stop paying a formatting sink write per failure:
            // report the first few, then only every 256th attempt.
            static FAILED_OPENS: std::sync::atomic::AtomicU32 =
                std::sync::atomic::AtomicU32::new(0);
            let attempt = FAILED_OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if attempt < 8 || attempt % 256 == 0 {
                log!(
                    "Warning: open({:?}, {:#x}) failed, returning -1",
                    path_cow,
                    flags,
                );
            }
            -1
        }
    }
}

pub(crate) fn read(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: MutVoidPtr,
    size: GuestUSize,
) -> GuestISize {
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        return bad_fd("read", fd);
    };
    if size == 0 {
        return 0;
    }
    if buffer.is_null()
        || buffer
            .to_bits()
            .checked_add(size)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        log!("Warning: read({fd:?}, {:?}, {size:#x}) out of guest bounds, returning -1", buffer);
        return -1;
    }

    let buffer_slice = env.mem.bytes_at_mut(buffer.cast(), size);
    // TODO: handle errors
    match file.file.read(buffer_slice) {
        Ok(bytes_read) => {
            if bytes_read < buffer_slice.len() {
                log_dbg!(
                    "read({:?}, {:?}, {:#x}) read only {:#x} bytes",
                    fd,
                    buffer,
                    size,
                    bytes_read,
                );
            } else {
                log_dbg!(
                    "read({:?}, {:?}, {:#x}) => {:#x}",
                    fd,
                    buffer,
                    size,
                    bytes_read,
                );
            }
            bytes_read.try_into().unwrap_or(GuestISize::MAX)
        }
        Err(e) => {
            // TODO: set errno
            log!(
                "Warning: read({:?}, {:?}, {:#x}) encountered error {:?}, returning -1",
                fd,
                buffer,
                size,
                e,
            );
            -1
        }
    }
}

pub(crate) fn write(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: ConstVoidPtr,
    size: GuestUSize,
) -> GuestISize {
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        return bad_fd("write", fd);
    };
    if size == 0 {
        return 0;
    }
    if buffer.is_null()
        || buffer
            .to_bits()
            .checked_add(size)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        log!("Warning: write({fd:?}, {:?}, {size:#x}) out of guest bounds, returning -1", buffer);
        return -1;
    }

    let buffer_slice = env.mem.bytes_at(buffer.cast(), size);
    match file.file.write(buffer_slice) {
        Ok(bytes_written) => {
            if bytes_written > 0 {
                file.needs_flush = true;
            }
            if bytes_written < buffer_slice.len() {
                log!(
                    "Warning: write({:?}, {:?}, {:#x}) wrote only {:#x} bytes",
                    fd,
                    buffer,
                    size,
                    bytes_written,
                );
            } else {
                log_dbg!(
                    "write({:?}, {:?}, {:#x}) => {:#x}",
                    fd,
                    buffer,
                    size,
                    bytes_written,
                );
            }
            bytes_written.try_into().unwrap_or(GuestISize::MAX)
        }
        Err(e) => {
            // TODO: set errno
            log!(
                "Warning: write({:?}, {:?}, {:#x}) encountered error {:?}, returning -1",
                fd,
                buffer,
                size,
                e,
            );
            -1
        }
    }
}

#[allow(non_camel_case_types)]
pub type off_t = i64;
pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

pub(crate) fn lseek(
    env: &mut Environment,
    fd: FileDescriptor,
    offset: off_t,
    whence: i32,
) -> off_t {
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        return i64::from(bad_fd("lseek", fd));
    };

    let from = match whence {
        SEEK_SET if offset >= 0 => SeekFrom::Start(offset as u64),
        SEEK_CUR => SeekFrom::Current(offset),
        SEEK_END => SeekFrom::End(offset),
        _ => {
            log!(
                "Warning: lseek({}, {}, {}) failed: EINVAL, returning -1",
                fd,
                offset,
                whence
            );
            return -1;
        }
    };

    let res = match file.file.seek(from) {
        Ok(new_offset) => new_offset.try_into().unwrap(),
        // TODO: set errno
        Err(_) => -1,
    };
    log_dbg!("lseek({:?}, {:#x}, {}) => {}", fd, offset, whence, res);
    res
}

pub(crate) fn close(env: &mut Environment, fd: FileDescriptor) -> i32 {
    let Some(mut file) = env.libc_state.posix_io.take_file_for_fd(fd) else {
        return bad_fd("close", fd);
    };
    // The actual closing of the file happens implicitly when `file` falls out
    // of scope. Avoid calling synchronous `fsync` (`sync_all`) on every close on Vita
    // `ux0:`, which stalls 20-200ms per file; flush userspace buffers only if written.
    match file.file {
        GuestFile::Directory => 0,
        GuestFile::Socket => {
            close_socket(env, fd);
            0
        }
        _ => {
            if !file.needs_flush {
                0
            } else {
                match file.file.flush() {
                    Ok(()) => {
                        log_dbg!("close({:?}) => 0", fd);
                        0
                    }
                    Err(_) => {
                        // TODO: set errno
                        log!("Warning: close({:?}) failed, returning -1", fd);
                        -1
                    }
                }
            }
        }
    }
}

pub(crate) fn rename(env: &mut Environment, old: ConstPtr<u8>, new: ConstPtr<u8>) -> i32 {
    // TODO: set errno
    let old = encoding::gb_to_utf8_string(env.mem.cstr_at(old)).into_owned();
    let new = encoding::gb_to_utf8_string(env.mem.cstr_at(new)).into_owned();
    let res = match env.fs.rename(GuestPath::new(&old), GuestPath::new(&new)) {
        Ok(_) => 0,
        Err(_) => -1,
    };
    log_dbg!("rename('{}', '{}') => {}", old, new, res);
    res
}

fn fcntl(
    env: &mut Environment,
    fd: FileDescriptor,
    cmd: FileControlCommand,
    args: DotDotDot,
) -> i32 {
    if env.libc_state.posix_io.file_for_fd(fd).is_none() {
        return bad_fd("fcntl", fd);
    }

    match cmd {
        F_GETFD => return 0,
        F_SETFD => {
            let flags: i32 = args.start().next(env);
            assert!(matches!(flags, FD_CLOEXEC | 0));
            if flags & FD_CLOEXEC == FD_CLOEXEC {
                log!(
                    "TODO: fcntl({}, F_SETFD, {}) called. CLOEXEC currently not supported.",
                    fd,
                    flags
                );
            }
        }
        F_GETFL => {
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            return file.flags;
        }
        F_SETFL => {
            let flags: i32 = args.start().next(env);
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            let access_mode = file.flags & O_ACCMODE;
            file.flags = access_mode | (flags & (O_NONBLOCK | O_APPEND));
        }
        _ => unimplemented!(),
    }
    0
}

fn find_or_create_fd(env: &mut Environment, host_object: PosixFileHostObject) -> FileDescriptor {
    let idx = if let Some(free_idx) = env
        .libc_state
        .posix_io
        .files
        .iter()
        .position(|f| f.is_none())
    {
        env.libc_state.posix_io.files[free_idx] = Some(host_object);
        free_idx
    } else {
        let idx = env.libc_state.posix_io.files.len();
        env.libc_state.posix_io.files.push(Some(host_object));
        idx
    };
    file_idx_to_fd(idx)
}

pub fn find_or_create_socket(env: &mut Environment) -> FileDescriptor {
    let host_object = PosixFileHostObject {
        file: GuestFile::Socket,
        needs_flush: false,
        reached_eof: false,
        flags: O_RDWR,
    };
    find_or_create_fd(env, host_object)
}

pub fn is_socket(env: &mut Environment, fd: FileDescriptor) -> bool {
    matches!(
        env.libc_state.posix_io.file_for_fd(fd),
        Some(PosixFileHostObject { file: GuestFile::Socket, .. })
    )
}

#[cfg(test)]
#[path = "posix_io_tests.rs"]
mod tests;
