//! iTunesDB checksum helpers ported from libgpod's hash modules.
//!
//! The first complete write slice is hash58 (`itdb_hash58.c`). Hash72/hashAB
//! still need their device-specific signature backends, but their iTunesDB
//! SHA-1 normalization rules are exposed here for the next slice.

use crate::{Error, ErrorKind, Result};

const MHBD_DB_ID_OFFSET: usize = 0x18;
const MHBD_HASHING_SCHEME_OFFSET: usize = 0x30;
const MHBD_UNK_0X32_OFFSET: usize = 0x32;
const MHBD_HASH58_OFFSET: usize = 0x58;
const MHBD_HASH72_OFFSET: usize = 0x72;
const MHBD_HASHAB_OFFSET: usize = 0xab;

const HASH58_SCHEME: u16 = 1;

const HASH58_TABLE1: [u8; 256] = [
    0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5, 0x30, 0x01, 0x67, 0x2B, 0xFE, 0xD7, 0xAB, 0x76,
    0xCA, 0x82, 0xC9, 0x7D, 0xFA, 0x59, 0x47, 0xF0, 0xAD, 0xD4, 0xA2, 0xAF, 0x9C, 0xA4, 0x72, 0xC0,
    0xB7, 0xFD, 0x93, 0x26, 0x36, 0x3F, 0xF7, 0xCC, 0x34, 0xA5, 0xE5, 0xF1, 0x71, 0xD8, 0x31, 0x15,
    0x04, 0xC7, 0x23, 0xC3, 0x18, 0x96, 0x05, 0x9A, 0x07, 0x12, 0x80, 0xE2, 0xEB, 0x27, 0xB2, 0x75,
    0x09, 0x83, 0x2C, 0x1A, 0x1B, 0x6E, 0x5A, 0xA0, 0x52, 0x3B, 0xD6, 0xB3, 0x29, 0xE3, 0x2F, 0x84,
    0x53, 0xD1, 0x00, 0xED, 0x20, 0xFC, 0xB1, 0x5B, 0x6A, 0xCB, 0xBE, 0x39, 0x4A, 0x4C, 0x58, 0xCF,
    0xD0, 0xEF, 0xAA, 0xFB, 0x43, 0x4D, 0x33, 0x85, 0x45, 0xF9, 0x02, 0x7F, 0x50, 0x3C, 0x9F, 0xA8,
    0x51, 0xA3, 0x40, 0x8F, 0x92, 0x9D, 0x38, 0xF5, 0xBC, 0xB6, 0xDA, 0x21, 0x10, 0xFF, 0xF3, 0xD2,
    0xCD, 0x0C, 0x13, 0xEC, 0x5F, 0x97, 0x44, 0x17, 0xC4, 0xA7, 0x7E, 0x3D, 0x64, 0x5D, 0x19, 0x73,
    0x60, 0x81, 0x4F, 0xDC, 0x22, 0x2A, 0x90, 0x88, 0x46, 0xEE, 0xB8, 0x14, 0xDE, 0x5E, 0x0B, 0xDB,
    0xE0, 0x32, 0x3A, 0x0A, 0x49, 0x06, 0x24, 0x5C, 0xC2, 0xD3, 0xAC, 0x62, 0x91, 0x95, 0xE4, 0x79,
    0xE7, 0xC8, 0x37, 0x6D, 0x8D, 0xD5, 0x4E, 0xA9, 0x6C, 0x56, 0xF4, 0xEA, 0x65, 0x7A, 0xAE, 0x08,
    0xBA, 0x78, 0x25, 0x2E, 0x1C, 0xA6, 0xB4, 0xC6, 0xE8, 0xDD, 0x74, 0x1F, 0x4B, 0xBD, 0x8B, 0x8A,
    0x70, 0x3E, 0xB5, 0x66, 0x48, 0x03, 0xF6, 0x0E, 0x61, 0x35, 0x57, 0xB9, 0x86, 0xC1, 0x1D, 0x9E,
    0xE1, 0xF8, 0x98, 0x11, 0x69, 0xD9, 0x8E, 0x94, 0x9B, 0x1E, 0x87, 0xE9, 0xCE, 0x55, 0x28, 0xDF,
    0x8C, 0xA1, 0x89, 0x0D, 0xBF, 0xE6, 0x42, 0x68, 0x41, 0x99, 0x2D, 0x0F, 0xB0, 0x54, 0xBB, 0x16,
];

const HASH58_TABLE2: [u8; 256] = [
    0x52, 0x09, 0x6A, 0xD5, 0x30, 0x36, 0xA5, 0x38, 0xBF, 0x40, 0xA3, 0x9E, 0x81, 0xF3, 0xD7, 0xFB,
    0x7C, 0xE3, 0x39, 0x82, 0x9B, 0x2F, 0xFF, 0x87, 0x34, 0x8E, 0x43, 0x44, 0xC4, 0xDE, 0xE9, 0xCB,
    0x54, 0x7B, 0x94, 0x32, 0xA6, 0xC2, 0x23, 0x3D, 0xEE, 0x4C, 0x95, 0x0B, 0x42, 0xFA, 0xC3, 0x4E,
    0x08, 0x2E, 0xA1, 0x66, 0x28, 0xD9, 0x24, 0xB2, 0x76, 0x5B, 0xA2, 0x49, 0x6D, 0x8B, 0xD1, 0x25,
    0x72, 0xF8, 0xF6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xD4, 0xA4, 0x5C, 0xCC, 0x5D, 0x65, 0xB6, 0x92,
    0x6C, 0x70, 0x48, 0x50, 0xFD, 0xED, 0xB9, 0xDA, 0x5E, 0x15, 0x46, 0x57, 0xA7, 0x8D, 0x9D, 0x84,
    0x90, 0xD8, 0xAB, 0x00, 0x8C, 0xBC, 0xD3, 0x0A, 0xF7, 0xE4, 0x58, 0x05, 0xB8, 0xB3, 0x45, 0x06,
    0xD0, 0x2C, 0x1E, 0x8F, 0xCA, 0x3F, 0x0F, 0x02, 0xC1, 0xAF, 0xBD, 0x03, 0x01, 0x13, 0x8A, 0x6B,
    0x3A, 0x91, 0x11, 0x41, 0x4F, 0x67, 0xDC, 0xEA, 0x97, 0xF2, 0xCF, 0xCE, 0xF0, 0xB4, 0xE6, 0x73,
    0x96, 0xAC, 0x74, 0x22, 0xE7, 0xAD, 0x35, 0x85, 0xE2, 0xF9, 0x37, 0xE8, 0x1C, 0x75, 0xDF, 0x6E,
    0x47, 0xF1, 0x1A, 0x71, 0x1D, 0x29, 0xC5, 0x89, 0x6F, 0xB7, 0x62, 0x0E, 0xAA, 0x18, 0xBE, 0x1B,
    0xFC, 0x56, 0x3E, 0x4B, 0xC6, 0xD2, 0x79, 0x20, 0x9A, 0xDB, 0xC0, 0xFE, 0x78, 0xCD, 0x5A, 0xF4,
    0x1F, 0xDD, 0xA8, 0x33, 0x88, 0x07, 0xC7, 0x31, 0xB1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xEC, 0x5F,
    0x60, 0x51, 0x7F, 0xA9, 0x19, 0xB5, 0x4A, 0x0D, 0x2D, 0xE5, 0x7A, 0x9F, 0x93, 0xC9, 0x9C, 0xEF,
    0xA0, 0xE0, 0x3B, 0x4D, 0xAE, 0x2A, 0xF5, 0xB0, 0xC8, 0xEB, 0xBB, 0x3C, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2B, 0x04, 0x7E, 0xBA, 0x77, 0xD6, 0x26, 0xE1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0C, 0x7D,
];

const HASH58_FIXED: [u8; 18] = [
    0x67, 0x23, 0xFE, 0x30, 0x45, 0x33, 0xF8, 0x90, 0x99, 0x21, 0x07, 0xC1, 0xD0, 0x12, 0xB2, 0xA1,
    0x07, 0x81,
];

/// Convert a libgpod FireWire GUID string to the 20-byte UUID buffer used by hashes.
///
/// Mirrors `itdb_device_get_hex_uuid()`: optional `0x`/`0X` is skipped, shorter
/// values are left-aligned and zero-padded, and malformed or oversized strings
/// are rejected.
pub fn hex_uuid_from_str(value: &str) -> Result<[u8; 20]> {
    let hex = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);

    if hex.is_empty() || hex.len() > 40 || hex.len() % 2 != 0 {
        return Err(hash_err("invalid FireWire GUID hex length"));
    }

    let mut uuid = [0u8; 20];
    for (idx, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
        let high = hex_nibble(pair[0]).ok_or_else(|| hash_err("invalid FireWire GUID hex"))?;
        let low = hex_nibble(pair[1]).ok_or_else(|| hash_err("invalid FireWire GUID hex"))?;
        uuid[idx] = (high << 4) | low;
    }
    Ok(uuid)
}

/// Compute the 20-byte hash58 checksum for already-normalized iTunesDB data.
pub fn hash58_checksum(firewire_id: &[u8; 20], itunesdb_data: &[u8]) -> [u8; 20] {
    let key = hash58_key_block(firewire_id);
    hmac_sha1_with_block_key(key, itunesdb_data)
}

/// Apply libgpod's hash58 checksum update to an iTunesDB buffer.
///
/// This mutates the `mhbd` header exactly like `itdb_hash58_write_hash()`:
/// `db_id`, `unk_0x32`, and `hash58` are zeroed for the HMAC input, the hashing
/// scheme is set to hash58, the resulting digest is written at `mhbd+0x58`, and
/// the backed-up `db_id` / `unk_0x32` bytes are restored.
pub fn write_hash58(itunesdb_data: &mut [u8], firewire_id_hex: &str) -> Result<[u8; 20]> {
    if itunesdb_data.len() < MHBD_HASH58_OFFSET + 20 {
        return Err(hash_err("iTunesDB file too small to write hash58"));
    }
    if itunesdb_data.get(..4) != Some(b"mhbd") {
        return Err(hash_err("missing mhbd magic"));
    }

    let firewire_id = hex_uuid_from_str(firewire_id_hex)?;
    let db_id = copy_array::<8>(itunesdb_data, MHBD_DB_ID_OFFSET)?;
    let unk_0x32 = copy_array::<20>(itunesdb_data, MHBD_UNK_0X32_OFFSET)?;

    itunesdb_data[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8].fill(0);
    itunesdb_data[MHBD_UNK_0X32_OFFSET..MHBD_UNK_0X32_OFFSET + 20].fill(0);
    itunesdb_data[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20].fill(0);
    itunesdb_data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2]
        .copy_from_slice(&HASH58_SCHEME.to_le_bytes());

    let checksum = hash58_checksum(&firewire_id, itunesdb_data);
    itunesdb_data[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20].copy_from_slice(&checksum);
    itunesdb_data[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8].copy_from_slice(&db_id);
    itunesdb_data[MHBD_UNK_0X32_OFFSET..MHBD_UNK_0X32_OFFSET + 20].copy_from_slice(&unk_0x32);

    Ok(checksum)
}

/// Compute the normalized iTunesDB SHA-1 input used by hash72 signatures.
///
/// Mirrors `itdb_hash72_compute_itunesdb_sha1()`: `db_id`, `hash58`, and
/// `hash72` are zeroed before hashing. The input slice is not modified.
pub fn hash72_itunesdb_sha1(itunesdb_data: &[u8]) -> Result<[u8; 20]> {
    if itunesdb_data.len() < MHBD_HASH72_OFFSET + 46 {
        return Err(hash_err("iTunesDB file too small to compute hash72 SHA-1"));
    }
    if itunesdb_data.get(..4) != Some(b"mhbd") {
        return Err(hash_err("missing mhbd magic"));
    }
    let mut normalized = itunesdb_data.to_vec();
    normalized[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8].fill(0);
    normalized[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20].fill(0);
    normalized[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46].fill(0);
    Ok(sha1_digest(&normalized))
}

/// Compute the normalized iTunesDB SHA-1 input used by hashAB signatures.
///
/// Mirrors `itdb_hashAB_compute_itunesdb_sha1()`: `db_id`, `hash58`, `hash72`,
/// and `hashAB` are zeroed before hashing. The input slice is not modified.
pub fn hash_ab_itunesdb_sha1(itunesdb_data: &[u8]) -> Result<[u8; 20]> {
    if itunesdb_data.len() < MHBD_HASHAB_OFFSET + 57 {
        return Err(hash_err("iTunesDB file too small to compute hashAB SHA-1"));
    }
    if itunesdb_data.get(..4) != Some(b"mhbd") {
        return Err(hash_err("missing mhbd magic"));
    }
    let mut normalized = itunesdb_data.to_vec();
    normalized[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8].fill(0);
    normalized[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20].fill(0);
    normalized[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46].fill(0);
    normalized[MHBD_HASHAB_OFFSET..MHBD_HASHAB_OFFSET + 57].fill(0);
    Ok(sha1_digest(&normalized))
}

fn hash58_key_block(firewire_id: &[u8; 20]) -> [u8; 64] {
    let mut y = [0u8; 16];
    for i in 0..4 {
        let a = firewire_id[i * 2] as u16;
        let b = firewire_id[i * 2 + 1] as u16;
        let cur_lcm = lcm(a, b);
        let hi = ((cur_lcm & 0xff00) >> 8) as usize;
        let lo = (cur_lcm & 0x00ff) as usize;
        y[i * 4] = HASH58_TABLE1[hi];
        y[i * 4 + 1] = HASH58_TABLE2[hi];
        y[i * 4 + 2] = HASH58_TABLE1[lo];
        y[i * 4 + 3] = HASH58_TABLE2[lo];
    }

    let mut input = Vec::with_capacity(HASH58_FIXED.len() + y.len());
    input.extend_from_slice(&HASH58_FIXED);
    input.extend_from_slice(&y);

    let mut key = [0u8; 64];
    key[..20].copy_from_slice(&sha1_digest(&input));
    key
}

fn hmac_sha1_with_block_key(mut key: [u8; 64], data: &[u8]) -> [u8; 20] {
    for byte in &mut key {
        *byte ^= 0x36;
    }

    let mut inner_input = Vec::with_capacity(64 + data.len());
    inner_input.extend_from_slice(&key);
    inner_input.extend_from_slice(data);
    let inner = sha1_digest(&inner_input);

    for byte in &mut key {
        *byte ^= 0x36 ^ 0x5c;
    }

    let mut outer_input = Vec::with_capacity(64 + inner.len());
    outer_input.extend_from_slice(&key);
    outer_input.extend_from_slice(&inner);
    sha1_digest(&outer_input)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut state = [
        0x6745_2301u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];

    let mut chunks = data.chunks_exact(64);
    for chunk in &mut chunks {
        let block: &[u8; 64] = chunk.try_into().expect("chunk size is fixed");
        sha1_process_block(&mut state, block);
    }

    let remainder = chunks.remainder();
    let bit_len = (data.len() as u64) * 8;
    let mut block = [0u8; 64];
    block[..remainder.len()].copy_from_slice(remainder);
    block[remainder.len()] = 0x80;

    if remainder.len() >= 56 {
        sha1_process_block(&mut state, &block);
        block = [0u8; 64];
    }
    block[56..64].copy_from_slice(&bit_len.to_be_bytes());
    sha1_process_block(&mut state, &block);

    let mut digest = [0u8; 20];
    for (idx, word) in state.iter().enumerate() {
        digest[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn sha1_process_block(state: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (idx, bytes) in block.chunks_exact(4).take(16).enumerate() {
        w[idx] = u32::from_be_bytes(bytes.try_into().expect("chunk size is fixed"));
    }
    for idx in 16..80 {
        w[idx] = (w[idx - 3] ^ w[idx - 8] ^ w[idx - 14] ^ w[idx - 16]).rotate_left(1);
    }

    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (idx, word) in w.iter().enumerate() {
        let (f, k) = match idx {
            0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
            20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
            _ => (b ^ c ^ d, 0xca62_c1d6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

fn gcd(mut a: u16, mut b: u16) -> u16 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

fn lcm(a: u16, b: u16) -> u16 {
    if a == 0 || b == 0 {
        1
    } else {
        (a * b) / gcd(a, b)
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(10 + byte - b'a'),
        b'A'..=b'F' => Some(10 + byte - b'A'),
        _ => None,
    }
}

fn copy_array<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N]> {
    data.get(offset..offset + N)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| hash_err("iTunesDB file too small"))
}

fn hash_err(message: impl Into<String>) -> Error {
    Error::parse(ErrorKind::Hash, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    fn synthetic_mhbd(len: usize) -> Vec<u8> {
        let mut data = vec![0u8; len];
        data[..4].copy_from_slice(b"mhbd");
        data[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        data[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        data[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8]
            .copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        for (idx, byte) in data[MHBD_UNK_0X32_OFFSET..MHBD_UNK_0X32_OFFSET + 20]
            .iter_mut()
            .enumerate()
        {
            *byte = 0xa0 + idx as u8;
        }
        for (idx, byte) in data[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20]
            .iter_mut()
            .enumerate()
        {
            *byte = 0xc0 + idx as u8;
        }
        for (idx, byte) in data[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46]
            .iter_mut()
            .enumerate()
        {
            *byte = 0x20 + idx as u8;
        }
        if len >= MHBD_HASHAB_OFFSET + 57 {
            for (idx, byte) in data[MHBD_HASHAB_OFFSET..MHBD_HASHAB_OFFSET + 57]
                .iter_mut()
                .enumerate()
            {
                *byte = 0x60 + idx as u8;
            }
        }
        data
    }

    #[test]
    fn sha1_matches_standard_vector() {
        assert_eq!(
            hex(&sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn parses_firewire_guid_like_libgpod() {
        let uuid = hex_uuid_from_str("0x000A27001234ABCD").unwrap();
        assert_eq!(
            &uuid[..8],
            &[0x00, 0x0a, 0x27, 0x00, 0x12, 0x34, 0xab, 0xcd]
        );
        assert!(uuid[8..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn rejects_malformed_firewire_guid() {
        assert_eq!(
            hex_uuid_from_str("0xabc").unwrap_err().kind(),
            ErrorKind::Hash
        );
        assert!(hex_uuid_from_str("0x000A27XX").is_err());
    }

    #[test]
    fn hash58_checksum_matches_golden_vector() {
        let uuid = hex_uuid_from_str("0x000A27001234ABCD").unwrap();
        assert_eq!(
            hex(&hash58_checksum(&uuid, b"hello world")),
            "47756e04ba1236976bccd4cfbc4374eb475fb84d"
        );
    }

    #[test]
    fn hash58_write_preserves_backed_up_header_fields() {
        let mut data = synthetic_mhbd(0xf4);
        let original_db_id = data[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8].to_vec();
        let original_unk = data[MHBD_UNK_0X32_OFFSET..MHBD_UNK_0X32_OFFSET + 20].to_vec();

        let checksum = write_hash58(&mut data, "0x000A27001234ABCD").unwrap();

        assert_eq!(
            &data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2],
            &HASH58_SCHEME.to_le_bytes()
        );
        assert_eq!(
            &data[MHBD_DB_ID_OFFSET..MHBD_DB_ID_OFFSET + 8],
            original_db_id
        );
        assert_eq!(
            &data[MHBD_UNK_0X32_OFFSET..MHBD_UNK_0X32_OFFSET + 20],
            original_unk
        );
        assert_eq!(&data[MHBD_HASH58_OFFSET..MHBD_HASH58_OFFSET + 20], checksum);
    }

    #[test]
    fn hash72_sha1_does_not_mutate_input() {
        let data = synthetic_mhbd(0xf4);
        let before = data.clone();
        let digest = hash72_itunesdb_sha1(&data).unwrap();
        assert_eq!(data, before);
        assert_eq!(digest.len(), 20);
    }

    #[test]
    fn hashab_sha1_zeroes_hashab_region_too() {
        let data = synthetic_mhbd(0xf4);
        let hash72 = hash72_itunesdb_sha1(&data).unwrap();
        let hashab = hash_ab_itunesdb_sha1(&data).unwrap();
        assert_ne!(hash72, hashab);
    }
}
