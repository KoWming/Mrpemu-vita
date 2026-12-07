/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::abi::{DotDotDot, VaList};
use crate::encoding;
use crate::mem::{ConstPtr, MutPtr, MutVoidPtr};
use crate::Environment;
use std::io::Write;

/// Cap per-conversion width/precision so a corrupt format string like `%999999999d`
/// cannot OOM-abort the Vita host.
const MAX_PRINTF_PAD: usize = 4096;

/// Parsed modifiers of one `%` conversion, following the C99 grammar.
#[derive(Default, Clone, Copy)]
struct Spec {
    left_align: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero_pad: bool,
    width: usize,
    precision: Option<usize>,
}

impl Spec {
    /// Appends `prefix` + `body`, applying width padding the way C does. A zero
    /// pad goes between the prefix and the digits (`-0042`, `0x00ff`).
    fn emit(&self, out: &mut Vec<u8>, prefix: &[u8], body: &[u8]) {
        let missing = self.width.saturating_sub(prefix.len() + body.len());
        if self.left_align {
            out.extend_from_slice(prefix);
            out.extend_from_slice(body);
            out.extend(std::iter::repeat(b' ').take(missing));
        } else if self.zero_pad && self.precision.is_none() {
            out.extend_from_slice(prefix);
            out.extend(std::iter::repeat(b'0').take(missing));
            out.extend_from_slice(body);
        } else {
            out.extend(std::iter::repeat(b' ').take(missing));
            out.extend_from_slice(prefix);
            out.extend_from_slice(body);
        }
    }

    /// Strings and characters are never zero padded.
    fn emit_text(&self, out: &mut Vec<u8>, body: &[u8]) {
        let payload = match self.precision {
            Some(precision) if precision < body.len() => &body[..precision],
            _ => body,
        };
        let missing = self.width.saturating_sub(payload.len());
        if self.left_align {
            out.extend_from_slice(payload);
            out.extend(std::iter::repeat(b' ').take(missing));
        } else {
            out.extend(std::iter::repeat(b' ').take(missing));
            out.extend_from_slice(payload);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Length {
    None,
    Char,
    Short,
    Long,
    LongLong,
    /// `z`/`t` are 32-bit on this target; `j` (intmax_t) is 64-bit.
    Wide,
}

impl Length {
    fn is_64_bit(self) -> bool {
        matches!(self, Length::LongLong | Length::Wide)
    }

    /// `%hhd` / `%hd` truncate the widened argument back to its real width.
    fn narrow(self, value: i64) -> i64 {
        match self {
            Length::Char => value as i8 as i64,
            Length::Short => value as i16 as i64,
            _ => value,
        }
    }

    fn narrow_unsigned(self, value: u64) -> u64 {
        match self {
            Length::Char => value as u8 as u64,
            Length::Short => value as u16 as u64,
            _ => value,
        }
    }
}

fn format_radix(value: u64, radix: u32, upper: bool, spec: &Spec) -> String {
    let digits = match (radix, upper) {
        (16, true) => format!("{value:X}"),
        (16, false) => format!("{value:x}"),
        (8, _) => format!("{value:o}"),
        _ => format!("{value}"),
    };
    match spec.precision {
        // `%.0x` of zero prints nothing at all, per C.
        Some(0) if value == 0 => String::new(),
        Some(precision) if precision > digits.len() => format!("{digits:0>precision$}"),
        _ => digits,
    }
}

fn read_format_byte(env: &Environment, ptr: ConstPtr<u8>) -> u8 {
    if ptr.to_bits() >= crate::mem::LINEAR_MEMORY_SIZE {
        0
    } else {
        env.mem.read(ptr)
    }
}

fn printf_inner(env: &mut Environment, format: ConstPtr<u8>, mut args: VaList) -> Vec<u8> {
    if format.is_null() || format.to_bits() >= crate::mem::LINEAR_MEMORY_SIZE {
        return Vec::new();
    }
    log_dbg!(
        "Processing format string {:?}",
        encoding::gb_to_utf8_string(env.mem.cstr_at(format))
    );

    let mut res = Vec::<u8>::new();

    let mut current_format = format;

    loop {
        let c = read_format_byte(env, current_format);
        current_format += 1;

        if c == b'\0' {
            break;
        }
        if c != b'%' {
            res.push(c);
            continue;
        }

        let mut spec = Spec::default();
        // Flags, in any order and possibly repeated.
        loop {
            match read_format_byte(env, current_format) {
                b'-' => spec.left_align = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alt = true,
                b'0' => spec.zero_pad = true,
                _ => break,
            }
            current_format += 1;
        }

        spec.width = if read_format_byte(env, current_format) == b'*' {
            current_format += 1;
            let raw: i32 = args.next(env);
            if raw < 0 {
                spec.left_align = true;
                (raw.unsigned_abs() as usize).min(MAX_PRINTF_PAD)
            } else {
                (raw as usize).min(MAX_PRINTF_PAD)
            }
        } else {
            let mut width = 0usize;
            while let c @ b'0'..=b'9' = read_format_byte(env, current_format) {
                width = width
                    .saturating_mul(10)
                    .saturating_add((c - b'0') as usize)
                    .min(MAX_PRINTF_PAD);
                current_format += 1;
            }
            width
        };

        spec.precision = if read_format_byte(env, current_format) == b'.' {
            current_format += 1;
            if read_format_byte(env, current_format) == b'*' {
                current_format += 1;
                let raw: i32 = args.next(env);
                if raw < 0 {
                    None
                } else {
                    Some((raw as usize).min(MAX_PRINTF_PAD))
                }
            } else {
                let mut precision: usize = 0;
                while let c @ b'0'..=b'9' = read_format_byte(env, current_format) {
                    precision = precision
                        .saturating_mul(10)
                        .saturating_add((c - b'0') as usize)
                        .min(MAX_PRINTF_PAD);
                    current_format += 1;
                }
                Some(precision)
            }
        } else {
            None
        };

        let length = match read_format_byte(env, current_format) {
            b'h' => {
                current_format += 1;
                if read_format_byte(env, current_format) == b'h' {
                    current_format += 1;
                    Length::Char
                } else {
                    Length::Short
                }
            }
            b'l' => {
                current_format += 1;
                if read_format_byte(env, current_format) == b'l' {
                    current_format += 1;
                    Length::LongLong
                } else {
                    Length::Long
                }
            }
            b'z' | b't' => {
                current_format += 1;
                Length::None
            }
            b'j' => {
                current_format += 1;
                Length::Wide
            }
            _ => Length::None,
        };

        let specifier = read_format_byte(env, current_format);

        // A trailing `%` (or a `%` followed only by flags before the NUL) is
        // undefined behaviour in C, but real Mythroad games do emit it -- often
        // because a GB2312 lead byte got truncated mid-string. Emitting a literal
        // '%' and stopping is what newlib's vfprintf does in practice, and it
        // keeps the guest running instead of aborting the whole emulator.
        if specifier == b'\0' {
            res.push(b'%');
            break;
        }
        current_format += 1;

        if specifier == b'%' {
            res.push(b'%');
            continue;
        }

        match specifier {
            b'c' => {
                // The 'l' modifier (wint_t) is irrelevant to our byte output.
                let c: u8 = args.next(env);
                spec.emit_text(&mut res, &[c]);
            }
            b's' => {
                // The 'l' modifier (wchar_t) is rendered as narrow text.
                let c_string: ConstPtr<u8> = args.next(env);
                if c_string.is_null() || c_string.to_bits() >= crate::mem::LINEAR_MEMORY_SIZE {
                    spec.emit_text(&mut res, b"(null)");
                } else {
                    let text = env.mem.cstr_at(c_string);
                    spec.emit_text(&mut res, text);
                }
            }
            b'd' | b'i' => {
                let value = if length.is_64_bit() {
                    let raw: u64 = args.next(env);
                    raw as i64
                } else {
                    let raw: u32 = args.next(env);
                    raw as i32 as i64
                };
                let value = length.narrow(value);
                let negative = value < 0;
                let magnitude = value.unsigned_abs();
                let digits = format_radix(magnitude, 10, false, &spec);
                let prefix: &[u8] = if negative {
                    b"-"
                } else if spec.plus {
                    b"+"
                } else if spec.space {
                    b" "
                } else {
                    b""
                };
                spec.emit(&mut res, prefix, digits.as_bytes());
            }
            b'u' | b'o' | b'x' | b'X' => {
                let raw: u64 = if length.is_64_bit() {
                    args.next(env)
                } else {
                    let low: u32 = args.next(env);
                    low as u64
                };
                let value = length.narrow_unsigned(raw);
                let radix = match specifier {
                    b'o' => 8,
                    b'u' => 10,
                    _ => 16,
                };
                let digits = format_radix(value, radix, specifier == b'X', &spec);
                let prefix: &[u8] = if spec.alt {
                    match specifier {
                        b'o' => b"0",
                        b'x' => b"0x",
                        b'X' => b"0X",
                        _ => b"",
                    }
                } else {
                    b""
                };
                // `%#o` must not double the leading zero that precision added.
                let prefix = if specifier == b'o' && digits.starts_with('0') { &b""[..] } else { prefix };
                spec.emit(&mut res, prefix, digits.as_bytes());
            }
            b'p' => {
                let ptr: MutVoidPtr = args.next(env);
                let digits = format!("{:x}", ptr.to_bits());
                spec.emit(&mut res, b"0x", digits.as_bytes());
            }
            b'n' => {
                // Deliberately a no-op: storing into a guest pointer that a buggy
                // caller computed could corrupt guest memory, and no Mythroad game
                // relies on the byte count.
                let _: ConstPtr<u8> = args.next(env);
            }
            b'f' | b'F' => {
                let float: f64 = args.next(env);
                let float = if length == Length::Long { float } else { float as f32 as f64 };
                let precision = spec.precision.unwrap_or(6).min(MAX_PRINTF_PAD);
                let mut text = f_format(float, precision);
                if specifier == b'F' {
                    text.make_ascii_uppercase();
                }
                spec.emit_float(&mut res, float, text, precision);
            }
            b'e' | b'E' => {
                let float: f64 = args.next(env);
                let float = if length == Length::Long { float } else { float as f32 as f64 };
                let precision = spec.precision.unwrap_or(6).min(MAX_PRINTF_PAD);
                let mut text = e_format(float, precision);
                if specifier == b'E' {
                    text.make_ascii_uppercase();
                }
                spec.emit(&mut res, float_sign_prefix(float, &spec), text.as_bytes());
            }
            b'g' | b'G' => {
                let float: f64 = args.next(env);
                let float = if length == Length::Long { float } else { float as f32 as f64 };
                // Reference https://en.cppreference.com/w/c/io/vfprintf
                let p: i32 = match spec.precision {
                    Some(0) => 1,
                    Some(p) => (p.min(MAX_PRINTF_PAD)).try_into().unwrap_or(MAX_PRINTF_PAD as i32),
                    None => 6,
                };
                let x: i32 = if !float.is_finite() || float == 0.0 {
                    0
                } else {
                    float.abs().log10().floor() as i32
                };
                let mut body = if !float.is_finite() {
                    f_format(float, 0)
                } else if p > x && x >= -4 {
                    let precision: usize = p.saturating_sub(x).saturating_sub(1).max(0) as usize;
                    let text = f_format(float, precision.min(MAX_PRINTF_PAD));
                    let trimmed = if text.contains('.') {
                        text.trim_end_matches('0').trim_end_matches('.')
                    } else {
                        &text
                    };
                    trimmed.to_string()
                } else {
                    let precision: usize = p.saturating_sub(1).max(0) as usize;
                    e_format(float, precision.min(MAX_PRINTF_PAD))
                };
                if specifier == b'G' {
                    body.make_ascii_uppercase();
                }
                spec.emit(&mut res, float_sign_prefix(float, &spec), body.as_bytes());
            }
            // Unknown conversion: emit it verbatim instead of aborting the guest.
            // Newlib prints the unparsed sequence; a game using a non-standard or
            // locale-specific specifier must never take down the whole emulator.
            _ => {
                log!(
                    "Warning: printf: unsupported format character '{}' in {:?}",
                    specifier as char,
                    encoding::gb_to_utf8_string(env.mem.cstr_at(format))
                );
                res.push(b'%');
                res.push(specifier);
            }
        }
    }

    log_dbg!("=> {:?}", encoding::gb_to_utf8_string(&res));

    res
}

/// Sign prefix for floating point conversions (`+`/space flags, negative zero included).
fn float_sign_prefix(float: f64, spec: &Spec) -> &'static [u8] {
    if float.is_sign_negative() {
        b"-"
    } else if spec.plus {
        b"+"
    } else if spec.space {
        b" "
    } else {
        b""
    }
}

impl Spec {
    fn emit_float(&self, out: &mut Vec<u8>, float: f64, body: String, _precision: usize) {
        let body = if float.is_sign_negative() && body.starts_with('-') {
            body[1..].to_string()
        } else {
            body
        };
        self.emit(out, float_sign_prefix(float, self), body.as_bytes());
    }
}

fn f_format(float: f64, precision: usize) -> String {
    format!("{float:.precision$}")
}

fn e_format(float: f64, precision: usize) -> String {
    let exponent = if float == 0.0 {
        0.0
    } else {
        float.abs().log10().floor()
    };
    let mantissa = float.abs() / 10f64.powf(exponent);
    format!("{mantissa:.precision$}e{exponent:+03}")
}

pub(crate) fn sprintf(
    env: &mut Environment,
    dest: MutPtr<u8>,
    format: ConstPtr<u8>,
    args: DotDotDot,
) -> i32 {
    let res = printf_inner(env, format, args.start());

    log_dbg!("sprintf({:?}, {:?}, ...)", dest, format);

    if dest.is_null() || dest.to_bits() >= crate::mem::LINEAR_MEMORY_SIZE {
        log!("Warning: sprintf invalid dest {:?}", dest);
        return -1;
    }
    let avail = (crate::mem::LINEAR_MEMORY_SIZE - dest.to_bits()) as usize;
    let write_len = res.len().min(avail.saturating_sub(1));
    let dest_slice = env
        .mem
        .bytes_at_mut(dest, (write_len + 1) as u32);
    dest_slice[..write_len].copy_from_slice(&res[..write_len]);
    dest_slice[write_len] = b'\0';

    write_len.try_into().unwrap_or(i32::MAX)
}

pub(crate) fn printf(env: &mut Environment, format: ConstPtr<u8>, args: DotDotDot) -> i32 {
    let res = printf_inner(env, format, args.start());
    // TODO: I/O error handling
    let text = encoding::gb_to_utf8_string(&res);
    let _ = std::io::stdout().write_all(text.as_bytes());
    res.len().try_into().unwrap()
}

#[cfg(test)]
#[path = "printf_tests.rs"]
mod tests;
