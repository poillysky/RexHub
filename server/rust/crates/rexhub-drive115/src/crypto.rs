//! Pure-Rust port of the algorithms in `p115cipher` (0.0.6) and `p115cipher.util`.
//!
//! Compatibility notes:
//! - AES-CBC uses 115's custom padding (`pad_size = (-len) & 15`): multiples of 16
//!   (including empty input) get NO padding; unpadding only strips 1..=15 bytes and
//!   leaves other outputs unchanged. Decrypt truncates ciphertext to a multiple of 16
//!   and errors on an empty decrypted buffer (Python `_unpad` raises `IndexError`).
//! - `rsa_encrypt` returns base64 ASCII bytes. `rand_key` branch selection is explicit:
//!   `rsa_encrypt` / `rsa_decrypt` use the default `RSA_KEY` outer XOR key, while
//!   `rsa_encrypt_with_rand_key` / `rsa_decrypt_with_rand_key` mirror passing an explicit
//!   `rand_key` object in Python (which runs `rsa_gen_key`, even for 16 zero bytes).
//! - Upstream `rsa_decrypt_with_pubkey` computes `pow(c, e, n)` with the PUBLIC exponent
//!   `e` and strips everything through the first zero byte. It is intended for 115 server
//!   responses signed with the server's private key, so decrypting our own `rsa_encrypt`
//!   output does NOT round-trip in general. Both behaviors are reproduced faithfully.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use aes::{Aes128, Aes192, Aes256};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use crc32fast::Hasher as Crc32;
use md5::Md5;
use num_bigint::BigUint;
use num_traits::Zero;
use p224::elliptic_curve::sec1::ToEncodedPoint;
use p224::{PublicKey, SecretKey};
use rand::rngs::OsRng;
use serde::Serialize;
use sha1::{Digest, Sha1};
use thiserror::Error;

pub use crate::constants::{
    AES_IV, AES_KEY, AES_PUBKEY, CRC_SALT, MD5_SALT, RSA_KEY, RSA_RAND_KEY,
};
use crate::constants::{ECDH_REMOTE_PUBKEY, G_KEY_L, G_KTS, RSA_PUBKEY_E, RSA_PUBKEY_N_BYTES};
use crate::pickcode::parse_py_int;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("invalid key length: {0} (expected 16, 24 or 32)")]
    InvalidKeyLength(usize),
    #[error("invalid IV length: {0} (expected 16)")]
    InvalidIvLength(usize),
    #[error("empty decrypted buffer during unpadding (Python IndexError)")]
    EmptyUnpadInput,
    #[error("invalid base64 data: {0}")]
    Base64(String),
    #[error("RSA decryption failed: no zero separator byte in modulus output")]
    RsaPaddingNotFound,
    #[error("RSA block size too small for 11-byte header")]
    InvalidRsaBlockSize,
    #[error("invalid RSA key or modulus")]
    InvalidRsaModulus,
    #[error("rsa_gen_key rand_key too short ({0}) or sk_len out of table range")]
    InvalidRandKeyLength(usize),
    #[error("token data too short to index byte 39")]
    TokenTooShort,
    #[error("pubkey or key material invalid: {0}")]
    InvalidEcdhKey(&'static str),
    #[error("LZ4 block/container decompression failed")]
    Lz4Decompression,
    #[error("field {0:?} must be ASCII")]
    NonAsciiField(&'static str),
    #[error("missing required field {0:?}")]
    MissingField(&'static str),
    #[error("invalid numeric field value {0:?}")]
    InvalidNumber(String),
    #[error("timestamp {0} does not fit in uint32 little-endian")]
    TimestampOutOfRange(i64),
    #[error("system clock before unix epoch")]
    SystemTimeBeforeEpoch,
}

fn check_key_iv(key: &[u8], iv: &[u8]) -> Result<(), CryptoError> {
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err(CryptoError::InvalidKeyLength(key.len()));
    }
    if iv.len() != 16 {
        return Err(CryptoError::InvalidIvLength(iv.len()));
    }
    Ok(())
}

/// 115 `_pad`: appends `pad_size` bytes of value `pad_size` where
/// `pad_size = (-len) & 15`; returns input unchanged when already block-aligned.
pub fn pad(data: &[u8]) -> Vec<u8> {
    let pad_size = data.len().wrapping_neg() & 15;
    let mut out = Vec::with_capacity(data.len() + pad_size);
    out.extend_from_slice(data);
    out.resize(data.len() + pad_size, pad_size as u8);
    out
}

/// 115 `_unpad`: strips trailing 1..15 byte padding only when all match;
/// otherwise returns input unchanged. Errors on empty input (`view[-1]`).
pub fn unpad(data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let Some(&last) = data.last() else {
        return Err(CryptoError::EmptyUnpadInput);
    };
    let pad_size = last as usize;
    if (1..16).contains(&pad_size) && data.len() >= pad_size {
        let tail = &data[data.len() - pad_size..];
        if tail.iter().all(|&b| b as usize == pad_size) {
            return Ok(data[..data.len() - pad_size].to_vec());
        }
    }
    Ok(data.to_vec())
}

macro_rules! cbc_encrypt_blocks {
    ($cipher_ty:ty, $data:expr, $key:expr, $iv:expr) => {{
        let cipher = <$cipher_ty>::new_from_slice($key)
            .map_err(|_| CryptoError::InvalidKeyLength($key.len()))?;
        let mut prev = [0u8; 16];
        prev.copy_from_slice($iv);
        let mut out = Vec::with_capacity($data.len());
        for chunk in $data.chunks_exact(16) {
            let mut block = GenericArray::clone_from_slice(chunk);
            for i in 0..16 {
                block[i] ^= prev[i];
            }
            cipher.encrypt_block(&mut block);
            prev.copy_from_slice(&block);
            out.extend_from_slice(block.as_slice());
        }
        out
    }};
}

macro_rules! cbc_decrypt_blocks {
    ($cipher_ty:ty, $data:expr, $key:expr, $iv:expr) => {{
        let cipher = <$cipher_ty>::new_from_slice($key)
            .map_err(|_| CryptoError::InvalidKeyLength($key.len()))?;
        let mut prev = [0u8; 16];
        prev.copy_from_slice($iv);
        let mut out = Vec::with_capacity($data.len());
        for chunk in $data.chunks_exact(16) {
            let mut block = GenericArray::clone_from_slice(chunk);
            cipher.decrypt_block(&mut block);
            for i in 0..16 {
                block[i] ^= prev[i];
            }
            prev.copy_from_slice(chunk);
            out.extend_from_slice(block.as_slice());
        }
        out
    }};
}

/// `util.aes_cbc_encrypt` with custom non-full-block-only PKCS#7 padding.
pub fn aes_cbc_encrypt(data: &[u8], key: &[u8], iv: &[u8]) -> Result<Vec<u8>, CryptoError> {
    check_key_iv(key, iv)?;
    let padded = pad(data);
    Ok(match key.len() {
        16 => cbc_encrypt_blocks!(Aes128, &padded, key, iv),
        24 => cbc_encrypt_blocks!(Aes192, &padded, key, iv),
        _ => cbc_encrypt_blocks!(Aes256, &padded, key, iv),
    })
}

/// `util.aes_cbc_decrypt`: truncates input to 16-byte multiples, decrypts, and
/// applies lenient `_unpad`.
pub fn aes_cbc_decrypt(cipher_data: &[u8], key: &[u8], iv: &[u8]) -> Result<Vec<u8>, CryptoError> {
    check_key_iv(key, iv)?;
    let trunc_len = cipher_data.len() & !15;
    let view = &cipher_data[..trunc_len];
    let decrypted = match key.len() {
        16 => cbc_decrypt_blocks!(Aes128, view, key, iv),
        24 => cbc_decrypt_blocks!(Aes192, view, key, iv),
        _ => cbc_decrypt_blocks!(Aes256, view, key, iv),
    };
    unpad(&decrypted)
}

pub fn ecdh_aes_encrypt(data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    aes_cbc_encrypt(data, &AES_KEY, &AES_IV)
}

pub fn ecdh_aes_encrypt_with_key_iv(
    data: &[u8],
    aes_key: &[u8],
    aes_iv: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    aes_cbc_encrypt(data, aes_key, aes_iv)
}

/// Decrypts AES-CBC then decompresses the custom LZ4 container
/// (`[uint16_le block_len][LZ4 raw block]` repeated).
pub fn ecdh_aes_decrypt(cipher_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let plain = aes_cbc_decrypt(cipher_data, &AES_KEY, &AES_IV)?;
    lz4_decompress(&plain)
}

pub fn ecdh_aes_decrypt_with_key_iv(
    cipher_data: &[u8],
    aes_key: &[u8],
    aes_iv: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let plain = aes_cbc_decrypt(cipher_data, aes_key, aes_iv)?;
    lz4_decompress(&plain)
}

/// Mirrors `content_maybe_decrypt` in `p115client.client`: JSON-looking payloads
/// (`{}`, `[]`, `""` boundaries) are returned as-is, otherwise ECDH-AES/LZ4-decrypted.
pub fn content_maybe_decrypt(content: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let plain_json = if content.is_empty() {
        false
    } else {
        matches!(
            (content[0], content[content.len() - 1]),
            (b'{', b'}') | (b'[', b']') | (b'"', b'"')
        )
    };
    if plain_json {
        Ok(content.to_vec())
    } else {
        ecdh_aes_decrypt(content)
    }
}

/// Pure-Rust LZ4 raw block decompressor matching the pure-Python fallback logic
/// in `util.py`, bounded by `max_out` bytes (as `LZ4_decompress_safe(..., 0x2000)`).
pub fn lz4_block_decompress(source: &[u8], max_out: usize) -> Result<Vec<u8>, CryptoError> {
    let mut src_ptr = 0usize;
    let mut dest: Vec<u8> = Vec::new();
    let src_len = source.len();

    while src_ptr < src_len {
        let token = source[src_ptr];
        src_ptr += 1;
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let b = *source.get(src_ptr).ok_or(CryptoError::Lz4Decompression)?;
                src_ptr += 1;
                lit_len = lit_len
                    .checked_add(b as usize)
                    .ok_or(CryptoError::Lz4Decompression)?;
                if b != 255 {
                    break;
                }
            }
        }
        if lit_len > 0 {
            let end = src_ptr
                .checked_add(lit_len)
                .ok_or(CryptoError::Lz4Decompression)?;
            if end > src_len || dest.len() + lit_len > max_out {
                return Err(CryptoError::Lz4Decompression);
            }
            dest.extend_from_slice(&source[src_ptr..end]);
            src_ptr = end;
        }
        if src_ptr >= src_len {
            break;
        }
        if src_ptr + 2 > src_len {
            return Err(CryptoError::Lz4Decompression);
        }
        let offset = source[src_ptr] as usize | ((source[src_ptr + 1] as usize) << 8);
        src_ptr += 2;
        if offset == 0 || offset > dest.len() {
            return Err(CryptoError::Lz4Decompression);
        }
        let mut match_len = (token & 0x0f) as usize;
        if match_len == 15 {
            loop {
                let b = *source.get(src_ptr).ok_or(CryptoError::Lz4Decompression)?;
                src_ptr += 1;
                match_len = match_len
                    .checked_add(b as usize)
                    .ok_or(CryptoError::Lz4Decompression)?;
                if b != 255 {
                    break;
                }
            }
        }
        match_len += 4;
        if dest.len() + match_len > max_out {
            return Err(CryptoError::Lz4Decompression);
        }
        let match_pos = dest.len() - offset;
        for i in 0..match_len {
            let b = dest[match_pos + i];
            dest.push(b);
        }
    }
    Ok(dest)
}

/// `util.lz4_decompress`: repeated `[uint16_le compressed_len][block]`.
/// Stops when fewer than 3 bytes remain or a zero block length is encountered.
pub fn lz4_decompress(source: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut src = source;
    let mut data = Vec::new();
    while src.len() > 2 {
        let block_len = src[0] as usize | ((src[1] as usize) << 8);
        if block_len == 0 {
            break;
        }
        let total = (block_len + 2).min(src.len());
        data.extend_from_slice(&lz4_block_decompress(&src[2..total], 0x2000)?);
        src = &src[total..];
    }
    Ok(data)
}

fn segment_xor_big_endian(out: &mut Vec<u8>, src_seg: &[u8], key: &[u8]) {
    // Mirrors `bytes_xor(src, key, size)` which first slices `key[:size]`, interprets
    // both big-endian, and formats the result into `size` bytes (left-padded if short).
    let s = src_seg.len();
    let klen = key.len().min(s);
    let s_off = s - klen;
    out.extend_from_slice(&src_seg[..s_off]);
    for i in 0..klen {
        out.push(src_seg[s_off + i] ^ key[i]);
    }
}

/// Exact port of `util.xor` (default big-endian byteorder):
/// leading `len(src) & 3` bytes XOR `key[:rem]`, then steps of `len(key)` bytes
/// restarting `key[:s]` from index 0 at every step boundary.
pub fn xor_bytes(src: &[u8], key: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if key.is_empty() {
        return Err(CryptoError::InvalidRandKeyLength(0));
    }
    let rem = src.len() & 3;
    let mut out = Vec::with_capacity(src.len());
    if rem > 0 {
        segment_xor_big_endian(&mut out, &src[..rem], key);
    }
    let klen = key.len();
    let mut start = rem;
    while start < src.len() {
        let end = (start + klen).min(src.len());
        segment_xor_big_endian(&mut out, &src[start..end], key);
        start = end;
    }
    Ok(out)
}

pub fn rsa_gen_key(rand_key: &[u8], sk_len: usize) -> Result<Vec<u8>, CryptoError> {
    if sk_len == 0 {
        return Ok(Vec::new());
    }
    if rand_key.len() < sk_len {
        return Err(CryptoError::InvalidRandKeyLength(rand_key.len()));
    }
    let mut xor_key = vec![0u8; sk_len];
    let mut length = sk_len
        .checked_mul(sk_len - 1)
        .ok_or(CryptoError::InvalidRandKeyLength(rand_key.len()))?;
    let mut index = 0usize;
    for (i, item) in xor_key.iter_mut().enumerate() {
        let g_byte = *G_KTS
            .get(index)
            .ok_or(CryptoError::InvalidRandKeyLength(rand_key.len()))?;
        let l_byte = *G_KTS
            .get(length)
            .ok_or(CryptoError::InvalidRandKeyLength(rand_key.len()))?;
        let x = rand_key[i].wrapping_add(g_byte);
        *item = l_byte ^ x;
        length = length.saturating_sub(sk_len);
        index = index
            .checked_add(sk_len)
            .ok_or(CryptoError::InvalidRandKeyLength(rand_key.len()))?;
    }
    Ok(xor_key)
}

pub fn pad_pkcs1_v1_5(message: &[u8], size: usize) -> BigUint {
    let mut data = Vec::with_capacity(size.max(message.len() + 3));
    data.push(0x00);
    let zeros = size.saturating_sub(2 + message.len());
    data.resize(1 + zeros, 0x02);
    data.push(0x00);
    data.extend_from_slice(message);
    BigUint::from_bytes_be(&data)
}

fn rsa_encrypt_with_params(
    data: &[u8],
    block_size: usize,
    n: &BigUint,
    e: &BigUint,
) -> Result<Vec<u8>, CryptoError> {
    if block_size < 12 {
        return Err(CryptoError::InvalidRsaBlockSize);
    }
    let step = block_size - 11;
    let mut cipher_data = Vec::new();
    if data.is_empty() {
        return Ok(cipher_data);
    }
    for start in (0..data.len()).step_by(step) {
        let end = (start + step).min(data.len());
        let m = pad_pkcs1_v1_5(&data[start..end], block_size);
        let c = m.modpow(e, n);
        let bytes = c.to_bytes_be();
        if bytes.len() > block_size {
            return Err(CryptoError::InvalidRsaModulus);
        }
        cipher_data.resize(cipher_data.len() + (block_size - bytes.len()), 0);
        cipher_data.extend_from_slice(&bytes);
    }
    Ok(cipher_data)
}

pub fn rsa_encrypt_with_pubkey(data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let n = BigUint::from_bytes_be(&RSA_PUBKEY_N_BYTES);
    let e = BigUint::from(RSA_PUBKEY_E);
    rsa_encrypt_with_params(data, 128, &n, &e)
}

fn rsa_decrypt_with_params(
    cipher_data: &[u8],
    block_size: usize,
    n: &BigUint,
    e: &BigUint,
) -> Result<Vec<u8>, CryptoError> {
    if block_size == 0 {
        return Err(CryptoError::InvalidRsaBlockSize);
    }
    let mut data = Vec::new();
    if cipher_data.is_empty() {
        return Ok(data);
    }
    for start in (0..cipher_data.len()).step_by(block_size) {
        let end = (start + block_size).min(cipher_data.len());
        let c = BigUint::from_bytes_be(&cipher_data[start..end]);
        let p = c.modpow(e, n);
        let b = if p.is_zero() {
            Vec::new()
        } else {
            p.to_bytes_be()
        };
        let pos = b
            .iter()
            .position(|&x| x == 0)
            .ok_or(CryptoError::RsaPaddingNotFound)?;
        data.extend_from_slice(&b[pos + 1..]);
    }
    Ok(data)
}

/// Upstream `util.rsa_decrypt_with_pubkey`: `pow(c, e, n)` with public exponent `e`.
pub fn rsa_decrypt_with_pubkey(cipher_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let n = BigUint::from_bytes_be(&RSA_PUBKEY_N_BYTES);
    let e = BigUint::from(RSA_PUBKEY_E);
    rsa_decrypt_with_params(cipher_data, 128, &n, &e)
}

/// Python-compatible `base64.b64decode` (ignores non-alphabet characters by default).
fn py_b64decode(input: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        .collect();
    BASE64_STD
        .decode(&filtered)
        .map_err(|e| CryptoError::Base64(e.to_string()))
}

fn rsa_encrypt_impl(
    data: &[u8],
    rand_key: &[u8],
    outer_key: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let xored = xor_bytes(data, outer_key)?;
    let tmp: Vec<u8> = xored.into_iter().rev().collect();
    let inner = xor_bytes(&tmp, &G_KEY_L)?;
    let mut xor_data = Vec::with_capacity(rand_key.len() + inner.len());
    xor_data.extend_from_slice(rand_key);
    xor_data.extend_from_slice(&inner);
    let encrypted = rsa_encrypt_with_pubkey(&xor_data)?;
    Ok(BASE64_STD.encode(&encrypted).into_bytes())
}

/// `rsa_encrypt(data)` with omitted `rand_key` (default branch: `RSA_KEY`).
/// Returns base64-encoded ASCII bytes.
pub fn rsa_encrypt(data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    rsa_encrypt_impl(data, &RSA_RAND_KEY, &RSA_KEY)
}

/// `rsa_encrypt(data, rand_key=rand_key)` with explicit `rand_key` argument
/// (runs `rsa_gen_key(rand_key)`; note Python identity check means even `bytes(16)`
/// explicitly passed takes this branch).
pub fn rsa_encrypt_with_rand_key(data: &[u8], rand_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let key = rsa_gen_key(rand_key, 4)?;
    rsa_encrypt_impl(data, rand_key, &key)
}

fn rsa_decrypt_impl(cipher_data: &[u8], outer_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let decoded = py_b64decode(cipher_data)?;
    let data = rsa_decrypt_with_pubkey(&decoded)?;
    let randkey_end = data.len().min(16);
    let randkey = &data[..randkey_end];
    let key_l = rsa_gen_key(randkey, 12)?;
    let rest = if data.len() > 16 { &data[16..] } else { &[] };
    let unxored = xor_bytes(rest, &key_l)?;
    let tmp: Vec<u8> = unxored.into_iter().rev().collect();
    xor_bytes(&tmp, outer_key)
}

/// `rsa_decrypt(cipher_data)` with omitted `rand_key` (outer key `RSA_KEY`).
/// Faithfully reproduces upstream `pow(c, e, n)` behavior and errors.
pub fn rsa_decrypt(cipher_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    rsa_decrypt_impl(cipher_data, &RSA_KEY)
}

/// `rsa_decrypt(cipher_data, rand_key=rand_key)` with explicit `rand_key`.
pub fn rsa_decrypt_with_rand_key(
    cipher_data: &[u8],
    rand_key: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let outer_key = rsa_gen_key(rand_key, 4)?;
    rsa_decrypt_impl(cipher_data, &outer_key)
}

/// Generates a random 16-byte `rand_key` via OS CSPRNG.
pub fn generate_rsa_rand_key() -> [u8; 16] {
    use rand::RngCore;
    let mut out = [0u8; 16];
    OsRng.fill_bytes(&mut out);
    out
}

/// `ecdh_encode_token(timestamp, pubkey)` (30-byte public key is recommended, but
/// slicing follows Python semantics). Deterministic, no randomness or private key.
/// Returns base64 ASCII string.
pub fn ecdh_encode_token(timestamp: u32, pubkey: Option<&[u8]>) -> Result<String, CryptoError> {
    let pk = pubkey.unwrap_or(&AES_PUBKEY);
    let mut token = Vec::new();
    let head_end = pk.len().min(15);
    token.extend_from_slice(&pk[..head_end]);
    token.extend_from_slice(b"\x00s\x00\x00\x00");
    token.extend_from_slice(&timestamp.to_le_bytes());
    let tail_start = pk.len().min(15);
    token.extend_from_slice(&pk[tail_start..]);
    token.extend_from_slice(b"\x00\x01\x00\x00\x00");
    let mut hasher = Crc32::new();
    hasher.update(&CRC_SALT);
    hasher.update(&token);
    let crc = hasher.finalize();
    token.extend_from_slice(&crc.to_le_bytes());
    Ok(BASE64_STD.encode(&token))
}

/// `ecdh_decode_token(token)` -> `(timestamp, pubkey)`.
pub fn ecdh_decode_token(token: impl AsRef<[u8]>) -> Result<(u32, Vec<u8>), CryptoError> {
    let data = py_b64decode(token.as_ref())?;
    if data.len() <= 39 {
        return Err(CryptoError::TokenTooShort);
    }
    let r1 = data[15];
    let r2 = data[39];
    let ts_bytes = [data[20] ^ r1, data[21] ^ r1, data[22] ^ r1, data[23] ^ r1];
    let timestamp = u32::from_le_bytes(ts_bytes);
    let mut pubkey = Vec::with_capacity(30);
    pubkey.extend(data[..15].iter().map(|b| b ^ r1));
    pubkey.extend(data[24..39].iter().map(|b| b ^ r2));
    Ok((timestamp, pubkey))
}

fn normalize_secret_key(private_key_bytes: &[u8]) -> Result<SecretKey, CryptoError> {
    if private_key_bytes.is_empty() || private_key_bytes.len() > 28 {
        return Err(CryptoError::InvalidEcdhKey(
            "P-224 private key must be 1..=28 bytes",
        ));
    }
    let mut fixed = [0u8; 28];
    fixed[28 - private_key_bytes.len()..].copy_from_slice(private_key_bytes);
    SecretKey::from_slice(&fixed).map_err(|_| CryptoError::InvalidEcdhKey("scalar out of range"))
}

fn remote_public_key() -> Result<PublicKey, CryptoError> {
    parse_remote_public_key(&ECDH_REMOTE_PUBKEY)
}

/// Accepts 56-byte raw `x || y`, SEC1 uncompressed (57B), or SEC1 compressed (29B)
/// P-224 public key bytes.
pub fn parse_remote_public_key(remote_pubkey: &[u8]) -> Result<PublicKey, CryptoError> {
    if remote_pubkey.len() == 56 {
        let mut sec1 = Vec::with_capacity(57);
        sec1.push(0x04);
        sec1.extend_from_slice(remote_pubkey);
        PublicKey::from_sec1_bytes(&sec1)
            .map_err(|_| CryptoError::InvalidEcdhKey("point not on P-224"))
    } else {
        PublicKey::from_sec1_bytes(remote_pubkey)
            .map_err(|_| CryptoError::InvalidEcdhKey("invalid SEC1 public key"))
    }
}

fn ecdh_pubkey_of(secret: &SecretKey) -> Vec<u8> {
    let encoded = secret.public_key().to_encoded_point(false);
    let raw = encoded.as_ref();
    // Uncompressed SEC1 for P-224 is 0x04 + 28-byte X + 28-byte Y.
    let mut out = Vec::with_capacity(30);
    out.push(0x1d);
    out.push(0x02 | (raw[56] & 1));
    out.extend_from_slice(&raw[1..29]);
    out
}

fn ecdh_secret_of(secret: &SecretKey, remote: &PublicKey) -> Vec<u8> {
    // Python ecdsa ECDH(NIST224p) with default hashfunc=None returns x coordinate bytes.
    p224::ecdh::diffie_hellman(secret.to_nonzero_scalar(), remote.as_affine())
        .raw_secret_bytes()
        .to_vec()
}

/// Computes the P-224 ECDH shared secret (28-byte big-endian x coordinate, no hash)
/// against 115's `ECDH_REMOTE_PUBKEY` for a fixed private key.
pub fn ecdh_shared_secret(private_key_bytes: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let secret = normalize_secret_key(private_key_bytes)?;
    let remote = remote_public_key()?;
    Ok(ecdh_secret_of(&secret, &remote))
}

pub fn ecdh_shared_secret_with_remote(
    private_key_bytes: &[u8],
    remote_pubkey: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let secret = normalize_secret_key(private_key_bytes)?;
    let remote = parse_remote_public_key(remote_pubkey)?;
    Ok(ecdh_secret_of(&secret, &remote))
}

/// Deterministic `(pubkey_30_bytes, shared_secret_28_bytes)` for a fixed private key,
/// mirroring `util.generate_ecdh_pair()` return format.
pub fn generate_ecdh_pair_with_private_key(
    private_key_bytes: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
    let secret = normalize_secret_key(private_key_bytes)?;
    let pubkey = ecdh_pubkey_of(&secret);
    let remote = remote_public_key()?;
    let shared = ecdh_secret_of(&secret, &remote);
    Ok((pubkey, shared))
}

/// Random `(pubkey_30_bytes, shared_secret_28_bytes)` using OS CSPRNG.
pub fn generate_ecdh_pair() -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
    let secret = SecretKey::random(&mut OsRng);
    let pubkey = ecdh_pubkey_of(&secret);
    let remote = remote_public_key()?;
    let shared = ecdh_secret_of(&secret, &remote);
    Ok((pubkey, shared))
}

fn require_ascii(value: &str, field: &'static str) -> Result<(), CryptoError> {
    if value.is_ascii() {
        Ok(())
    } else {
        Err(CryptoError::NonAsciiField(field))
    }
}

/// Python `urllib.parse.quote_plus` with `safe=''` and UTF-8 encoding:
/// alphanumerics and `_.-~` stay literal, space becomes `+`, all other bytes `%XX`.
pub fn python_quote_plus(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Equivalent to Python `urlencode(sorted(pairs))` (tuple sort, `quote_plus`).
pub fn python_urlencode(pairs: &[(String, String)]) -> String {
    let mut sorted: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    sorted.sort_unstable();
    sorted
        .into_iter()
        .map(|(k, v)| format!("{}={}", python_quote_plus(k), python_quote_plus(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadParams {
    pub k_ec: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadPayload {
    pub params: UploadParams,
    /// Raw binary POST body (AES-CBC of the form-urlencoded string, no LZ4).
    pub data: Vec<u8>,
    /// Python payload dict after inserting `"t"`, `"sig"`, `"token"`.
    pub mutated_payload: BTreeMap<String, String>,
    /// Decrypted form-urlencoded plaintext (ASCII).
    pub form_plaintext: String,
}

fn get_field<'a>(
    map: &'a BTreeMap<String, String>,
    key: &'static str,
) -> Result<&'a str, CryptoError> {
    map.get(key)
        .map(String::as_str)
        .ok_or(CryptoError::MissingField(key))
}

/// Deterministic `p115cipher.make_upload_payload` at fixed Unix `timestamp`.
///
/// Python's function uses fixed `AES_PUBKEY`/`AES_KEY`/`AES_IV` and never generates
/// an ECDH private key, so there is no `fixed_private_key` input to pass.
/// Empty string values (and integer `0` timestamp) are falsy in Python and omitted
/// from `urlencode`, matching `if v`.
pub fn make_upload_payload_at(
    payload: &BTreeMap<String, String>,
    timestamp: i64,
) -> Result<UploadPayload, CryptoError> {
    let ts_u32 =
        u32::try_from(timestamp).map_err(|_| CryptoError::TimestampOutOfRange(timestamp))?;
    let mut work = payload.clone();
    work.insert("t".to_owned(), timestamp.to_string());

    let userkey = get_field(&work, "userkey")?.to_owned();
    require_ascii(&userkey, "userkey")?;
    let userid = get_field(&work, "userid")?.to_owned();
    let fileid = get_field(&work, "fileid")?.to_owned();
    let target = get_field(&work, "target")?.to_owned();

    let sig_inner_input = format!("{userid}{fileid}{target}0");
    require_ascii(&sig_inner_input, "sig_inner")?;
    let inner_sha1 = Sha1::digest(sig_inner_input.as_bytes());
    let inner_hex = hex::encode(inner_sha1); // 40 lowercase hex chars

    let mut sig_hasher = Sha1::new();
    sig_hasher.update(userkey.as_bytes());
    sig_hasher.update(inner_hex.as_bytes());
    sig_hasher.update(b"000000");
    let sig = hex::encode_upper(sig_hasher.finalize());
    work.insert("sig".to_owned(), sig);

    let filesize = get_field(&work, "filesize")?.to_owned();
    let sign_key = get_field(&work, "sign_key")?.to_owned();
    let sign_val = get_field(&work, "sign_val")?.to_owned();
    let appversion = get_field(&work, "appversion")?.to_owned();

    let token_part1 = format!("{fileid}{filesize}{sign_key}{sign_val}{userid}{timestamp}");
    require_ascii(&token_part1, "token_part1")?;
    let userid_int =
        parse_py_int(&userid, 10).map_err(|_| CryptoError::InvalidNumber(userid.clone()))?;
    let userid_canonical = userid_int.to_string();
    require_ascii(&userid_canonical, "userid")?;

    let mut md5_outer = Md5::new();
    md5_outer.update(MD5_SALT);
    md5_outer.update(token_part1.as_bytes());
    let md5_userid = Md5::digest(userid_canonical.as_bytes());
    md5_outer.update(hex::encode(md5_userid).as_bytes());
    require_ascii(&appversion, "appversion")?;
    md5_outer.update(appversion.as_bytes());
    let token = hex::encode(md5_outer.finalize());
    work.insert("token".to_owned(), token);

    let pairs: Vec<(String, String)> = work
        .iter()
        .filter(|(k, v)| {
            if k.as_str() == "t" && timestamp == 0 {
                return false; // Python integer 0 is falsy.
            }
            !v.is_empty()
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let form_plaintext = python_urlencode(&pairs);
    let data = aes_cbc_encrypt(form_plaintext.as_bytes(), &AES_KEY, &AES_IV)?;
    let k_ec = ecdh_encode_token(ts_u32, None)?;

    Ok(UploadPayload {
        params: UploadParams { k_ec },
        data,
        mutated_payload: work,
        form_plaintext,
    })
}

/// `make_upload_payload` using the current Unix timestamp in seconds.
pub fn make_upload_payload(
    payload: &BTreeMap<String, String>,
) -> Result<UploadPayload, CryptoError> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CryptoError::SystemTimeBeforeEpoch)?
        .as_secs() as i64;
    make_upload_payload_at(payload, secs)
}
