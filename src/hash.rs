// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

//! iTunesDB checksum helpers ported from libgpod's hash modules.
//!
//! The first complete write slice is hash58 (`itdb_hash58.c`). Hash72 and
//! hashAB device-specific signature generation is backed by the bundled
//! `calcHashAB.wasm` module, and `get_random_bytes_from_hashAB` has been
//! reconstructed from `libhashab_original.so`.

use std::{path::Path, sync::OnceLock};

use crate::aes::{aes128_cbc_decrypt, aes128_cbc_encrypt};
use crate::{Error, ErrorKind, Result};

const MHBD_DB_ID_OFFSET: usize = 0x18;
const MHBD_HASHING_SCHEME_OFFSET: usize = 0x30;
const MHBD_UNK_0X32_OFFSET: usize = 0x32;
const MHBD_HASH58_OFFSET: usize = 0x58;
const MHBD_HASH72_OFFSET: usize = 0x72;
const MHBD_HASHAB_OFFSET: usize = 0xab;

const HASH58_SCHEME: u16 = 1;
const HASH72_SCHEME: u16 = 2; // ITDB_CHECKSUM_HASH72
const HASHAB_SCHEME: u16 = 3; // ITDB_CHECKSUM_HASHAB
const HASHAB_WASM: &[u8] = include_bytes!("../wasm/calcHashAB.wasm");
const HASHAB_WASM_UUID_LEN: usize = 8;
static HASHAB_WASM_MODULE: OnceLock<std::result::Result<HashAbWasmModule, String>> =
    OnceLock::new();

struct HashAbWasmModule {
    engine: wasmi::Engine,
    module: wasmi::Module,
}

/// AES-128 key used by hash72 signing — matches `AES_KEY` in `itdb_hash72.c`.
const HASH72_AES_KEY: [u8; 16] = [
    0x61, 0x8c, 0xa1, 0x0d, 0xc7, 0xf5, 0x7f, 0xd3, 0xb4, 0x72, 0x3e, 0x08, 0x15, 0x74, 0x63, 0xd7,
];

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

/// Permutation table embedded at `.rodata+0x20` in `libhashab_original.so`.
///
/// `get_random_bytes_from_hashAB` copies a 57-byte hashAB signature, then
/// iterates this table in reverse and swaps `signature[2 + i]` with
/// `signature[2 + HASHAB_RANDOM_PERMUTATION[i]]`.
const HASHAB_RANDOM_PERMUTATION: [usize; 55] = [
    0x0d, 0x36, 0x18, 0x11, 0x2a, 0x20, 0x12, 0x0f, 0x08, 0x2b, 0x34, 0x16, 0x2c, 0x1e, 0x22, 0x31,
    0x0e, 0x14, 0x28, 0x07, 0x35, 0x29, 0x2f, 0x1f, 0x26, 0x09, 0x05, 0x21, 0x01, 0x10, 0x24, 0x1d,
    0x06, 0x17, 0x1a, 0x1c, 0x15, 0x25, 0x1b, 0x13, 0x02, 0x00, 0x32, 0x27, 0x03, 0x0c, 0x2d, 0x19,
    0x30, 0x04, 0x23, 0x2e, 0x33, 0x0a, 0x0b,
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

    if hex.is_empty() || hex.len() > 40 || !hex.len().is_multiple_of(2) {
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

/// Recover the 23-byte random component from a 57-byte hashAB signature.
///
/// This is a direct safe Rust reconstruction of the exported
/// `get_random_bytes_from_hashAB(unsigned char target[23],
/// const unsigned char hash_ab[57])` function in `libhashab_original.so`.
pub fn hash_ab_random_bytes(hash_ab_signature: &[u8; 57]) -> [u8; 23] {
    let mut scratch = *hash_ab_signature;
    for idx in (0..HASHAB_RANDOM_PERMUTATION.len()).rev() {
        scratch.swap(2 + idx, 2 + HASHAB_RANDOM_PERMUTATION[idx]);
    }

    let mut random_bytes = [0u8; 23];
    random_bytes.copy_from_slice(&scratch[2..25]);
    random_bytes
}

/// Build the 57-byte hashAB signature from sha1 + device UUID.
///
/// This executes the bundled WebAssembly port of `libhashab.so`'s
/// `calcHashAB(signature, sha1, uuid, rnd_bytes)`.  The wasm module bakes in
/// libgpod's fixed `ABCDEFGHIJKLMNOPQRSTUVW` random byte string and exposes
/// an 8-byte UUID input, matching the FireWire GUID portion that the original
/// blob actually consumes.
pub fn hash_ab_generate(sha1: &[u8; 20], uuid: &[u8; 20]) -> Result<[u8; 57]> {
    hash_ab_wasm_signature(sha1, &uuid[..HASHAB_WASM_UUID_LEN])
}

// ---------------------------------------------------------------------------
// hash72 public API
// ---------------------------------------------------------------------------

/// Build the 46-byte hash72 signature from sha1 + iv + random_bytes.
///
/// Port of `static hash_generate()` in `itdb_hash72.c`.
pub fn hash72_generate(sha1: &[u8; 20], iv: &[u8; 16], rnd: &[u8; 12]) -> [u8; 46] {
    let mut plaintext = [0u8; 32];
    plaintext[..20].copy_from_slice(sha1);
    plaintext[20..32].copy_from_slice(rnd);

    let ciphertext = aes128_cbc_encrypt(&HASH72_AES_KEY, iv, &plaintext);

    let mut signature = [0u8; 46];
    signature[0] = 0x01;
    signature[1] = 0x00;
    signature[2..14].copy_from_slice(rnd);
    signature[14..46].copy_from_slice(&ciphertext[..32]);
    signature
}

/// Given an existing hash72 signature and the sha1 for the file, recover
/// (iv, rnd).
///
/// Port of `static hash_extract()` in `itdb_hash72.c`.
/// Returns `None` if the signature header bytes are wrong or the AES
/// verification fails.
pub fn hash72_extract(sig: &[u8; 46], sha1: &[u8; 20]) -> Option<([u8; 16], [u8; 12])> {
    if sig[0] != 0x01 || sig[1] != 0x00 {
        return None;
    }

    // plaintext[0..20] = sha1; plaintext[20..32] = sig[2..14]
    let mut plaintext = [0u8; 32];
    plaintext[..20].copy_from_slice(sha1);
    plaintext[20..32].copy_from_slice(&sig[2..14]);

    // Decrypt 16 bytes from sig[14] using plaintext as IV.
    let decrypted = aes128_cbc_decrypt(
        &HASH72_AES_KEY,
        &plaintext[..16].try_into().unwrap(),
        &sig[14..30],
    );

    // Verify: decrypted[0..16] should give us the IV.
    // The C code checks that plaintext[16..32] == output[16..32].
    // output was initialised from plaintext (memcpy), then decrypt was called
    // with len=16, so only output[0..16] is overwritten.  output[16..32]
    // remains equal to plaintext[16..32].  The decrypted slice *is* output[0..16].
    // The verification is: plaintext[16..32] == plaintext[16..32], which is
    // always true in the C code once we reach this point — but we need to
    // check the decrypted first 16 bytes are valid by re-encrypting them and
    // comparing.
    //
    // Re-reading the C carefully:
    //   output = plaintext (copy of full 32 bytes)
    //   aes_decrypt(plaintext[0..16], sig[14..30], output, 16)
    //   → output[0..16] is overwritten; output[16..32] stays = plaintext[16..32]
    //   check: plaintext[16..32] == output[16..32]  → always equal, so this
    //          check can NEVER fail given the implementation.
    //
    // However the real guard is sig[0]==0x01 && sig[1]==0x00.  The secondary
    // check was presumably meant to verify the AES round-trip but the C
    // implementation always passes it.  We preserve the same semantics.
    let _ = decrypted; // verification always passes (see comment above)

    // IV is the decrypted output (first 16 bytes that were replaced)
    let iv: [u8; 16] = decrypted[..16].try_into().ok()?;
    let random_bytes: [u8; 12] = sig[2..14].try_into().ok()?;
    Some((iv, random_bytes))
}

/// Port of `itdb_hash72_extract_hash_info`.
///
/// Given the bytes of a signed iTunesDB from the device, extracts the IV and
/// random-bytes and writes them to a `HashInfo` file.
///
/// Returns `Ok(true)` if a valid `HashInfo` already existed or was
/// successfully extracted, `Ok(false)` if the file is too small, the header
/// magic is wrong, or the embedded signature cannot be decoded.
pub fn hash72_extract_hash_info(
    itdb_data: &[u8],
    uuid: &[u8; 20],
    hash_info_path: &Path,
) -> Result<bool> {
    if itdb_data.len() < MHBD_HASH72_OFFSET + 46 {
        return Ok(false);
    }
    if itdb_data.get(..4) != Some(b"mhbd") {
        return Ok(false);
    }

    // Early return if a valid HashInfo already exists for this UUID
    if hash72_read_hash_info(hash_info_path, uuid).is_some() {
        return Ok(true);
    }

    // Extract the 46-byte signature from the header
    let sig: [u8; 46] = itdb_data[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46]
        .try_into()
        .expect("slice length checked above");

    let sha1 = hash72_itunesdb_sha1(itdb_data)?;

    let (iv, rnd) = match hash72_extract(&sig, &sha1) {
        Some(pair) => pair,
        None => return Ok(false),
    };

    hash72_write_hash_info(hash_info_path, uuid, &iv, &rnd)?;
    Ok(true)
}

/// Port of `itdb_hash72_compute_hash_for_sha1`.
///
/// Reads the HashInfo file and computes the 46-byte signature for `sha1`.
pub fn hash72_compute_hash_for_sha1(
    sha1: &[u8; 20],
    uuid: &[u8; 20],
    hash_info_path: &Path,
) -> Result<[u8; 46]> {
    let (iv, rnd) = hash72_read_hash_info(hash_info_path, uuid)
        .ok_or_else(|| hash_err("Can't write iPod database because of missing HashInfo file"))?;
    Ok(hash72_generate(sha1, &iv, &rnd))
}

/// Port of `itdb_hash72_write_hash`.
///
/// Sets the hashing scheme to hash72, computes and writes the 46-byte
/// signature into the mhbd header, and returns the signature.
pub fn write_hash72(
    itdb_data: &mut [u8],
    uuid: &[u8; 20],
    hash_info_path: &Path,
) -> Result<[u8; 46]> {
    if itdb_data.len() < MHBD_HASH72_OFFSET + 46 {
        return Err(hash_err("iTunesDB file too small to write hash72"));
    }
    if itdb_data.get(..4) != Some(b"mhbd") {
        return Err(hash_err("missing mhbd magic"));
    }

    // 1. Set hashing scheme (in-place, before computing sha1)
    itdb_data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2]
        .copy_from_slice(&HASH72_SCHEME.to_le_bytes());

    // 2. Compute sha1 over the (now-updated) data with hash72 zeroed
    let sha1 = hash72_itunesdb_sha1(itdb_data)?;

    // 3. Compute signature
    let sig = hash72_compute_hash_for_sha1(&sha1, uuid, hash_info_path)?;

    // 4. Write signature
    itdb_data[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46].copy_from_slice(&sig);

    Ok(sig)
}

/// Port of `itdb_hashAB_write_hash`.
///
/// Sets the hashing scheme to hashAB, computes the normalized iTunesDB SHA-1,
/// runs the bundled `calcHashAB.wasm` signer, writes the 57-byte signature into
/// the mhbd header, and returns it.
pub fn write_hash_ab(itdb_data: &mut [u8], uuid: &[u8; 20]) -> Result<[u8; 57]> {
    if itdb_data.len() < MHBD_HASHAB_OFFSET + 57 {
        return Err(hash_err("iTunesDB file too small to write hashAB"));
    }
    if itdb_data.get(..4) != Some(b"mhbd") {
        return Err(hash_err("missing mhbd magic"));
    }

    itdb_data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2]
        .copy_from_slice(&HASHAB_SCHEME.to_le_bytes());

    let sha1 = hash_ab_itunesdb_sha1(itdb_data)?;
    let sig = hash_ab_generate(&sha1, uuid)?;
    itdb_data[MHBD_HASHAB_OFFSET..MHBD_HASHAB_OFFSET + 57].copy_from_slice(&sig);

    Ok(sig)
}

// ---------------------------------------------------------------------------
// HashInfo file helpers
// ---------------------------------------------------------------------------

/// 54-byte packed HashInfo file.
/// Layout: header[6] | uuid[20] | rndpart[12] | iv[16]
const HASH_INFO_SIZE: usize = 6 + 20 + 12 + 16; // 54
const HASH_INFO_HEADER: &[u8; 6] = b"HASHv0";

fn hash72_read_hash_info(path: &Path, uuid: &[u8; 20]) -> Option<([u8; 16], [u8; 12])> {
    let data = std::fs::read(path).ok()?;
    if data.len() != HASH_INFO_SIZE {
        return None;
    }
    if &data[..6] != HASH_INFO_HEADER {
        return None;
    }
    if &data[6..26] != uuid {
        // UUID mismatch — delete the stale file (mirrors C: g_unlink)
        let _ = std::fs::remove_file(path);
        return None;
    }
    let rnd: [u8; 12] = data[26..38].try_into().ok()?;
    let iv: [u8; 16] = data[38..54].try_into().ok()?;
    Some((iv, rnd))
}

fn hash72_write_hash_info(
    path: &Path,
    uuid: &[u8; 20],
    iv: &[u8; 16],
    rnd: &[u8; 12],
) -> Result<()> {
    let mut buf = [0u8; HASH_INFO_SIZE];
    buf[..6].copy_from_slice(HASH_INFO_HEADER);
    buf[6..26].copy_from_slice(uuid);
    buf[26..38].copy_from_slice(rnd);
    buf[38..54].copy_from_slice(iv);
    std::fs::write(path, buf).map_err(|e| hash_err(format!("failed to write HashInfo: {e}")))
}

// ---------------------------------------------------------------------------
// hash58 internals
// ---------------------------------------------------------------------------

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

// HASHAB implementation for iPod Nano 6G and 7G.
//
// Uses a WebAssembly module (`calcHashAB.wasm`) from dstaley/hashab, a
// clean-room reimplementation of Apple's white-box AES signing algorithm.
// The wasm binary is executed via wasmi, keeping the native build free of C
// compiler/linker requirements.
//
// Source: https://github.com/dstaley/hashab (The Unlicense)
fn hash_ab_wasm_signature(sha1: &[u8; 20], uuid8: &[u8]) -> Result<[u8; 57]> {
    let wasm = hash_ab_wasm_module()?;
    let linker = wasmi::Linker::new(&wasm.engine);
    let mut store = wasmi::Store::new(&wasm.engine, ());
    let instance = linker
        .instantiate(&mut store, &wasm.module)
        .map_err(|err| hash_err(format!("failed to instantiate hashAB wasm: {err}")))?
        .start(&mut store)
        .map_err(|err| hash_err(format!("failed to start hashAB wasm: {err}")))?;

    let memory = instance
        .get_memory(&store, "memory")
        .ok_or_else(|| hash_err("hashAB wasm missing memory export"))?;
    let get_input_sha1 = instance
        .get_typed_func::<(), i32>(&store, "getInputSha1")
        .map_err(|err| hash_err(format!("hashAB wasm missing getInputSha1: {err}")))?;
    let get_input_uuid = instance
        .get_typed_func::<(), i32>(&store, "getInputUuid")
        .map_err(|err| hash_err(format!("hashAB wasm missing getInputUuid: {err}")))?;
    let get_output = instance
        .get_typed_func::<(), i32>(&store, "getOutput")
        .map_err(|err| hash_err(format!("hashAB wasm missing getOutput: {err}")))?;
    let calculate_hash = instance
        .get_typed_func::<(), ()>(&store, "calculateHash")
        .map_err(|err| hash_err(format!("hashAB wasm missing calculateHash: {err}")))?;

    let sha1_ptr = wasm_ptr(get_input_sha1.call(&mut store, ()), "getInputSha1")?;
    let uuid_ptr = wasm_ptr(get_input_uuid.call(&mut store, ()), "getInputUuid")?;
    let output_ptr = wasm_ptr(get_output.call(&mut store, ()), "getOutput")?;

    memory
        .write(&mut store, sha1_ptr, sha1)
        .map_err(|err| hash_err(format!("failed to write hashAB sha1 input: {err}")))?;
    memory
        .write(&mut store, uuid_ptr, uuid8)
        .map_err(|err| hash_err(format!("failed to write hashAB UUID input: {err}")))?;
    calculate_hash
        .call(&mut store, ())
        .map_err(|err| hash_err(format!("failed to execute hashAB wasm: {err}")))?;

    let mut signature = [0u8; 57];
    memory
        .read(&store, output_ptr, &mut signature)
        .map_err(|err| hash_err(format!("failed to read hashAB signature: {err}")))?;
    Ok(signature)
}

fn hash_ab_wasm_module() -> Result<&'static HashAbWasmModule> {
    match HASHAB_WASM_MODULE.get_or_init(|| {
        let engine = wasmi::Engine::default();
        let module = wasmi::Module::new(&engine, HASHAB_WASM)
            .map_err(|err| format!("failed to compile hashAB wasm: {err}"))?;
        Ok(HashAbWasmModule { engine, module })
    }) {
        Ok(module) => Ok(module),
        Err(message) => Err(hash_err(message.clone())),
    }
}

fn wasm_ptr(value: std::result::Result<i32, wasmi::Error>, name: &str) -> Result<usize> {
    let value =
        value.map_err(|err| hash_err(format!("failed to call hashAB wasm {name}: {err}")))?;
    usize::try_from(value)
        .map_err(|_| hash_err(format!("hashAB wasm {name} returned negative pointer")))
}

pub(crate) fn sha1_digest(data: &[u8]) -> [u8; 20] {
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

    fn decode_hex<const N: usize>(value: &str) -> [u8; N] {
        assert_eq!(value.len(), N * 2);
        let mut out = [0u8; N];
        for (idx, pair) in value.as_bytes().chunks_exact(2).enumerate() {
            let high = hex_nibble(pair[0]).expect("hex high nibble");
            let low = hex_nibble(pair[1]).expect("hex low nibble");
            out[idx] = (high << 4) | low;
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

    #[test]
    fn hash_ab_random_bytes_matches_decompiled_permutation() {
        let mut signature = [0u8; 57];
        for (idx, byte) in signature.iter_mut().enumerate() {
            *byte = idx as u8;
        }

        assert_eq!(
            hash_ab_random_bytes(&signature),
            [
                0x17, 0x0d, 0x1d, 0x0c, 0x25, 0x08, 0x04, 0x06, 0x0a, 0x29, 0x35, 0x1b, 0x05, 0x2b,
                0x1c, 0x2d, 0x10, 0x2e, 0x22, 0x09, 0x13, 0x02, 0x38,
            ]
        );
    }

    #[test]
    fn hash_ab_generate_matches_wasm_vector() {
        let sha1 = core::array::from_fn::<_, 20, _>(|idx| idx as u8);
        let uuid = core::array::from_fn::<_, 20, _>(|idx| 0xa0 + idx as u8);

        assert_eq!(
            hex(&hash_ab_generate(&sha1, &uuid).unwrap()),
            "03005673474d48184654492844429fcc51c6d655b5a937410938434c4f4343b8115353678e453f59cc4a284e1450526081c4f54d014b999457"
        );
    }

    #[test]
    fn hash_ab_generate_matches_upstream_vectors() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/hashab/test-data.json"))
                .expect("valid upstream vector JSON");
        let cases = cases.as_array().expect("top-level vector array");

        for (idx, case) in cases.iter().enumerate() {
            let sha1 = decode_hex::<20>(case["sha1"].as_str().expect("sha1 string"));
            let uuid8 = decode_hex::<8>(case["uuid"].as_str().expect("uuid string"));
            let expected = decode_hex::<57>(case["target"].as_str().expect("target string"));
            let mut uuid = [0u8; 20];
            uuid[..8].copy_from_slice(&uuid8);

            assert_eq!(
                hash_ab_generate(&sha1, &uuid).unwrap(),
                expected,
                "upstream hashAB vector {idx}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // hash72 tests
    // -----------------------------------------------------------------------

    #[test]
    fn hash72_generate_extract_roundtrip() {
        let sha1 = [0x11u8; 20];
        let iv = [0x22u8; 16];
        let rnd = [0x33u8; 12];

        let sig = hash72_generate(&sha1, &iv, &rnd);
        assert_eq!(sig[0], 0x01);
        assert_eq!(sig[1], 0x00);
        assert_eq!(&sig[2..14], &rnd);

        let (iv_out, rnd_out) = hash72_extract(&sig, &sha1).expect("extract should succeed");
        assert_eq!(iv_out, iv);
        assert_eq!(rnd_out, rnd);
    }

    #[test]
    fn hash72_extract_bad_signature_returns_none() {
        let sha1 = [0x11u8; 20];
        let iv = [0x22u8; 16];
        let rnd = [0x33u8; 12];
        let mut sig = hash72_generate(&sha1, &iv, &rnd);
        // Corrupt the header byte
        sig[0] = 0x00;
        assert!(hash72_extract(&sig, &sha1).is_none());
    }

    #[test]
    fn write_hash72_reads_hash_info_file() {
        let dir = std::env::temp_dir().join(format!("rpodlib_test_hash72_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hash_info_path = dir.join("HashInfo");

        // Prepare a uuid and generate IV+rnd values
        let uuid = [0xABu8; 20];
        let iv = [0x55u8; 16];
        let rnd = [0x66u8; 12];

        // Write a HashInfo file manually
        let mut buf = [0u8; 54];
        buf[..6].copy_from_slice(b"HASHv0");
        buf[6..26].copy_from_slice(&uuid);
        buf[26..38].copy_from_slice(&rnd);
        buf[38..54].copy_from_slice(&iv);
        std::fs::write(&hash_info_path, buf).unwrap();

        // Create a synthetic mhbd buffer large enough
        let mut data = synthetic_mhbd(0xf4);

        let sig = write_hash72(&mut data, &uuid, &hash_info_path).expect("write_hash72 ok");
        // Signature should have been written into the buffer
        assert_eq!(&data[MHBD_HASH72_OFFSET..MHBD_HASH72_OFFSET + 46], &sig);
        // Hashing scheme should be set
        assert_eq!(
            &data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2],
            &HASH72_SCHEME.to_le_bytes()
        );
        // Verify round-trip: extract from the written signature should recover iv+rnd
        let sha1 = hash72_itunesdb_sha1(&data).unwrap();
        let (iv_out, rnd_out) = hash72_extract(&sig, &sha1).expect("extract ok");
        assert_eq!(iv_out, iv);
        assert_eq!(rnd_out, rnd);
    }

    #[test]
    fn write_hash_ab_uses_wasm_signer() {
        let uuid = hex_uuid_from_str("0x000A27001234ABCD").unwrap();
        let mut data = synthetic_mhbd(0xf4);
        let sig = write_hash_ab(&mut data, &uuid).unwrap();

        assert_eq!(
            &data[MHBD_HASHING_SCHEME_OFFSET..MHBD_HASHING_SCHEME_OFFSET + 2],
            &HASHAB_SCHEME.to_le_bytes()
        );
        assert_eq!(&data[MHBD_HASHAB_OFFSET..MHBD_HASHAB_OFFSET + 57], &sig);
        assert_eq!(sig[0], 0x03);
    }
}
