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

//! iTunesCDB zlib decompression and compression.
//!
//! Ports both halves of `gtkpod-libgpod/src/itdb_zlib.c`:
//! - inflate path: `itdb_zlib_check_decompress_fimp`
//! - deflate path: `itdb_zlib_check_compress_fexp`
//!
//! # iTunesCDB layout
//!
//! ```text
//! offset  size  field
//!  0x00    4    magic "mhbd"
//!  0x04    4    header_size  (u32 LE) — length of the uncompressed mhbd header
//!  0x08    4    total_size   (u32 LE) — header_size + compressed_payload_len
//!  0xa8    1    compression_flag — 1 = compressed, 0 = uncompressed
//! ```
//!
//! The first `header_size` bytes are stored verbatim.  The remaining
//! `total_size - header_size` bytes are zlib-compressed (RFC 1950).
//! Decompression produces `header[0..header_size] + inflate(payload)`.

use crate::{ErrorKind, Result};
use std::io::{Read, Write};

/// Minimum mhbd header length required for a compressed iTunesCDB file.
/// Offset 0xa8 (168) must exist, so the header must be at least 169 bytes.
const MIN_CDB_HEADER: usize = 0xa9;

/// Decompress an iTunesCDB buffer if its compression flag (offset 0xa8) is set.
///
/// - If the flag is `0` the input is already uncompressed; returns a clone.
/// - If the flag is `1` the payload starting at `header_size` is zlib-inflated
///   and prepended with the verbatim header bytes.  The compression flag in the
///   returned buffer is cleared to `0`.
///
/// Mirrors `itdb_zlib_check_decompress_fimp` (read/inflate half only).
pub(crate) fn decompress_itunesdb(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < MIN_CDB_HEADER {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "mhbd too short for iTunesCDB header",
        ));
    }

    let flag = data[0xa8];
    if flag != 1 {
        // Already uncompressed.
        return Ok(data.to_vec());
    }

    let header_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let total_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;

    if header_size < MIN_CDB_HEADER {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "iTunesCDB header_size too small",
        ));
    }
    if total_size < header_size || total_size > data.len() {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "iTunesCDB total_size out of range",
        ));
    }

    let compressed_payload = &data[header_size..total_size];
    let mut decompressed_payload: Vec<u8> = Vec::new();
    flate2::read::ZlibDecoder::new(compressed_payload)
        .read_to_end(&mut decompressed_payload)
        .map_err(|e| {
            crate::Error::parse(
                ErrorKind::ItunesDb,
                format!("iTunesCDB decompression failed: {e}"),
            )
        })?;

    let mut out = Vec::with_capacity(header_size + decompressed_payload.len());
    out.extend_from_slice(&data[..header_size]);
    out.extend_from_slice(&decompressed_payload);
    // Clear the compression flag in the output, matching the C in-place update.
    out[0xa8] = 0;

    Ok(out)
}

/// Compress an iTunesCDB buffer by zlib-deflating the payload beyond the header.
///
/// - If the flag at offset 0xa8 is already `1`, returns a clone unchanged.
/// - Otherwise, zlib-deflates `data[header_size..total_size]` at level 1,
///   prepends the verbatim header, sets the flag to `1`, and updates the
///   total_size field at offset 8 to `header_size + compressed_len`.
///
/// Mirrors `itdb_zlib_check_compress_fexp` from `gtkpod-libgpod/src/itdb_zlib.c`.
pub fn compress_itunescdb(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < MIN_CDB_HEADER {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "mhbd too short for iTunesCDB header",
        ));
    }

    let flag = data[0xa8];
    if flag == 1 {
        return Ok(data.to_vec());
    }

    let header_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let total_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;

    if header_size < MIN_CDB_HEADER {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "iTunesCDB header_size too small",
        ));
    }
    if total_size < header_size || total_size > data.len() {
        return Err(crate::Error::parse(
            ErrorKind::ItunesDb,
            "iTunesCDB total_size out of range",
        ));
    }

    let body = &data[header_size..total_size];
    let mut encoder = flate2::write::ZlibEncoder::new(
        Vec::with_capacity(body.len()),
        flate2::Compression::new(1),
    );
    encoder.write_all(body).map_err(|e| {
        crate::Error::parse(
            ErrorKind::ItunesDb,
            format!("iTunesCDB compression failed: {e}"),
        )
    })?;
    let compressed = encoder.finish().map_err(|e| {
        crate::Error::parse(
            ErrorKind::ItunesDb,
            format!("iTunesCDB compression failed: {e}"),
        )
    })?;

    let mut out = Vec::with_capacity(header_size + compressed.len());
    out.extend_from_slice(&data[..header_size]);
    out.extend_from_slice(&compressed);
    out[0xa8] = 1;
    let new_total = (out.len() as u32).to_le_bytes();
    out[8..12].copy_from_slice(&new_total);

    Ok(out)
}
