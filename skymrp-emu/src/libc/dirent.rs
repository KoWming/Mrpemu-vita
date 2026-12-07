/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::encoding;
use crate::fs::{FsNodeType, GuestPath};
use crate::mem::{ConstPtr, MutPtr, Ptr, SafeRead};
use crate::Environment;
use std::collections::HashMap;
use std::sync::Arc;

#[allow(clippy::upper_case_acronyms)]
pub(crate) struct DIR {
    idx: usize,
}
unsafe impl SafeRead for DIR {}

pub const MAXPATHLEN: usize = 1024;

type DirentFileType = u8;
const DT_DIR: DirentFileType = 4;
const DT_REG: DirentFileType = 8;

#[allow(non_camel_case_types)]
#[derive(Debug)]
#[repr(C, packed)]
pub struct dirent {
    pub d_ino: u64,
    pub d_seekoff: u64,
    pub d_reclen: u16,
    pub d_namlen: u16,
    pub d_type: u8,
    pub d_name: [u8; MAXPATHLEN],
}
unsafe impl SafeRead for dirent {}

#[derive(Default)]
pub struct State {
    open_dirs: HashMap<MutPtr<DIR>, Arc<[(Box<[u8]>, FsNodeType)]>>,
    /// Single reusable guest `dirent` buffer per open `DIR` (POSIX `readdir` semantics).
    /// Avoids allocating/freeing thousands of 1 KiB guest heap blocks on large directories.
    read_dirs: HashMap<MutPtr<DIR>, MutPtr<dirent>>,
}
impl State {
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.libc_state.dirent
    }
}

pub(crate) fn opendir(env: &mut Environment, filename: ConstPtr<u8>) -> MutPtr<DIR> {
    // TODO: set errno
    let path_cow = encoding::gb_to_utf8_string(env.mem.cstr_at(filename));
    log_dbg!("opendir: filename {}", path_cow);
    let guest_path = GuestPath::new(&path_cow);
    let Ok(entries) = env.fs.enumerate_gbk_cached(guest_path) else {
        return Ptr::null();
    };
    log_dbg!("opendir: {:?} -> {} entries", path_cow, entries.len());
    let dir = env.mem.alloc_and_write(DIR { idx: 0 });
    log_dbg!("opendir: new DIR ptr: {:?}", dir);
    State::get_mut(env).open_dirs.insert(dir, entries);
    dir
}

// TODO: return '.' and '..' entries as well
pub(crate) fn readdir(env: &mut Environment, dirp: MutPtr<DIR>) -> MutPtr<dirent> {
    // TODO: set errno
    let Some(entries) = env.libc_state.dirent.open_dirs.get(&dirp) else {
        return Ptr::null();
    };
    let mut dir = env.mem.read(dirp);
    log_dbg!(
        "readdir: dirp {:?}, idx {}, total {}",
        dirp,
        dir.idx,
        entries.len()
    );
    let Some((encoded, type_)) = entries.get(dir.idx) else {
        return Ptr::null();
    };
    dir.idx += 1;
    let len = encoded.len();
    let d_type = match *type_ {
        FsNodeType::File => DT_REG,
        FsNodeType::Directory => DT_DIR,
    };
    let mut entry = dirent {
        d_ino: 0,
        d_seekoff: 0,
        d_reclen: 0,
        d_namlen: len as u16,
        d_type,
        d_name: [b'\0'; MAXPATHLEN],
    };
    entry.d_name[..len].copy_from_slice(encoded);
    env.mem.write(dirp, dir);
    if let Some(&buf_ptr) = env.libc_state.dirent.read_dirs.get(&dirp) {
        env.mem.write(buf_ptr, entry);
        buf_ptr
    } else {
        let res = env.mem.alloc_and_write(entry);
        env.libc_state.dirent.read_dirs.insert(dirp, res);
        res
    }
}

/// Fast path for `mr_find_start` / `mr_find_get_next`: advance `dirp` and copy the
/// next entry's pre-encoded GBK bytes directly into `buffer[0..len)` (zero-filling
/// any trailing bytes) in a single pass with zero heap allocations.
pub(crate) fn copy_next_entry_gbk(
    env: &mut Environment,
    dirp: MutPtr<DIR>,
    buffer: MutPtr<u8>,
    len: u32,
) -> bool {
    if len == 0 {
        return false;
    }
    let Some(entries) = env.libc_state.dirent.open_dirs.get(&dirp) else {
        env.mem.bytes_at_mut(buffer, len).fill(0);
        return false;
    };
    let mut dir = env.mem.read(dirp);
    let Some((encoded, _)) = entries.get(dir.idx) else {
        env.mem.bytes_at_mut(buffer, len).fill(0);
        return false;
    };
    dir.idx += 1;
    let count = encoded.len().min((len - 1) as usize);
    let dst = env.mem.bytes_at_mut(buffer, len);
    dst[..count].copy_from_slice(&encoded[..count]);
    dst[count..].fill(0);
    env.mem.write(dirp, dir);
    true
}

pub(crate) fn closedir(env: &mut Environment, dirp: MutPtr<DIR>) -> i32 {
    // TODO: set errno
    log_dbg!("closedir: dirp {:?}", dirp);
    if let Some(buf_ptr) = env.libc_state.dirent.read_dirs.remove(&dirp) {
        env.mem.free(buf_ptr.cast());
    }
    if env.libc_state.dirent.open_dirs.remove(&dirp).is_some() {
        // this avoid double free if closedir() is called twice
        env.mem.free(dirp.cast());
    }
    0 // Success
}

pub(crate) fn close_all(env: &mut Environment) {
    let read_ptrs: Vec<MutPtr<dirent>> = env
        .libc_state
        .dirent
        .read_dirs
        .drain()
        .map(|(_, ptr)| ptr)
        .collect();
    for buf_ptr in read_ptrs {
        env.mem.free(buf_ptr.cast());
    }
    let dir_ptrs: Vec<MutPtr<DIR>> = env
        .libc_state
        .dirent
        .open_dirs
        .drain()
        .map(|(dirp, _)| dirp)
        .collect();
    for dirp in dir_ptrs {
        env.mem.free(dirp.cast());
    }
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn bad_names_do_not_hide_following_entries_or_forge_names() {
        let long_name = "x".repeat(MAXPATHLEN);
        let raw = [
            ("😀.nes", FsNodeType::File),
            (long_name.as_str(), FsNodeType::File),
            ("中文.nes", FsNodeType::File),
            ("tank.nes", FsNodeType::File),
        ];
        let encoded = crate::fs::encode_guest_dir_entries(raw.into_iter());
        assert_eq!(encoded.len(), 2);
        // Sorted deterministically: ASCII "tank.nes" < GBK "\xd6\xd0\xce\xc4.nes".
        assert_eq!(&*encoded[0].0, b"tank.nes");
        assert_eq!(&*encoded[1].0, b"\xd6\xd0\xce\xc4.nes");
        assert_eq!(encoding::gb_to_utf8_string(&encoded[1].0), "中文.nes");
    }
}
