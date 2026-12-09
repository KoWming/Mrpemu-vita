//! Authenticated encryption for persistent MopO account credentials (`mopo_account.json`).
//!
//! Uses standard RFC 8439 ChaCha20 + RFC 2104 HMAC-SHA256 (Encrypt-then-MAC) with
//! HKDF-SHA256 per-field key derivation (`"account"` vs `"password"`), a fresh 96-bit
//! random nonce on every save, and a local per-installation 256-bit master keystore
//! (`.mopo_keystore`) so `mopo_account.json` never stores plaintext credentials on disk.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const ENC_V1_PREFIX: &str = "enc:v1:";
const KEYSTORE_FILE_NAME: &str = ".mopo_keystore";
const KEYSTORE_MAGIC: &[u8; 4] = b"MK01";
const KEYSTORE_LEN: usize = 4 + 32 + 32;
const NONCE_LEN: usize = 12;
const MAC_LEN: usize = 32;

// Application-bound 256-bit pepper combined via HKDF-SHA256 with the per-install
// random `.mopo_keystore` secret (neither file nor binary alone yields plaintext).
const APP_PEPPER: [u8; 32] = [
    0x6d, 0x72, 0x70, 0x5f, 0x76, 0x69, 0x74, 0x61, 0x93, 0x4b, 0x1e, 0xd8, 0x27, 0xf1, 0x5c, 0x84,
    0x3a, 0x6e, 0xb9, 0x05, 0x71, 0xc4, 0x2d, 0xe6, 0x48, 0xa3, 0x19, 0x5f, 0x8b, 0xd2, 0x60, 0x37,
];

static RNG_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn is_encrypted_value(value: &str) -> bool {
    value.starts_with(ENC_V1_PREFIX)
}

pub fn keystore_path(data_root: &Path) -> PathBuf {
    data_root.join(KEYSTORE_FILE_NAME)
}

/// Load existing verified 256-bit installation master key if present (never creates one).
pub fn load_existing_master_key(data_root: &Path) -> Option<[u8; 32]> {
    let bytes = fs::read(keystore_path(data_root)).ok()?;
    parse_keystore_bytes(&bytes)
}

/// Load existing verified installation master key, or generate and persist a fresh 256-bit key.
pub fn load_or_create_master_key(data_root: &Path) -> Result<[u8; 32], String> {
    let path = keystore_path(data_root);
    if let Ok(bytes) = fs::read(&path) {
        if let Some(key) = parse_keystore_bytes(&bytes) {
            return Ok(key);
        }
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut key = [0u8; 32];
    fill_random_bytes(&mut key);
    let blob = encode_keystore_bytes(&key);
    write_file_safely(&path, &blob).map_err(|e| format!("保存冒泡密钥文件失败: {e}"))?;
    Ok(key)
}

fn encode_keystore_bytes(key: &[u8; 32]) -> [u8; KEYSTORE_LEN] {
    let tag = hmac_sha256_slices(&APP_PEPPER, &[KEYSTORE_MAGIC, key]);
    let mut out = [0u8; KEYSTORE_LEN];
    out[..4].copy_from_slice(KEYSTORE_MAGIC);
    out[4..36].copy_from_slice(key);
    out[36..68].copy_from_slice(&tag);
    out
}

fn parse_keystore_bytes(bytes: &[u8]) -> Option<[u8; 32]> {
    if bytes.len() != KEYSTORE_LEN || &bytes[..4] != KEYSTORE_MAGIC {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes[4..36]);
    let expected = hmac_sha256_slices(&APP_PEPPER, &[KEYSTORE_MAGIC, &key]);
    if !ct_eq(&expected, &bytes[36..68]) {
        key.fill(0);
        return None;
    }
    Some(key)
}

/// Encrypt a single credential field (`"account"` or `"password"`) using ChaCha20 + HMAC-SHA256.
/// Empty strings remain `""` so unset passwords store no secret payload.
pub fn encrypt_field(master_key: &[u8; 32], field_name: &str, plaintext: &str) -> String {
    if plaintext.is_empty() {
        return String::new();
    }
    let mut nonce = [0u8; NONCE_LEN];
    fill_random_bytes(&mut nonce);
    encrypt_field_with_nonce(master_key, field_name, plaintext, &nonce)
}

fn encrypt_field_with_nonce(
    master_key: &[u8; 32],
    field_name: &str,
    plaintext: &str,
    nonce: &[u8; NONCE_LEN],
) -> String {
    let (mut enc_key, mut mac_key) = derive_field_keys(master_key, field_name);
    let mut ciphertext = plaintext.as_bytes().to_vec();
    chacha20_xor(&enc_key, nonce, 1, &mut ciphertext);
    let tag = hmac_sha256_slices(
        &mac_key,
        &[
            ENC_V1_PREFIX.as_bytes(),
            field_name.as_bytes(),
            &[0u8],
            nonce,
            &ciphertext,
        ],
    );
    enc_key.fill(0);
    mac_key.fill(0);

    let mut payload = Vec::with_capacity(NONCE_LEN + ciphertext.len() + MAC_LEN);
    payload.extend_from_slice(nonce);
    payload.extend_from_slice(&ciphertext);
    payload.extend_from_slice(&tag);
    let mut out = String::with_capacity(ENC_V1_PREFIX.len() + (payload.len() * 4 + 2) / 3);
    out.push_str(ENC_V1_PREFIX);
    out.push_str(&base64url_encode(&payload));
    out
}

/// Decrypt and authenticate a stored `"enc:v1:..."` field for `field_name`.
pub fn decrypt_field(
    master_key: &[u8; 32],
    field_name: &str,
    encoded: &str,
) -> Result<String, &'static str> {
    let Some(b64) = encoded.strip_prefix(ENC_V1_PREFIX) else {
        return Err("missing enc:v1 prefix");
    };
    let payload = base64url_decode(b64).ok_or("invalid base64url payload")?;
    if payload.len() < NONCE_LEN + MAC_LEN {
        return Err("truncated encrypted payload");
    }
    let nonce: [u8; NONCE_LEN] = payload[..NONCE_LEN]
        .try_into()
        .map_err(|_| "invalid nonce length")?;
    let ct_end = payload.len() - MAC_LEN;
    let ciphertext = &payload[NONCE_LEN..ct_end];
    let tag = &payload[ct_end..];

    let (mut enc_key, mut mac_key) = derive_field_keys(master_key, field_name);
    let expected_tag = hmac_sha256_slices(
        &mac_key,
        &[
            ENC_V1_PREFIX.as_bytes(),
            field_name.as_bytes(),
            &[0u8],
            &nonce,
            ciphertext,
        ],
    );
    mac_key.fill(0);
    if !ct_eq(&expected_tag, tag) {
        enc_key.fill(0);
        return Err("authentication tag mismatch");
    }

    let mut plain = ciphertext.to_vec();
    chacha20_xor(&enc_key, &nonce, 1, &mut plain);
    enc_key.fill(0);
    String::from_utf8(plain).map_err(|_| "decrypted payload is not valid UTF-8")
}

fn derive_field_keys(master_key: &[u8; 32], field_name: &str) -> ([u8; 32], [u8; 32]) {
    // HKDF-Extract + HKDF-Expand (RFC 5869) with domain separation per field.
    let mut prk = hmac_sha256(&APP_PEPPER, master_key);
    let enc_key = hmac_sha256_slices(
        &prk,
        &[b"mrp-mopo-cred-v1:enc:", field_name.as_bytes(), &[0x01]],
    );
    let mac_key = hmac_sha256_slices(
        &prk,
        &[b"mrp-mopo-cred-v1:mac:", field_name.as_bytes(), &[0x01]],
    );
    prk.fill(0);
    (enc_key, mac_key)
}

/// Write `data` atomically via sibling `.tmp` + rename, falling back cleanly if the
/// target filesystem refuses replacing an existing file on rename.
pub fn write_file_safely(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp_name = path
        .file_name()
        .map(|n| format!("{}.tmp", n.to_string_lossy()))
        .unwrap_or_else(|| "mopo.tmp".to_owned());
    let tmp_path = match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };
    fs::write(&tmp_path, data)?;
    if fs::rename(&tmp_path, path).is_ok() {
        return Ok(());
    }
    let write_res = fs::write(path, data);
    let _ = fs::remove_file(&tmp_path);
    write_res
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Fill `out` with fresh cryptographic randomness drawn from OS/Vita `RandomState`
/// (`sceKernelGetRandomNumber` on PS Vita, `getrandom`/OS CSPRNG on desktop) mixed via SHA-256.
fn fill_random_bytes(out: &mut [u8]) {
    let mut offset = 0usize;
    while offset < out.len() {
        let mut seed = [0u8; 64];
        let seq = RNG_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mono_ns = Instant::now().elapsed().as_nanos();
        let stack_addr = (&seed as *const [u8; 64] as usize) as u64;

        // Pull 256 bits from 4 fresh OS-seeded RandomState instances.
        for chunk in 0..4usize {
            let rs = RandomState::new();
            let mut h = rs.build_hasher();
            h.write_u64(seq);
            h.write_usize(chunk);
            h.write_u64(stack_addr);
            seed[chunk * 8..(chunk + 1) * 8].copy_from_slice(&h.finish().to_le_bytes());
        }
        seed[32..40].copy_from_slice(&seq.to_le_bytes());
        seed[40..56].copy_from_slice(&now_ns.to_le_bytes());
        seed[56..64].copy_from_slice(&(mono_ns as u64 ^ stack_addr).to_le_bytes());

        let block = sha256(&seed);
        seed.fill(0);
        let take = (out.len() - offset).min(block.len());
        out[offset..offset + take].copy_from_slice(&block[..take]);
        offset += take;
    }
}

// --- Standard Cryptographic Primitives (Zero External Dependencies) ---

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    hmac_sha256_slices(key, &[msg])
}

fn hmac_sha256_slices(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    key_block.fill(0);

    let mut inner = Sha256::new();
    inner.update(&ipad);
    for part in parts {
        inner.update(part);
    }
    let inner_hash = inner.finalize();
    ipad.fill(0);

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    opad.fill(0);
    outer.finalize()
}

#[inline]
fn chacha_qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(16);

    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(12);

    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(8);

    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x61707865;
    state[1] = 0x3320646e;
    state[2] = 0x79622d32;
    state[3] = 0x6b206574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes([
            key[i * 4],
            key[i * 4 + 1],
            key[i * 4 + 2],
            key[i * 4 + 3],
        ]);
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes([
            nonce[i * 4],
            nonce[i * 4 + 1],
            nonce[i * 4 + 2],
            nonce[i * 4 + 3],
        ]);
    }

    let mut working = state;
    for _ in 0..10 {
        chacha_qr(&mut working, 0, 4, 8, 12);
        chacha_qr(&mut working, 1, 5, 9, 13);
        chacha_qr(&mut working, 2, 6, 10, 14);
        chacha_qr(&mut working, 3, 7, 11, 15);
        chacha_qr(&mut working, 0, 5, 10, 15);
        chacha_qr(&mut working, 1, 6, 11, 12);
        chacha_qr(&mut working, 2, 7, 8, 13);
        chacha_qr(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(state[i]);
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], initial_counter: u32, data: &mut [u8]) {
    let mut counter = initial_counter;
    for chunk in data.chunks_mut(64) {
        let mut block = chacha20_block(key, counter, nonce);
        for (dst, &ks) in chunk.iter_mut().zip(block.iter()) {
            *dst ^= ks;
        }
        block.fill(0);
        counter = counter.wrapping_add(1);
    }
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = b64url_val(bytes[i])? as u32;
        let b = b64url_val(bytes[i + 1])? as u32;
        let c = b64url_val(bytes[i + 2])? as u32;
        let d = b64url_val(bytes[i + 3])? as u32;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    let rem = bytes.len() - i;
    if rem == 2 {
        let a = b64url_val(bytes[i])? as u32;
        let b = b64url_val(bytes[i + 1])? as u32;
        out.push(((a << 2) | (b >> 4)) as u8);
    } else if rem == 3 {
        let a = b64url_val(bytes[i])? as u32;
        let b = b64url_val(bytes[i + 1])? as u32;
        let c = b64url_val(bytes[i + 2])? as u32;
        let n = (a << 18) | (b << 12) | (c << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            to_hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            to_hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_vectors() {
        assert_eq!(
            to_hex(&hmac_sha256(&[0x0bu8; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn chacha20_matches_rfc_8439_section_2_4_2_vector() {
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let nonce = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00, 0x00];
        let mut data = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
        chacha20_xor(&key, &nonce, 1, &mut data);
        assert_eq!(
            to_hex(&data),
            concat!(
                "6e2e359a2568f98041ba0728dd0d6981",
                "e97e7aec1d4360c20a27afccfd9fae0b",
                "f91b65c5524733ab8f593dabcd62b357",
                "1639d624e65152ab8f530c359f0861d8",
                "07ca0dbf500d6a6156a38e088a22b65e",
                "52bc514d16ccf806818ce91ab7793736",
                "5af90bbf74a35be6b40b8eedf2785e42",
                "874d"
            )
        );
    }

    #[test]
    fn encrypt_decrypt_roundtrip_random_nonce_tamper_and_field_swap_protection() {
        let master_key = [0x5au8; 32];
        let c1 = encrypt_field(&master_key, "account", "江湖～剑客");
        let c2 = encrypt_field(&master_key, "account", "江湖～剑客");
        assert!(is_encrypted_value(&c1));
        assert_ne!(c1, c2, "fresh random nonce must produce distinct ciphertexts");
        assert!(!c1.contains("江湖"));

        assert_eq!(decrypt_field(&master_key, "account", &c1).unwrap(), "江湖～剑客");
        assert_eq!(decrypt_field(&master_key, "account", &c2).unwrap(), "江湖～剑客");

        // Field swap must fail authentication!
        assert!(decrypt_field(&master_key, "password", &c1).is_err());

        // Flipping 1 bit in decoded payload must fail authentication!
        let mut raw = base64url_decode(c1.strip_prefix(ENC_V1_PREFIX).unwrap()).unwrap();
        raw[13] ^= 0x01;
        let tampered = format!("{ENC_V1_PREFIX}{}", base64url_encode(&raw));
        assert!(decrypt_field(&master_key, "account", &tampered).is_err());

        // Wrong master key must fail authentication!
        let wrong_key = [0xa5u8; 32];
        assert!(decrypt_field(&wrong_key, "account", &c1).is_err());
    }

    #[test]
    fn keystore_roundtrip_and_tamper_rejection() {
        let dir = std::env::temp_dir().join(format!("mrp-keystore-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(load_existing_master_key(&dir).is_none());
        let k1 = load_or_create_master_key(&dir).unwrap();
        let k2 = load_or_create_master_key(&dir).unwrap();
        assert_eq!(k1, k2);
        assert_eq!(load_existing_master_key(&dir), Some(k1));

        // Corrupt 1 byte of keystore -> integrity verification rejects it cleanly.
        let path = keystore_path(&dir);
        let mut bytes = fs::read(&path).unwrap();
        bytes[10] ^= 0x80;
        fs::write(&path, &bytes).unwrap();
        assert!(load_existing_master_key(&dir).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
