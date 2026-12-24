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

//! AES-128-CBC encrypt/decrypt ported from `rijndael.c`.
//!
//! This is a direct port of Mike Scott's public-domain Rijndael implementation.
//! It is private to the crate (`mod aes;` in `lib.rs`).  The only caller is
//! `hash.rs` (hash72 signing).
//!
//! Design notes
//! - The C code used global mutable state (`Nk`, `Nb`, `Nr`, `fi[]`, `ri[]`,
//!   `fkey[]`, `rkey[]`).  The Rust port replaces it with an `AesContext`
//!   struct that is initialised from the key and carries all derived tables.
//! - Only AES-128 (Nk=4, Nb=4, Nr=10) is ever needed, so some code paths that
//!   the C code gated on Nb/Nk >= 6 or 8 are compiled away, but remain
//!   structurally identical for readability.
//! - `pack` / `unpack` are little-endian (same as the C code).
//! - The CBC helpers faithfully replicate the partial-block zero-padding
//!   behaviour of `aes_encrypt` / `aes_decrypt` in rijndael.c.

/// AES-128 block cipher context.  Holds the expanded forward and reverse key
/// schedules for one key, computed once at construction time.
pub(crate) struct AesContext {
    nb: usize,
    nr: usize,
    /// fi[j*3], fi[j*3+1], fi[j*3+2] for j in 0..Nb
    fi: [usize; 12],
    /// ri[j*3], ri[j*3+1], ri[j*3+2] for j in 0..Nb
    ri: [usize; 12],
    fkey: [u32; 44], // Nb*(Nr+1) = 4*11 = 44
    rkey: [u32; 44],
    fbsub: [u8; 256],
    rbsub: [u8; 256],
    ftable: [u32; 256],
    rtable: [u32; 256],
}

// ---------------------------------------------------------------------------
// Finite-field helpers (replicate C static functions)
// ---------------------------------------------------------------------------

fn xtime(a: u8) -> u8 {
    let b = if a & 0x80 != 0 { 0x1Bu8 } else { 0u8 };
    a.wrapping_shl(1) ^ b
}

fn bmul(x: u8, y: u8, ptab: &[u8; 256], ltab: &[u8; 256]) -> u8 {
    if x != 0 && y != 0 {
        let idx = (ltab[x as usize] as usize + ltab[y as usize] as usize) % 255;
        ptab[idx]
    } else {
        0
    }
}

fn pack(b: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*b)
}

fn unpack(a: u32, b: &mut [u8; 4]) {
    b.copy_from_slice(&a.to_le_bytes());
}

fn rotl8(x: u32) -> u32 {
    x.rotate_left(8)
}
fn rotl16(x: u32) -> u32 {
    x.rotate_left(16)
}
fn rotl24(x: u32) -> u32 {
    x.rotate_left(24)
}
/// Rotate a byte left by 1 (ROTL macro in rijndael.h).
fn rotl_u8(x: u8) -> u8 {
    x.rotate_left(1)
}

fn byte_sub(x: u8, ptab: &[u8; 256], ltab: &[u8; 256]) -> u8 {
    // multiplicative inverse
    let mut y = ptab[(255 - ltab[x as usize] as usize) % 256];
    let mut xx = y;
    xx = rotl_u8(xx);
    y ^= xx;
    xx = rotl_u8(xx);
    y ^= xx;
    xx = rotl_u8(xx);
    y ^= xx;
    xx = rotl_u8(xx);
    y ^= xx;
    y ^ 0x63
}

fn sub_byte_u32(a: u32, fbsub: &[u8; 256]) -> u32 {
    let mut b = [0u8; 4];
    unpack(a, &mut b);
    b[0] = fbsub[b[0] as usize];
    b[1] = fbsub[b[1] as usize];
    b[2] = fbsub[b[2] as usize];
    b[3] = fbsub[b[3] as usize];
    pack(&b)
}

fn product(x: u32, y: u32, ptab: &[u8; 256], ltab: &[u8; 256]) -> u8 {
    let mut xb = [0u8; 4];
    let mut yb = [0u8; 4];
    unpack(x, &mut xb);
    unpack(y, &mut yb);
    bmul(xb[0], yb[0], ptab, ltab)
        ^ bmul(xb[1], yb[1], ptab, ltab)
        ^ bmul(xb[2], yb[2], ptab, ltab)
        ^ bmul(xb[3], yb[3], ptab, ltab)
}

const INV_CO: [u8; 4] = [0x0B, 0x0D, 0x09, 0x0E]; // InCo

fn inv_mix_col(x: u32, ptab: &[u8; 256], ltab: &[u8; 256]) -> u32 {
    let mut m = pack(&INV_CO);
    let mut b = [0u8; 4];
    b[3] = product(m, x, ptab, ltab);
    m = rotl24(m);
    b[2] = product(m, x, ptab, ltab);
    m = rotl24(m);
    b[1] = product(m, x, ptab, ltab);
    m = rotl24(m);
    b[0] = product(m, x, ptab, ltab);
    pack(&b)
}

// ---------------------------------------------------------------------------
// Table generation (gentables + gkey combined into AesContext::new)
// ---------------------------------------------------------------------------

impl AesContext {
    pub(crate) fn new(key: &[u8; 16]) -> Self {
        // ------------------------------------------------------------------
        // gentables()
        // ------------------------------------------------------------------
        let mut ptab = [0u8; 256];
        let mut ltab = [0u8; 256];
        ltab[0] = 0;
        ptab[0] = 1;
        ltab[1] = 0;
        ptab[1] = 3;
        ltab[3] = 1;
        for i in 2..256usize {
            ptab[i] = ptab[i - 1] ^ xtime(ptab[i - 1]);
            ltab[ptab[i] as usize] = i as u8;
        }

        let mut fbsub = [0u8; 256];
        let mut rbsub = [0u8; 256];
        fbsub[0] = 0x63;
        rbsub[0x63] = 0;
        for (i, slot) in fbsub.iter_mut().enumerate().skip(1) {
            let y = byte_sub(i as u8, &ptab, &ltab);
            *slot = y;
            rbsub[y as usize] = i as u8;
        }

        let mut rco = [0u32; 30];
        let mut y: u8 = 1;
        for item in rco.iter_mut() {
            *item = y as u32;
            y = xtime(y);
        }

        let mut ftable = [0u32; 256];
        let mut rtable = [0u32; 256];
        for i in 0..256usize {
            let yf = fbsub[i];
            let b0 = xtime(yf);
            let b = [b0, yf, yf, yf ^ b0]; // [b0, b1, b2, b3] -> [xtime(y), y, y, y^xtime(y)]
                                           // C: b[3]=y^xtime(y); b[2]=y; b[1]=y; b[0]=xtime(y)
                                           // pack is little-endian: b[0] is byte 0
            ftable[i] = pack(&b);

            let yr = rbsub[i];
            let rb = [
                bmul(INV_CO[3], yr, &ptab, &ltab),
                bmul(INV_CO[2], yr, &ptab, &ltab),
                bmul(INV_CO[1], yr, &ptab, &ltab),
                bmul(INV_CO[0], yr, &ptab, &ltab),
            ];
            // C: b[3]=bmul(InCo[0],y); b[2]=bmul(InCo[1],y); b[1]=bmul(InCo[2],y); b[0]=bmul(InCo[3],y)
            rtable[i] = pack(&rb);
        }

        // ------------------------------------------------------------------
        // gkey(4, 4, key)  — AES-128: Nb=4, Nk=4, Nr=10
        // ------------------------------------------------------------------
        let nb: usize = 4;
        let nk: usize = 4;
        let nr: usize = if nb >= nk { 6 + nb } else { 6 + nk }; // 10

        // C1=1, C2=2, C3=3 (because Nb < 8)
        let (c1, c2, c3): (usize, usize, usize) = (1, 2, 3);

        let mut fi = [0usize; 12]; // nb * 3 = 12
        let mut ri = [0usize; 12];
        for j in 0..nb {
            let m = j * 3;
            fi[m] = (j + c1) % nb;
            fi[m + 1] = (j + c2) % nb;
            fi[m + 2] = (j + c3) % nb;
            ri[m] = (nb + j - c1) % nb;
            ri[m + 1] = (nb + j - c2) % nb;
            ri[m + 2] = (nb + j - c3) % nb;
        }

        let n = nb * (nr + 1); // 44
        let mut fkey = [0u32; 44];

        // Load cipher key
        for i in 0..nk {
            let chunk: [u8; 4] = key[i * 4..i * 4 + 4].try_into().expect("key slice");
            fkey[i] = pack(&chunk);
        }

        // Expand
        let mut k = 0usize;
        let mut j = nk;
        while j < n {
            fkey[j] = fkey[j - nk] ^ sub_byte_u32(rotl24(fkey[j - 1]), &fbsub) ^ rco[k];
            // Nk=4 <= 6, so the simple branch:
            for i in 1..nk {
                if i + j < n {
                    fkey[i + j] = fkey[i + j - nk] ^ fkey[i + j - 1];
                }
            }
            j += nk;
            k += 1;
        }

        // Reverse key schedule for decryption
        let mut rkey = [0u32; 44];
        for jj in 0..nb {
            rkey[jj + n - nb] = fkey[jj];
        }
        let mut i = nb;
        while i < n - nb {
            let kk = n - nb - i;
            for jj in 0..nb {
                rkey[kk + jj] = inv_mix_col(fkey[i + jj], &ptab, &ltab);
            }
            i += nb;
        }
        for jj in (n - nb)..n {
            rkey[jj + nb - n] = fkey[jj];
        }

        Self {
            nb,
            nr,
            fi,
            ri,
            fkey,
            rkey,
            fbsub,
            rbsub,
            ftable,
            rtable,
        }
    }

    // -----------------------------------------------------------------------
    // encrypt / decrypt single 16-byte block (in-place)
    // -----------------------------------------------------------------------

    pub(crate) fn encrypt_block(&self, block: &mut [u8; 16]) {
        let nb = self.nb; // 4

        let mut a = [0u32; 8];
        let mut b = [0u32; 8];

        for i in 0..nb {
            let chunk: [u8; 4] = block[i * 4..i * 4 + 4].try_into().expect("block slice");
            a[i] = pack(&chunk) ^ self.fkey[i];
        }

        let mut k = nb;

        // Rounds 1..Nr-1
        for _ in 1..self.nr {
            for (j, m) in (0..nb).map(|jj| (jj, jj * 3)) {
                b[j] = self.fkey[k]
                    ^ self.ftable[(a[j] & 0xff) as usize]
                    ^ rotl8(self.ftable[((a[self.fi[m]] >> 8) & 0xff) as usize])
                    ^ rotl16(self.ftable[((a[self.fi[m + 1]] >> 16) & 0xff) as usize])
                    ^ rotl24(self.ftable[(a[self.fi[m + 2]] >> 24) as usize]);
                k += 1;
            }
            a[..nb].copy_from_slice(&b[..nb]);
        }

        // Last round (SubBytes only, no MixColumns)
        let mut out = [0u32; 4];
        for (j, m) in (0..nb).map(|jj| (jj, jj * 3)) {
            out[j] = self.fkey[k]
                ^ (self.fbsub[(a[j] & 0xff) as usize] as u32)
                ^ rotl8(self.fbsub[((a[self.fi[m]] >> 8) & 0xff) as usize] as u32)
                ^ rotl16(self.fbsub[((a[self.fi[m + 1]] >> 16) & 0xff) as usize] as u32)
                ^ rotl24(self.fbsub[(a[self.fi[m + 2]] >> 24) as usize] as u32);
            k += 1;
        }

        for i in 0..nb {
            let mut tmp = [0u8; 4];
            unpack(out[i], &mut tmp);
            block[i * 4..i * 4 + 4].copy_from_slice(&tmp);
        }
    }

    pub(crate) fn decrypt_block(&self, block: &mut [u8; 16]) {
        let nb = self.nb; // 4

        let mut a = [0u32; 8];
        let mut b = [0u32; 8];

        for i in 0..nb {
            let chunk: [u8; 4] = block[i * 4..i * 4 + 4].try_into().expect("block slice");
            a[i] = pack(&chunk) ^ self.rkey[i];
        }

        let mut k = nb;

        // Rounds 1..Nr-1
        for _ in 1..self.nr {
            for (j, m) in (0..nb).map(|jj| (jj, jj * 3)) {
                b[j] = self.rkey[k]
                    ^ self.rtable[(a[j] & 0xff) as usize]
                    ^ rotl8(self.rtable[((a[self.ri[m]] >> 8) & 0xff) as usize])
                    ^ rotl16(self.rtable[((a[self.ri[m + 1]] >> 16) & 0xff) as usize])
                    ^ rotl24(self.rtable[(a[self.ri[m + 2]] >> 24) as usize]);
                k += 1;
            }
            a[..nb].copy_from_slice(&b[..nb]);
        }

        // Last round (InvSubBytes only, no InvMixColumns)
        let mut out = [0u32; 4];
        for (j, m) in (0..nb).map(|jj| (jj, jj * 3)) {
            out[j] = self.rkey[k]
                ^ (self.rbsub[(a[j] & 0xff) as usize] as u32)
                ^ rotl8(self.rbsub[((a[self.ri[m]] >> 8) & 0xff) as usize] as u32)
                ^ rotl16(self.rbsub[((a[self.ri[m + 1]] >> 16) & 0xff) as usize] as u32)
                ^ rotl24(self.rbsub[(a[self.ri[m + 2]] >> 24) as usize] as u32);
            k += 1;
        }

        for i in 0..nb {
            let mut tmp = [0u8; 4];
            unpack(out[i], &mut tmp);
            block[i * 4..i * 4 + 4].copy_from_slice(&tmp);
        }
    }
}

// ---------------------------------------------------------------------------
// CBC helpers — faithful port of aes_encrypt / aes_decrypt in rijndael.c
// ---------------------------------------------------------------------------

/// AES-128-CBC encrypt.
///
/// Mirrors `aes_encrypt()` from rijndael.c exactly:
/// - Processes complete 16-byte blocks normally.
/// - If `input` is not a multiple of 16 the last partial block is zero-padded.
/// - The output length always equals the padded length (same as input length
///   rounded up to the next 16-byte boundary), but the caller-visible API
///   promises the output length equals `input.len()` rounded up — matching the
///   C CBC wrapper which writes `sizeof(block)` for the last partial block.
pub(crate) fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], input: &[u8]) -> Vec<u8> {
    let ctx = AesContext::new(key);
    let mut iv_cur = *iv;
    let len = input.len();
    let partial = len % 16;
    let total_blocks = len / 16 + if partial != 0 { 1 } else { 0 };
    if total_blocks == 0 {
        return Vec::new();
    }
    // output length: C writes full blocks including the last padded block
    let out_len = total_blocks * 16;
    let mut output = vec![0u8; out_len];

    for blockno in 0..total_blocks {
        let fraction = if blockno == total_blocks - 1 && partial != 0 {
            partial
        } else {
            16
        };

        let mut block = [0u8; 16];
        block[..fraction].copy_from_slice(&input[blockno * 16..blockno * 16 + fraction]);

        // XOR with IV (current)
        for i in 0..fraction {
            block[i] = input[blockno * 16 + i] ^ iv_cur[i];
        }
        // remaining bytes in block stay 0 after XOR with zero-IV (already set)

        ctx.encrypt_block(&mut block);
        iv_cur = block;
        output[blockno * 16..blockno * 16 + 16].copy_from_slice(&block);
    }

    output
}

/// AES-128-CBC decrypt.
///
/// Mirrors `aes_decrypt()` from rijndael.c exactly:
/// - Processes complete 16-byte blocks normally.
/// - If `input` is not a multiple of 16, the last partial block is zero-padded
///   before decryption and only `fraction` output bytes are written.
pub(crate) fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], input: &[u8]) -> Vec<u8> {
    let ctx = AesContext::new(key);
    let len = input.len();
    let partial = len % 16;
    let total_blocks = len / 16 + if partial != 0 { 1 } else { 0 };
    if total_blocks == 0 {
        return Vec::new();
    }
    let out_len = total_blocks * 16;
    let mut output = vec![0u8; out_len];

    for blockno in 0..total_blocks {
        let fraction = if blockno == total_blocks - 1 && partial != 0 {
            partial
        } else {
            16
        };

        let mut block = [0u8; 16];
        block[..fraction].copy_from_slice(&input[blockno * 16..blockno * 16 + fraction]);

        ctx.decrypt_block(&mut block);

        let ctext_ptr: &[u8] = if blockno == 0 {
            iv
        } else {
            &input[(blockno - 1) * 16..blockno * 16]
        };

        for i in 0..fraction {
            output[blockno * 16 + i] = ctext_ptr[i] ^ block[i];
        }
    }

    output
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn hex_encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// NIST FIPS 197 Appendix B test vector for AES-128 ECB.
    #[test]
    fn aes_ecb_nist_vector() {
        let key: [u8; 16] = hex_decode("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let plaintext: [u8; 16] = hex_decode("6bc1bee22e409f96e93d7e117393172a")
            .try_into()
            .unwrap();
        let expected_ct = "3ad77bb40d7a3660a89ecaf32466ef97";

        let ctx = AesContext::new(&key);

        // Encrypt
        let mut block = plaintext;
        ctx.encrypt_block(&mut block);
        assert_eq!(hex_encode(&block), expected_ct);

        // Decrypt
        ctx.decrypt_block(&mut block);
        assert_eq!(block, plaintext);
    }

    /// CBC round-trip: encrypt then decrypt should recover the original.
    #[test]
    fn aes_cbc_roundtrip() {
        let key = [0x42u8; 16];
        let iv = [0x11u8; 16];
        let plain = b"Hello, World! 32-byte test data!";
        let ct = aes128_cbc_encrypt(&key, &iv, plain);
        let pt = aes128_cbc_decrypt(&key, &iv, &ct[..plain.len()]);
        assert_eq!(&pt[..plain.len()], plain);
    }
}
