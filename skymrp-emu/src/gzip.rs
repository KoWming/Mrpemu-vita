/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
const MAX_GZIP_OUTPUT_SIZE: usize = 1024 * 1024;
pub const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

pub fn is_gzip(data: &[u8]) -> bool { data.starts_with(&GZIP_MAGIC) }

pub fn decompress_if_needed(data: &[u8]) -> Result<Vec<u8>, String> {
    if is_gzip(data) { ungzip(data) } else { Ok(data.to_vec()) }
}

pub fn ungzip(data: &[u8]) -> Result<Vec<u8>, String> { decode(data, false) }

/// Legacy MRP resource compatibility: tolerate only a trailer CRC mismatch.
/// This does NOT prove that the bytes are intact; equal length cannot detect
/// same-size corruption. Validate header, exact DEFLATE completion/consumption
/// and ISIZE, bound memory, and warn when accepting an unchecked resource.
/// The explicit mr_unzip API continues to use strict CRC verification.
pub fn ungzip_lenient(data: &[u8]) -> Result<Vec<u8>, String> { decode(data, true) }

fn payload_start(data: &[u8], footer: usize) -> Result<usize, String> {
    if !is_gzip(data) || data.len() < 18 { return Err("invalid or truncated gzip header".into()); }
    if data[2] != 8 || data[3] & 0xe0 != 0 { return Err("unsupported gzip method or reserved flags".into()); }
    let header = &data[..footer];
    let flags = data[3];
    let mut position = 10;
    if flags & 4 != 0 {
        let field = header.get(position..position+2).ok_or("truncated gzip extra length")?;
        let length = u16::from_le_bytes([field[0],field[1]]) as usize;
        position += 2;
        header.get(position..position+length).ok_or("truncated gzip extra field")?;
        position += length;
    }
    for flag in [8,16] {
        if flags & flag != 0 {
            let tail = header.get(position..).ok_or("truncated gzip header string")?;
            position += tail.iter().position(|&b| b==0).ok_or("unterminated gzip header string")?+1;
        }
    }
    if flags & 2 != 0 {
        let stored = header.get(position..position+2).ok_or("truncated gzip header CRC")?;
        let mut crc = crc32fast::Hasher::new();
        crc.update(&header[..position]);
        if (crc.finalize() as u16) != u16::from_le_bytes([stored[0],stored[1]]) {
            return Err("gzip header CRC mismatch".into());
        }
        position+=2;
    }
    if position > footer { return Err("truncated gzip header".into()); }
    Ok(position)
}

fn decode(data: &[u8], allow_bad_crc: bool) -> Result<Vec<u8>, String> {
    if data.len()<18 { return Err("gzip data is too small".into()); }
    let footer=data.len()-8;
    let start=payload_start(data,footer)?;
    let expected=u32::from_le_bytes(data[footer+4..].try_into().unwrap()) as usize;
    if expected==0 || expected>MAX_GZIP_OUTPUT_SIZE {
        return Err(format!("gzip original size {expected} outside 1..={MAX_GZIP_OUTPUT_SIZE}"));
    }
    // A forged small ISIZE cannot cause unbounded allocation during inflate.
    // One extra byte distinguishes output overflow from exact stream end.
    let mut output=vec![0;expected+1];
    let mut decoder=flate2::Decompress::new(false);
    let status=decoder.decompress(&data[start..footer],&mut output,flate2::FlushDecompress::Finish)
        .map_err(|err|format!("gzip decode failed: {err}"))?;
    if status!=flate2::Status::StreamEnd {
        return Err("incomplete DEFLATE stream or output exceeds declared size".into());
    }
    if decoder.total_in() as usize != footer-start {
        return Err("trailing data before gzip trailer".into());
    }
    if decoder.total_out() as usize != expected {
        return Err(format!("gzip output size mismatch: expected {expected}, got {}",decoder.total_out()));
    }
    output.truncate(expected);
    let stored = u32::from_le_bytes(data[footer..footer+4].try_into().unwrap());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&output);
    let computed_crc = crc.finalize();
    if computed_crc != stored {
        if !allow_bad_crc { return Err("gzip payload CRC mismatch".into()); }
        log!("MRP: gzip CRC mismatch (stored {stored:#010x}, computed {computed_crc:#010x}); legacy resource accepted, content integrity NOT verified");
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn gzip(payload: &[u8])->Vec<u8> {
        let mut enc=flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::default());
        enc.write_all(payload).unwrap();enc.finish().unwrap()
    }
    #[test] fn valid_and_legacy_crc_paths_are_distinct() {
        let text=b"package resource";
        let mut data=gzip(text);
        assert_eq!(ungzip(&data).unwrap(),text);
        assert_eq!(ungzip_lenient(&data).unwrap(),text);
        let crc=data.len()-8;data[crc]^=0xff;
        assert!(ungzip(&data).is_err());
        assert_eq!(ungzip_lenient(&data).unwrap(),text);
    }
    #[test] fn malformed_headers_never_panic_or_consume_footer() {
        let base=gzip(b"hello");
        for end in 0..base.len() { assert!(ungzip_lenient(&base[..end]).is_err()); }
        for (index,value) in [(2,0),(3,0x20)] {
            let mut bad=base.clone();bad[index]=value;assert!(ungzip_lenient(&bad).is_err());
        }
        let mut bad=base.clone();bad[3]=4|8;bad[10]=255;bad[11]=255;
        assert!(ungzip_lenient(&bad).is_err()); // formerly panicked in data[position..]
        let mut bad=base.clone();bad[3]=8;
        let footer=bad.len()-8;bad[10..footer].fill(1);
        assert!(ungzip_lenient(&bad).is_err()); // footer NUL isn't header terminator
    }
    #[test] fn output_bomb_and_trailing_bytes_are_rejected() {
        let mut data=gzip(&vec![0;MAX_GZIP_OUTPUT_SIZE+100]);
        let len=data.len();data[len-4..].copy_from_slice(&4u32.to_le_bytes());
        assert!(ungzip_lenient(&data).is_err());
        let mut data=gzip(b"hello");let footer=data.len()-8;
        data.insert(footer,0);assert!(ungzip_lenient(&data).is_err());
        let mut data=gzip(b"hello");let len=data.len();data[len-4..].copy_from_slice(&99u32.to_le_bytes());
        assert!(ungzip_lenient(&data).is_err());
    }
    #[test] fn missing_deflate_end_is_rejected_even_at_expected_length() {
        // Stored DEFLATE block emits "a" but BFINAL=0, so a second block is
        // required. Its output length and trailer are correct, not its stream.
        let mut data=vec![0x1f,0x8b,8,0,0,0,0,0,0,255,0,1,0,0xfe,0xff,b'a'];
        let mut crc=crc32fast::Hasher::new();crc.update(b"a");
        data.extend_from_slice(&crc.finalize().to_le_bytes());data.extend_from_slice(&1u32.to_le_bytes());
        assert!(ungzip_lenient(&data).is_err());
    }
    #[test] fn optional_headers_and_header_crc_are_validated() {
        let base=gzip(b"hello");let mut data=base[..10].to_vec();data[3]=4|8|16|2;
        data.extend_from_slice(&[2,0,23,42]);data.extend_from_slice(b"file\0comment\0");
        let mut crc=crc32fast::Hasher::new();crc.update(&data);let offset=data.len();
        data.extend_from_slice(&(crc.finalize() as u16).to_le_bytes());data.extend_from_slice(&base[10..]);
        assert_eq!(ungzip_lenient(&data).unwrap(),b"hello");
        data[offset]^=1;assert!(ungzip_lenient(&data).is_err());
    }
}
