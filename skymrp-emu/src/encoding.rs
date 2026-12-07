/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use encoding_rs::GBK;
use std::borrow::Cow;

use crate::mem::{ConstPtr, MutPtr};
use crate::mythroad::mr_malloc;
use crate::Environment;

pub(crate) struct C2uResult {
    pub ptr: MutPtr<u16>,
    pub size: u32,
    pub err: i32,
}

#[inline]
fn decode_gbk_pair_be(b0: u8, b1: u8) -> Option<u16> {
    let bytes = [b0, b1];
    let (text, had_errors) = GBK.decode_without_bom_handling(&bytes);
    if had_errors {
        return None;
    }
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let code = u32::from(ch);
    if code > u32::from(u16::MAX) {
        return None;
    }
    Some(unicode_to_guest_word(code as u16))
}

fn count_remaining_c2u_chars(bytes: &[u8], mut i: usize) -> u32 {
    let mut count = 0u32;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == 0 {
            break;
        }
        let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        if (0xa1..=0xfe).contains(&ch) && next != 0 {
            i += 1;
        }
        count += 1;
        i += 1;
    }
    count
}

fn write_u16_words_to_guest(env: &mut Environment, words: &[u16]) -> C2uResult {
    let uni_size = (words.len() as u32 + 1) * 2;
    let uni_buf: MutPtr<u16> = mr_malloc(env, uni_size).cast();
    if uni_buf.is_null() {
        return C2uResult {
            ptr: uni_buf,
            size: uni_size,
            err: -1,
        };
    }
    let dst = env.mem.bytes_at_mut(uni_buf.cast::<u8>(), uni_size);
    for (idx, &w) in words.iter().enumerate() {
        let off = idx * 2;
        let raw = w.to_ne_bytes();
        dst[off] = raw[0];
        dst[off + 1] = raw[1];
    }
    let end_off = words.len() * 2;
    dst[end_off] = 0;
    dst[end_off + 1] = 0;
    env.cpu
        .notify_memory_write(&mut env.mem, uni_buf.to_bits(), uni_size);
    C2uResult {
        ptr: uni_buf,
        size: uni_size,
        err: -1,
    }
}

pub(crate) fn c2u(env: &mut Environment, cp: ConstPtr<u8>, fail_on_error: bool) -> C2uResult {
    let base = cp.to_bits();
    if cp.is_null() || base >= crate::mem::LINEAR_MEMORY_SIZE {
        return C2uResult {
            ptr: MutPtr::null(),
            size: 0,
            err: -1,
        };
    }
    let max_len = (crate::mem::LINEAR_MEMORY_SIZE - base) as usize;
    let mut stack_words = [0u16; 256];
    let mut word_len = 0usize;
    let mut heap_words: Option<Vec<u16>> = None;

    {
        let bytes =
            unsafe { std::slice::from_raw_parts(env.mem.as_ptr().add(base as usize), max_len) };
        let mut i = 0usize;
        while i < bytes.len() {
            let ch = bytes[i];
            if ch == 0 {
                break;
            }
            let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
            let encoded = if ch < 0x80 {
                i += 1;
                unicode_to_guest_word(u16::from(ch))
            } else if next != 0 {
                if let Some(unicode) = decode_gbk_pair_be(ch, next) {
                    i += 2;
                    unicode
                } else if fail_on_error {
                    let err = i as i32;
                    let rem = count_remaining_c2u_chars(bytes, i);
                    let cur = heap_words.as_ref().map_or(word_len, Vec::len) as u32;
                    return C2uResult {
                        ptr: MutPtr::null(),
                        size: (cur + rem) * 2 + 2,
                        err,
                    };
                } else {
                    i += 2;
                    unicode_to_guest_word(0x3000)
                }
            } else if fail_on_error {
                let err = i as i32;
                let cur = heap_words.as_ref().map_or(word_len, Vec::len) as u32;
                return C2uResult {
                    ptr: MutPtr::null(),
                    size: (cur + 1) * 2 + 2,
                    err,
                };
            } else {
                // Trailing truncated GBK lead byte right before NUL: emit fullwidth space and stop.
                i += 1;
                unicode_to_guest_word(0x3000)
            };

            if let Some(ref mut vec) = heap_words {
                vec.push(encoded);
            } else if word_len < stack_words.len() {
                stack_words[word_len] = encoded;
                word_len += 1;
            } else {
                let mut vec = Vec::with_capacity(512);
                vec.extend_from_slice(&stack_words);
                vec.push(encoded);
                heap_words = Some(vec);
            }
        }
    }

    if let Some(ref vec) = heap_words {
        write_u16_words_to_guest(env, vec)
    } else {
        write_u16_words_to_guest(env, &stack_words[..word_len])
    }
}

pub(crate) fn mr_c2u(
    env: &mut Environment,
    cp: ConstPtr<u8>,
    err: MutPtr<i32>,
    size: MutPtr<i32>,
) -> MutPtr<u16> {
    let result = c2u(env, cp, !err.is_null());

    if !err.is_null() && err.to_bits() <= crate::mem::LINEAR_MEMORY_SIZE - 4 {
        env.mem.write(err, result.err);
        env.cpu.notify_memory_write(&mut env.mem, err.to_bits(), 4);
    }
    if !size.is_null() && size.to_bits() <= crate::mem::LINEAR_MEMORY_SIZE - 4 {
        env.mem.write(size, result.size as i32);
        env.cpu.notify_memory_write(&mut env.mem, size.to_bits(), 4);
    }

    result.ptr
}

pub(crate) fn utf8_to_gb_string(env: &mut Environment, utf8: &[u8], buffer: MutPtr<u8>, len: u32) {
    if buffer.is_null() || len == 0 {
        return;
    }

    let utf8 = std::str::from_utf8(utf8).unwrap_or("");
    let gb = utf8_to_gb_bytes(utf8);
    let copy_len = gb.len().min(len.saturating_sub(1) as usize);
    env.mem
        .bytes_at_mut(buffer, copy_len.try_into().unwrap())
        .copy_from_slice(&gb[..copy_len]);
    env.mem.write(buffer + copy_len as u32, b'\0');
}

pub(crate) fn gb_to_utf8_string(gb: &[u8]) -> Cow<'_, str> {
    GBK.decode_without_bom_handling(gb).0
}

pub(crate) fn utf8_to_gb_bytes(utf8: &str) -> Cow<'_, [u8]> {
    GBK.encode(utf8).0
}

/// Encode a UTF-8 name for the guest filesystem. The flag reports characters
/// GBK cannot represent (encoding_rs substitutes numeric character references).
pub(crate) fn utf8_to_gb_bytes_checked(utf8: &str) -> (Cow<'_, [u8]>, bool) {
    let (bytes, _, unmappable) = GBK.encode(utf8);
    (bytes, unmappable)
}

fn unicode_to_guest_word(ch: u16) -> u16 {
    ch.to_be()
}
