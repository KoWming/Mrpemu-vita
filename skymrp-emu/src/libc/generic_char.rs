/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::mem::{guest_size_of, ConstPtr, GuestUSize, MutPtr, Ptr, SafeRead, LINEAR_MEMORY_SIZE};
use crate::Environment;
use std::any::TypeId;
use std::cmp::Ordering;
use std::fmt::Debug;

pub(super) struct GenericChar<T> {
    _spooky: std::marker::PhantomData<T>,
}

impl<T: Copy + Default + Eq + Ord + SafeRead + Debug + 'static> GenericChar<T> {
    fn null() -> T {
        Default::default()
    }

    #[inline(always)]
    fn is_u8() -> bool {
        TypeId::of::<T>() == TypeId::of::<u8>()
    }

    pub(super) fn memset(
        env: &mut Environment,
        dest: MutPtr<T>,
        ch: T,
        count: GuestUSize,
        dest_count: GuestUSize,
    ) -> MutPtr<T> {
        if count > dest_count {
            panic!("Buffer overflow!");
        }
        if std::mem::size_of::<T>() == 1 {
            let ch_byte = unsafe { *(&ch as *const T as *const u8) };
            env.mem.bytes_at_mut(dest.cast(), count).fill(ch_byte);
        } else {
            for i in 0..count {
                env.mem.write(dest + i, ch);
            }
        }
        dest
    }

    pub(super) fn memcpy(
        env: &mut Environment,
        dest: MutPtr<T>,
        src: ConstPtr<T>,
        size: GuestUSize,
        dest_size: GuestUSize,
    ) -> MutPtr<T> {
        if size > dest_size {
            panic!("Buffer overflow!");
        }
        env.mem
            .memmove(dest.cast(), src.cast(), size * guest_size_of::<T>());
        dest
    }

    pub(super) fn memmove(
        env: &mut Environment,
        dest: MutPtr<T>,
        src: ConstPtr<T>,
        size: GuestUSize,
        dest_size: GuestUSize,
    ) -> MutPtr<T> {
        if size > dest_size {
            panic!("buffer overflow!");
        }
        env.mem
            .memmove(dest.cast(), src.cast(), size * guest_size_of::<T>());
        dest
    }

    pub(super) fn memcmp(
        env: &mut Environment,
        a: ConstPtr<T>,
        b: ConstPtr<T>,
        n: GuestUSize,
    ) -> i32 {
        if Self::is_u8() {
            if n == 0 {
                return 0;
            }
            let aa = a.to_bits();
            let bb = b.to_bits();
            if aa.checked_add(n).is_some_and(|e| e <= LINEAR_MEMORY_SIZE)
                && bb.checked_add(n).is_some_and(|e| e <= LINEAR_MEMORY_SIZE)
            {
                let sa = env.mem.bytes_at(a.cast(), n);
                let sb = env.mem.bytes_at(b.cast(), n);
                return match sa.cmp(sb) {
                    Ordering::Less => -1,
                    Ordering::Greater => 1,
                    Ordering::Equal => 0,
                };
            }
        }
        let mut offset = 0;
        while offset < n {
            let char_a = env.mem.read(a + offset);
            let char_b = env.mem.read(b + offset);
            offset += 1;

            match char_a.cmp(&char_b) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => continue,
            }
        }
        0
    }

    pub(super) fn memchr(
        env: &mut Environment,
        string: ConstPtr<T>,
        c: T,
        size: GuestUSize,
    ) -> ConstPtr<T> {
        if Self::is_u8() {
            if size == 0 {
                return Ptr::null();
            }
            let addr = string.to_bits();
            if addr.checked_add(size).is_some_and(|e| e <= LINEAR_MEMORY_SIZE) {
                let needle = unsafe { *(&c as *const T as *const u8) };
                let hay = env.mem.bytes_at(string.cast(), size);
                return match hay.iter().position(|&b| b == needle) {
                    Some(idx) => string + (idx as GuestUSize),
                    None => Ptr::null(),
                };
            }
        }
        for i in 0..size {
            if env.mem.read(string + i) == c {
                return string + i;
            }
        }
        Ptr::null()
    }

    pub(super) fn strlen(env: &mut Environment, s: ConstPtr<T>) -> GuestUSize {
        if Self::is_u8() {
            let addr = s.to_bits();
            if addr < LINEAR_MEMORY_SIZE {
                let tail = env.mem.bytes_at(s.cast(), LINEAR_MEMORY_SIZE - addr);
                if let Some(len) = tail.iter().position(|&b| b == 0) {
                    return len as GuestUSize;
                }
            }
            crate::mem::Memory::bounds_check_fail(LINEAR_MEMORY_SIZE, 1);
        }
        let mut i = 0;
        while env.mem.read(s + i) != Self::null() {
            i += 1;
        }
        i
    }

    pub(super) fn strcpy(
        env: &mut Environment,
        dest: MutPtr<T>,
        src: ConstPtr<T>,
        mut bufsz: GuestUSize,
    ) -> MutPtr<T> {
        if Self::is_u8() {
            let src_len = Self::strlen(env, src);
            let copy_len = src_len.checked_add(1).expect("Buffer overrun");
            if copy_len > bufsz {
                panic!("Buffer overrun");
            }
            env.mem.memmove(dest.cast(), src.cast(), copy_len);
            return dest;
        }
        {
            let (mut dest, mut src) = (dest, src);
            loop {
                if bufsz == 0 {
                    panic!("Buffer overrun");
                }
                let c = env.mem.read(src);
                env.mem.write(dest, c);
                if c == Self::null() {
                    break;
                }
                dest += 1;
                src += 1;
                bufsz -= 1;
            }
        }
        dest
    }
    pub(super) fn strcat(
        env: &mut Environment,
        dest: MutPtr<T>,
        src: ConstPtr<T>,
        bufsz: GuestUSize,
    ) -> MutPtr<T> {
        {
            let dest_len = Self::strlen(env, dest.cast_const());
            let dest = dest + dest_len;
            let remaining = bufsz.checked_sub(dest_len).expect("strcat overflowed");
            Self::strcpy(env, dest, src, remaining);
        }
        dest
    }

    pub(super) fn strncpy(
        env: &mut Environment,
        dest: MutPtr<T>,
        src: ConstPtr<T>,
        size: GuestUSize,
        dest_size: GuestUSize,
    ) -> MutPtr<T> {
        if dest_size < size {
            panic!("Buffer overflow");
        }
        if Self::is_u8() {
            if size == 0 {
                return dest;
            }
            let src_addr = src.to_bits();
            if src_addr < LINEAR_MEMORY_SIZE {
                let avail = (LINEAR_MEMORY_SIZE - src_addr).min(size);
                let src_slice = env.mem.bytes_at(src.cast(), avail);
                if let Some(nul_pos) = src_slice.iter().position(|&b| b == 0) {
                    let copy_len = nul_pos as GuestUSize;
                    if copy_len > 0 {
                        env.mem.memmove(dest.cast(), src.cast(), copy_len);
                    }
                    env.mem
                        .bytes_at_mut((dest + copy_len).cast(), size - copy_len)
                        .fill(0);
                    return dest;
                } else if avail == size {
                    env.mem.memmove(dest.cast(), src.cast(), size);
                    return dest;
                }
            }
        }
        let mut end = false;
        for i in 0..size {
            if !end {
                let c = env.mem.read(src + i);
                if c == Self::null() {
                    end = true;
                }
                env.mem.write(dest + i, c);
            } else {
                env.mem.write(dest + i, Self::null());
            }
        }
        dest
    }

    pub(super) fn strcmp(env: &mut Environment, a: ConstPtr<T>, b: ConstPtr<T>) -> i32 {
        if Self::is_u8() {
            let addr_a = a.to_bits();
            let addr_b = b.to_bits();
            if addr_a < LINEAR_MEMORY_SIZE && addr_b < LINEAR_MEMORY_SIZE {
                let sa = env.mem.bytes_at(a.cast(), LINEAR_MEMORY_SIZE - addr_a);
                let sb = env.mem.bytes_at(b.cast(), LINEAR_MEMORY_SIZE - addr_b);
                for (&ca, &cb) in sa.iter().zip(sb.iter()) {
                    if ca != cb {
                        return if ca < cb { -1 } else { 1 };
                    }
                    if ca == 0 {
                        return 0;
                    }
                }
            }
        }
        let mut offset = 0;
        loop {
            let char_a = env.mem.read(a + offset);
            let char_b = env.mem.read(b + offset);
            offset += 1;

            match char_a.cmp(&char_b) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => {
                    if char_a == Self::null() {
                        return 0;
                    } else {
                        continue;
                    }
                }
            }
        }
    }

    pub(super) fn strncmp(
        env: &mut Environment,
        a: ConstPtr<T>,
        b: ConstPtr<T>,
        n: GuestUSize,
    ) -> i32 {
        if n == 0 {
            return 0;
        }
        if Self::is_u8() {
            let addr_a = a.to_bits();
            let addr_b = b.to_bits();
            if addr_a < LINEAR_MEMORY_SIZE && addr_b < LINEAR_MEMORY_SIZE {
                let len_a = (LINEAR_MEMORY_SIZE - addr_a).min(n);
                let len_b = (LINEAR_MEMORY_SIZE - addr_b).min(n);
                let sa = env.mem.bytes_at(a.cast(), len_a);
                let sb = env.mem.bytes_at(b.cast(), len_b);
                let mut matched = 0u32;
                for (&ca, &cb) in sa.iter().zip(sb.iter()) {
                    if ca != cb {
                        return if ca < cb { -1 } else { 1 };
                    }
                    if ca == 0 {
                        return 0;
                    }
                    matched += 1;
                }
                if matched == n {
                    return 0;
                }
            }
        }

        let mut offset = 0;
        loop {
            let char_a = env.mem.read(a + offset);
            let char_b = env.mem.read(b + offset);
            offset += 1;

            match char_a.cmp(&char_b) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => {
                    if offset == n || char_a == Self::null() {
                        return 0;
                    } else {
                        continue;
                    }
                }
            }
        }
    }

    pub(super) fn strncat(
        env: &mut Environment,
        s1: MutPtr<T>,
        s2: ConstPtr<T>,
        n: GuestUSize,
    ) -> MutPtr<T> {
        let s1end = s1 + Self::strlen(env, s1.cast_const());
        if Self::is_u8() {
            if n == 0 {
                env.mem.write(s1end.cast::<u8>(), 0u8);
                return s1;
            }
            let s2_addr = s2.to_bits();
            if s2_addr < LINEAR_MEMORY_SIZE {
                let avail = (LINEAR_MEMORY_SIZE - s2_addr).min(n);
                let s2_slice = env.mem.bytes_at(s2.cast(), avail);
                let copy_len = match s2_slice.iter().position(|&b| b == 0) {
                    Some(nul) => Some(nul as GuestUSize),
                    None if avail == n => Some(n),
                    None => None,
                };
                if let Some(copy_len) = copy_len {
                    if copy_len > 0 {
                        env.mem.memmove(s1end.cast(), s2.cast(), copy_len);
                    }
                    env.mem.write((s1end + copy_len).cast::<u8>(), 0u8);
                    return s1;
                }
            }
        }
        for i in 0..n {
            let c = env.mem.read(s2 + i);
            env.mem.write(s1end + i, c);
            if c == Self::null() {
                return s1;
            }
        }
        env.mem.write(s1end + n, Self::null());
        s1
    }

    pub(super) fn strstr(
        env: &mut Environment,
        string: ConstPtr<T>,
        substring: ConstPtr<T>,
    ) -> ConstPtr<T> {
        if Self::is_u8() {
            let h_len = Self::strlen(env, string);
            let n_len = Self::strlen(env, substring);
            if n_len == 0 {
                return string;
            }
            if n_len > h_len {
                return Ptr::null();
            }
            let hay = env.mem.bytes_at(string.cast(), h_len);
            let needle = env.mem.bytes_at(substring.cast(), n_len);
            let first = needle[0];
            let mut pos = 0usize;
            let last_start = hay.len() - needle.len();
            while pos <= last_start {
                match hay[pos..=last_start].iter().position(|&b| b == first) {
                    Some(rel) => {
                        let start = pos + rel;
                        if hay[start..].starts_with(needle) {
                            return string + (start as GuestUSize);
                        }
                        pos = start + 1;
                    }
                    None => return Ptr::null(),
                }
            }
            return Ptr::null();
        }
        let mut offset = 0;
        loop {
            let mut inner_offset = 0;
            loop {
                let char_string = env.mem.read(string + offset + inner_offset);
                let char_substring = env.mem.read(substring + inner_offset);
                if char_substring == Self::null() {
                    return string + offset;
                } else if char_string == Self::null() {
                    return Ptr::null();
                } else if char_string != char_substring {
                    break;
                } else {
                    inner_offset += 1;
                }
            }
            offset += 1;
        }
    }
}
