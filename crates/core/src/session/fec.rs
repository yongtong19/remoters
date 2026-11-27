//! Systematic GF(2^8) Cauchy Reed-Solomon erasure coding and video datagram reassembly.
//!
//! Video frames that fit within `MAX_DATA_SHARDS` QUIC datagrams are split into `k` data
//! shards and protected by `m` (~20%, minimum 2) systematic Cauchy parity shards. Any
//! subset of `k` out of `k + m` shards reconstructs the original frame in 0-RTT without
//! retransmissions or keyframe requests.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};
use bytes::{BufMut, Bytes, BytesMut};

use crate::video::MAX_ACCESS_UNIT;

/// Distinct 1-byte magic prefix marking single-block host->viewer FEC video datagrams.
///
/// Host->viewer currently carries no other datagrams; viewer->host input datagrams are
/// strictly in the opposite direction and remain untouched.
pub const FEC_VIDEO_MAGIC: u8 = 0xFE;

/// Distinct 1-byte magic prefix marking multi-block host->viewer FEC video datagrams.
///
/// Large keyframes that exceed a single GF(2^8) block are split into balanced blocks so
/// they remain on 0-RTT QUIC datagrams instead of falling back to HoL-blocking uni streams.
pub const FEC_VIDEO_MAGIC_V2: u8 = 0xFD;

/// Distinct 1-byte magic prefix marking single-block FEC video datagrams carrying an
/// RFI (Reference Frame Invalidation) recovery P-frame.
pub const FEC_VIDEO_MAGIC_RFI: u8 = 0xFC;

/// Distinct 1-byte magic prefix marking multi-block FEC video datagrams carrying an
/// RFI (Reference Frame Invalidation) recovery P-frame.
pub const FEC_VIDEO_MAGIC_V2_RFI: u8 = 0xF9;

/// Wire header size for every single-block FEC video datagram:
/// `[magic: 1][sequence: 8][timestamp: 8][host_latency_us: 4][frame_len: 4][k: 1][m: 1][idx: 1]`
pub const FEC_HEADER_SIZE: usize = 28;

/// Wire header size for every multi-block FEC video datagram:
/// `[magic: 1][sequence: 8][timestamp: 8][host_latency_us: 4][frame_len: 4][blocks: 1][block_idx: 1][k: 1][m: 1][idx: 1]`
pub const FEC_V2_HEADER_SIZE: usize = 30;

/// Minimum useful payload bytes per datagram shard before falling back to uni-streams.
pub const MIN_SHARD_PAYLOAD: usize = 64;

/// Maximum data shards per FEC block (~190-200 KiB at typical QUIC MTU).
pub const MAX_DATA_SHARDS: usize = 180;

/// Maximum total shards (`k + m`) representable with distinct GF(2^8) Cauchy coordinates.
pub const MAX_TOTAL_SHARDS: usize = 255;

/// Maximum number of FEC blocks for a single multi-block frame (~750 KiB at 1200 B MTU).
pub const MAX_FEC_BLOCKS: usize = 4;

/// Adaptive FEC parity ratio bounds (5% to 35%).
pub const MIN_PARITY_RATIO: f32 = 0.05;
pub const DEFAULT_PARITY_RATIO: f32 = 0.10;
#[cfg(test)]
pub const LEGACY_PARITY_RATIO: f32 = 0.20;
pub const MAX_PARITY_RATIO: f32 = 0.35;

/// Maximum concurrent incomplete FEC frames buffered on the viewer.
const MAX_INCOMPLETE_FRAMES: usize = 16;

/// Maximum number of recently completed frame sequences remembered to ignore trailing
/// redundant parity shards without recreating incomplete buckets.
const MAX_COMPLETED_SEQUENCES: usize = 256;

/// Time after the first shard arrives before an incomplete FEC frame is considered
/// genuinely unrecoverable.
pub const FEC_FRAME_TIMEOUT: Duration = Duration::from_millis(80);

// ---------------------------------------------------------------------------
// GF(2^8) arithmetic over primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D)
// ---------------------------------------------------------------------------

const GF_POLY: u16 = 0x11D;

const fn build_exp_log_tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= GF_POLY;
        }
        i += 1;
    }
    exp[510] = exp[0];
    exp[511] = exp[1];
    (exp, log)
}

const GF_TABLES: ([u8; 512], [u8; 256]) = build_exp_log_tables();
const GF_EXP: &[u8; 512] = &GF_TABLES.0;
const GF_LOG: &[u8; 256] = &GF_TABLES.1;

#[inline]
fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    GF_EXP[usize::from(GF_LOG[usize::from(a)]) + usize::from(GF_LOG[usize::from(b)])]
}

#[inline]
fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0, "division by zero in GF(2^8)");
    GF_EXP[255 - usize::from(GF_LOG[usize::from(a)])]
}

/// Lazily initialized 256x256 multiplication table for fast branchless scalar slice operations.
fn mul_table() -> &'static [[u8; 256]; 256] {
    static TABLE: OnceLock<Box<[[u8; 256]; 256]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut tbl = Box::new([[0u8; 256]; 256]);
        for a in 1..256usize {
            let log_a = usize::from(GF_LOG[a]);
            let row = &mut tbl[a];
            for (b, slot) in row.iter_mut().enumerate().skip(1) {
                *slot = GF_EXP[log_a + usize::from(GF_LOG[b])];
            }
        }
        tbl
    })
}

/// Cache-line-friendly 4-bit split lookup tables for a single GF(2^8) coefficient:
/// `lo[nibble] = coeff * nibble` and `hi[nibble] = coeff * (nibble << 4)`.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64", test))]
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct GfSplitRow {
    lo: [u8; 16],
    hi: [u8; 16],
}

/// Lazily initialized 4-bit split multiplication tables (8 KiB total) for SIMD nibble
/// shuffle (`vqtbl1q_u8` / `_mm_shuffle_epi8` / `_mm256_shuffle_epi8`).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64", test))]
fn split_mul_tables() -> &'static [GfSplitRow; 256] {
    static TABLES: OnceLock<Box<[GfSplitRow; 256]>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables = Box::new(
            [GfSplitRow {
                lo: [0u8; 16],
                hi: [0u8; 16],
            }; 256],
        );
        for coeff in 1..256usize {
            let c = coeff as u8;
            let row = &mut tables[coeff];
            for nibble in 1..16u8 {
                row.lo[usize::from(nibble)] = gf_mul(c, nibble);
                row.hi[usize::from(nibble)] = gf_mul(c, nibble << 4);
            }
        }
        tables
    })
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64", test))]
#[inline]
fn gf_mul_slice_xor_split_scalar(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d ^= lo[usize::from(s & 0x0F)] ^ hi[usize::from(s >> 4)];
    }
}

#[inline]
fn gf_mul_slice_xor_scalar(dst: &mut [u8], src: &[u8], coeff: u8) {
    let row = &mul_table()[usize::from(coeff)];
    for (d, &s) in dst.iter_mut().zip(src) {
        *d ^= row[usize::from(s)];
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn gf_mul_slice_xor_neon(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    use core::arch::aarch64::{
        vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vqtbl1q_u8, vshrq_n_u8, vst1q_u8,
    };

    let len = dst.len().min(src.len());
    let mut dst_ptr = dst.as_mut_ptr();
    let mut src_ptr = src.as_ptr();
    let mut rem = len;

    // SAFETY: `lo` and `hi` are 16-byte arrays valid for 128-bit NEON loads.
    let (lo_tbl, hi_tbl) = unsafe { (vld1q_u8(lo.as_ptr()), vld1q_u8(hi.as_ptr())) };
    let mask_lo = vdupq_n_u8(0x0F);

    while rem >= 32 {
        // SAFETY: `rem >= 32` guarantees `src_ptr` and `dst_ptr` have >= 32 valid bytes.
        let (s0, s1, d0, d1) = unsafe {
            (
                vld1q_u8(src_ptr),
                vld1q_u8(src_ptr.add(16)),
                vld1q_u8(dst_ptr),
                vld1q_u8(dst_ptr.add(16)),
            )
        };

        let p0_lo = vqtbl1q_u8(lo_tbl, vandq_u8(s0, mask_lo));
        let p0_hi = vqtbl1q_u8(hi_tbl, vshrq_n_u8::<4>(s0));
        let p1_lo = vqtbl1q_u8(lo_tbl, vandq_u8(s1, mask_lo));
        let p1_hi = vqtbl1q_u8(hi_tbl, vshrq_n_u8::<4>(s1));

        let out0 = veorq_u8(d0, veorq_u8(p0_lo, p0_hi));
        let out1 = veorq_u8(d1, veorq_u8(p1_lo, p1_hi));

        // SAFETY: `rem >= 32` guarantees `dst_ptr` has >= 32 valid writable bytes and
        // advancing both pointers by 32 stays within or at one-past-end of their slices.
        unsafe {
            vst1q_u8(dst_ptr, out0);
            vst1q_u8(dst_ptr.add(16), out1);
            src_ptr = src_ptr.add(32);
            dst_ptr = dst_ptr.add(32);
        }
        rem -= 32;
    }

    if rem >= 16 {
        // SAFETY: `rem >= 16` guarantees `src_ptr` and `dst_ptr` have >= 16 valid bytes.
        let (s0, d0) = unsafe { (vld1q_u8(src_ptr), vld1q_u8(dst_ptr)) };
        let p0_lo = vqtbl1q_u8(lo_tbl, vandq_u8(s0, mask_lo));
        let p0_hi = vqtbl1q_u8(hi_tbl, vshrq_n_u8::<4>(s0));
        let out0 = veorq_u8(d0, veorq_u8(p0_lo, p0_hi));
        // SAFETY: `rem >= 16` guarantees `dst_ptr` has >= 16 valid writable bytes.
        unsafe {
            vst1q_u8(dst_ptr, out0);
        }
        rem -= 16;
    }

    if rem > 0 {
        let tail_start = len - rem;
        gf_mul_slice_xor_split_scalar(&mut dst[tail_start..len], &src[tail_start..len], lo, hi);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gf_mul_slice_xor_avx2(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_and_si128, _mm_loadu_si128, _mm_set1_epi8, _mm_shuffle_epi8,
        _mm_srli_epi16, _mm_storeu_si128, _mm_xor_si128, _mm256_and_si256,
        _mm256_broadcastsi128_si256, _mm256_loadu_si256, _mm256_set1_epi8, _mm256_shuffle_epi8,
        _mm256_srli_epi16, _mm256_storeu_si256, _mm256_xor_si256,
    };

    let len = dst.len().min(src.len());
    let mut dst_ptr = dst.as_mut_ptr();
    let mut src_ptr = src.as_ptr();
    let mut rem = len;

    // SAFETY: `lo` and `hi` are 16-byte arrays valid for unaligned 128-bit loads.
    let (lo_128, hi_128) = unsafe {
        (
            _mm_loadu_si128(lo.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(hi.as_ptr().cast::<__m128i>()),
        )
    };
    let lo_tbl = _mm256_broadcastsi128_si256(lo_128);
    let hi_tbl = _mm256_broadcastsi128_si256(hi_128);
    let mask_lo = _mm256_set1_epi8(0x0F);

    while rem >= 32 {
        // SAFETY: `rem >= 32` guarantees `src_ptr` and `dst_ptr` have >= 32 valid bytes.
        let (s, d) = unsafe {
            (
                _mm256_loadu_si256(src_ptr.cast::<__m256i>()),
                _mm256_loadu_si256(dst_ptr.cast::<__m256i>()),
            )
        };

        let s_lo = _mm256_and_si256(s, mask_lo);
        let s_hi = _mm256_and_si256(_mm256_srli_epi16::<4>(s), mask_lo);
        let p_lo = _mm256_shuffle_epi8(lo_tbl, s_lo);
        let p_hi = _mm256_shuffle_epi8(hi_tbl, s_hi);
        let out = _mm256_xor_si256(d, _mm256_xor_si256(p_lo, p_hi));

        // SAFETY: `rem >= 32` guarantees `dst_ptr` has >= 32 valid writable bytes and
        // advancing both pointers by 32 stays within or at one-past-end of their slices.
        unsafe {
            _mm256_storeu_si256(dst_ptr.cast::<__m256i>(), out);
            src_ptr = src_ptr.add(32);
            dst_ptr = dst_ptr.add(32);
        }
        rem -= 32;
    }

    if rem >= 16 {
        let mask_lo_128 = _mm_set1_epi8(0x0F);
        // SAFETY: `rem >= 16` guarantees `src_ptr` and `dst_ptr` have >= 16 valid bytes.
        let (s, d) = unsafe {
            (
                _mm_loadu_si128(src_ptr.cast::<__m128i>()),
                _mm_loadu_si128(dst_ptr.cast::<__m128i>()),
            )
        };
        let s_lo = _mm_and_si128(s, mask_lo_128);
        let s_hi = _mm_and_si128(_mm_srli_epi16::<4>(s), mask_lo_128);
        let p_lo = _mm_shuffle_epi8(lo_128, s_lo);
        let p_hi = _mm_shuffle_epi8(hi_128, s_hi);
        let out = _mm_xor_si128(d, _mm_xor_si128(p_lo, p_hi));
        // SAFETY: `rem >= 16` guarantees `dst_ptr` has >= 16 valid writable bytes.
        unsafe {
            _mm_storeu_si128(dst_ptr.cast::<__m128i>(), out);
        }
        rem -= 16;
    }

    if rem > 0 {
        let tail_start = len - rem;
        gf_mul_slice_xor_split_scalar(&mut dst[tail_start..len], &src[tail_start..len], lo, hi);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn gf_mul_slice_xor_ssse3(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_loadu_si128, _mm_set1_epi8, _mm_shuffle_epi8, _mm_srli_epi16,
        _mm_storeu_si128, _mm_xor_si128,
    };

    let len = dst.len().min(src.len());
    let mut dst_ptr = dst.as_mut_ptr();
    let mut src_ptr = src.as_ptr();
    let mut rem = len;

    // SAFETY: `lo` and `hi` are 16-byte arrays valid for unaligned 128-bit loads.
    let (lo_tbl, hi_tbl) = unsafe {
        (
            _mm_loadu_si128(lo.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(hi.as_ptr().cast::<__m128i>()),
        )
    };
    let mask_lo = _mm_set1_epi8(0x0F);

    while rem >= 16 {
        // SAFETY: `rem >= 16` guarantees `src_ptr` and `dst_ptr` have >= 16 valid bytes.
        let (s, d) = unsafe {
            (
                _mm_loadu_si128(src_ptr.cast::<__m128i>()),
                _mm_loadu_si128(dst_ptr.cast::<__m128i>()),
            )
        };
        let s_lo = _mm_and_si128(s, mask_lo);
        let s_hi = _mm_and_si128(_mm_srli_epi16::<4>(s), mask_lo);
        let p_lo = _mm_shuffle_epi8(lo_tbl, s_lo);
        let p_hi = _mm_shuffle_epi8(hi_tbl, s_hi);
        let out = _mm_xor_si128(d, _mm_xor_si128(p_lo, p_hi));

        // SAFETY: `rem >= 16` guarantees `dst_ptr` has >= 16 valid writable bytes and
        // advancing both pointers by 16 stays within or at one-past-end of their slices.
        unsafe {
            _mm_storeu_si128(dst_ptr.cast::<__m128i>(), out);
            src_ptr = src_ptr.add(16);
            dst_ptr = dst_ptr.add(16);
        }
        rem -= 16;
    }

    if rem > 0 {
        let tail_start = len - rem;
        gf_mul_slice_xor_split_scalar(&mut dst[tail_start..len], &src[tail_start..len], lo, hi);
    }
}

/// Computes `dst[i] ^= coeff * src[i]` across the slice in GF(2^8).
#[inline]
fn gf_mul_slice_xor(dst: &mut [u8], src: &[u8], coeff: u8) {
    debug_assert_eq!(dst.len(), src.len());
    let len = dst.len().min(src.len());
    if coeff == 0 || len == 0 {
        return;
    }
    if coeff == 1 {
        for (d, &s) in dst[..len].iter_mut().zip(&src[..len]) {
            *d ^= s;
        }
        return;
    }

    #[cfg(target_arch = "aarch64")]
    {
        if len >= 16 && std::arch::is_aarch64_feature_detected!("neon") {
            let row = &split_mul_tables()[usize::from(coeff)];
            // SAFETY: NEON support verified above; `dst` and `src` are valid non-overlapping slices.
            unsafe { gf_mul_slice_xor_neon(&mut dst[..len], &src[..len], &row.lo, &row.hi) };
            return;
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        if len >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            let row = &split_mul_tables()[usize::from(coeff)];
            // SAFETY: AVX2 support verified at runtime via `is_x86_feature_detected!`.
            unsafe { gf_mul_slice_xor_avx2(&mut dst[..len], &src[..len], &row.lo, &row.hi) };
            return;
        }
        if len >= 16 && std::arch::is_x86_feature_detected!("ssse3") {
            let row = &split_mul_tables()[usize::from(coeff)];
            // SAFETY: SSSE3 support verified at runtime via `is_x86_feature_detected!`.
            unsafe { gf_mul_slice_xor_ssse3(&mut dst[..len], &src[..len], &row.lo, &row.hi) };
            return;
        }
    }

    gf_mul_slice_xor_scalar(&mut dst[..len], &src[..len], coeff);
}

/// Cauchy parity matrix entry `P[parity_idx][data_idx] = 1 / ((k + parity_idx) ^ data_idx)`.
///
/// Because `data_idx in 0..k` and `k + parity_idx in k..k+m` with `k + m <= 255`,
/// all coordinates are distinct elements of GF(2^8), guaranteeing that every square
/// submatrix of `P` is strictly invertible.
#[inline]
fn cauchy_coeff(data_shards: usize, parity_idx: usize, data_idx: usize) -> u8 {
    let x = (data_shards + parity_idx) as u8;
    let y = data_idx as u8;
    gf_inv(x ^ y)
}

/// Inverts a square `n x n` matrix over GF(2^8) using Gauss-Jordan elimination.
fn invert_matrix(mut mat: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>> {
    let n = mat.len();
    let mut inv = vec![vec![0u8; n]; n];
    for (i, row) in inv.iter_mut().enumerate() {
        row[i] = 1;
    }

    for col in 0..n {
        let pivot = (col..n)
            .find(|&row| mat[row][col] != 0)
            .ok_or_else(|| anyhow::anyhow!("Singular GF(2^8) matrix during RS decode."))?;
        if pivot != col {
            mat.swap(col, pivot);
            inv.swap(col, pivot);
        }

        let inv_diag = gf_inv(mat[col][col]);
        if inv_diag != 1 {
            for v in &mut mat[col] {
                *v = gf_mul(*v, inv_diag);
            }
            for v in &mut inv[col] {
                *v = gf_mul(*v, inv_diag);
            }
        }

        let pivot_mat = mat[col].clone();
        let pivot_inv = inv[col].clone();
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = mat[row][col];
            if factor != 0 {
                gf_mul_slice_xor(&mut mat[row], &pivot_mat, factor);
                gf_mul_slice_xor(&mut inv[row], &pivot_inv, factor);
            }
        }
    }

    Ok(inv)
}

// ---------------------------------------------------------------------------
// Systematic Reed-Solomon shard encoding & erasure decoding
// ---------------------------------------------------------------------------

#[inline]
fn parity_ratio_bps(parity_ratio: f32) -> usize {
    let clamped = parity_ratio.clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
    (clamped * 10_000.0).round() as usize
}

/// Computes the number of parity shards for `data_shards` using an explicit `parity_ratio`
/// clamped to `[MIN_PARITY_RATIO, MAX_PARITY_RATIO]` (5%–35%).
///
/// Uses a minimum of 1 parity shard (avoiding 200% overhead on 1-shard frames while still
/// recovering single-packet loss in 0-RTT).
pub fn parity_shard_count_for_ratio(data_shards: usize, parity_ratio: f32) -> usize {
    if data_shards == 0 || data_shards >= MAX_TOTAL_SHARDS {
        return 0;
    }
    let bps = parity_ratio_bps(parity_ratio);
    let target = data_shards.saturating_mul(bps).div_ceil(10_000);
    target.max(1).min(MAX_TOTAL_SHARDS - data_shards)
}

/// Computes the default number of parity shards (~20% overhead, minimum 1) for `data_shards`.
#[cfg(test)]
pub fn parity_shard_count(data_shards: usize) -> usize {
    parity_shard_count_for_ratio(data_shards, LEGACY_PARITY_RATIO)
}

/// Maximum data shards per FEC block that still allows the full `parity_ratio` within
/// `MAX_TOTAL_SHARDS`.
fn max_data_shards_for_ratio(parity_ratio: f32) -> usize {
    let bps = parity_ratio_bps(parity_ratio);
    let by_ratio = (MAX_TOTAL_SHARDS * 10_000) / (10_000 + bps);
    by_ratio.clamp(1, MAX_DATA_SHARDS)
}

/// Deterministic balanced byte partition `[start, end)` of `frame_len` across `block_count`
/// FEC blocks. Every block differs in length by at most 1 byte.
#[inline]
fn block_byte_range(frame_len: usize, block_count: usize, block_idx: usize) -> (usize, usize) {
    let base = frame_len / block_count;
    let rem = frame_len % block_count;
    let start = block_idx * base + block_idx.min(rem);
    let len = base + usize::from(block_idx < rem);
    (start, start + len)
}

/// Adaptive FEC parity-ratio controller reacting to viewer recovery/erasure feedback and
/// QUIC packet-loss observations within `[MIN_PARITY_RATIO, MAX_PARITY_RATIO]` (5%–35%).
#[derive(Clone, Debug)]
pub struct AdaptiveFecController {
    ratio: f32,
    last_decay: Instant,
    clean_samples_since_loss: u32,
    last_lost_packets: u64,
    last_sent_datagrams: u64,
}

impl AdaptiveFecController {
    pub fn new(now: Instant) -> Self {
        Self {
            ratio: DEFAULT_PARITY_RATIO,
            last_decay: now,
            clean_samples_since_loss: 0,
            last_lost_packets: 0,
            last_sent_datagrams: 0,
        }
    }

    pub fn parity_ratio(&self) -> f32 {
        self.ratio
    }

    /// Incorporates viewer-reported FEC recovery and erasure deltas.
    pub fn record_viewer_feedback(
        &mut self,
        recovered_frames: u16,
        erased_frames: u16,
        recovered_shards: u16,
        total_data_shards: u16,
        now: Instant,
    ) {
        if erased_frames > 0 {
            let bump = 0.12 * f32::from(erased_frames.min(3));
            self.ratio = (self.ratio + bump)
                .max(self.ratio * 1.5)
                .clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
            self.clean_samples_since_loss = 0;
            self.last_decay = now;
            return;
        }
        if recovered_shards > 0 {
            let denom = f32::from(total_data_shards.max(recovered_shards).max(1));
            let loss_rate = f32::from(recovered_shards) / denom;
            let target =
                (loss_rate * 2.0 + MIN_PARITY_RATIO).clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
            if target > self.ratio {
                self.ratio = target;
                self.clean_samples_since_loss = 0;
                self.last_decay = now;
            } else if self.ratio > target + 0.03
                && now.saturating_duration_since(self.last_decay) >= Duration::from_millis(500)
            {
                self.ratio = (self.ratio - 0.02).max(target);
                self.last_decay = now;
            }
            return;
        }
        if recovered_frames > 0 {
            self.ratio = (self.ratio + 0.05).clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
            self.clean_samples_since_loss = 0;
            self.last_decay = now;
        }
    }

    /// Bumps parity ratio when the viewer requests a recovery keyframe.
    pub fn record_keyframe_request(&mut self, now: Instant) {
        self.ratio = (self.ratio + 0.04).clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
        self.clean_samples_since_loss = 0;
        self.last_decay = now;
    }

    /// Observes cumulative QUIC datagrams sent and packets lost; ramps up quickly on loss
    /// and decays smoothly back toward 5% during clean intervals.
    pub fn observe_transport_sample(
        &mut self,
        sent_datagrams: u64,
        lost_packets: u64,
        now: Instant,
    ) {
        let delta_sent = sent_datagrams.saturating_sub(self.last_sent_datagrams);
        let delta_lost = lost_packets.saturating_sub(self.last_lost_packets);
        self.last_sent_datagrams = sent_datagrams;
        self.last_lost_packets = lost_packets;

        if delta_lost > 0 && delta_sent > 0 {
            let loss_rate = (delta_lost as f32) / (delta_sent.max(delta_lost) as f32);
            let target =
                (loss_rate * 2.0 + MIN_PARITY_RATIO).clamp(MIN_PARITY_RATIO, MAX_PARITY_RATIO);
            if target > self.ratio {
                self.ratio = target;
            }
            self.clean_samples_since_loss = 0;
            self.last_decay = now;
            return;
        }

        self.clean_samples_since_loss = self.clean_samples_since_loss.saturating_add(1);
        if self.clean_samples_since_loss >= 30
            && now.saturating_duration_since(self.last_decay) >= Duration::from_millis(500)
        {
            self.ratio = (self.ratio - 0.02).max(MIN_PARITY_RATIO);
            self.last_decay = now;
            self.clean_samples_since_loss = 0;
        }
    }
}

/// Returns whether a frame of `frame_len` bytes fits within single- or multi-block FEC
/// datagram limits for `max_datagram_size` and `parity_ratio`.
pub fn can_encode_frame_with_ratio(
    frame_len: usize,
    max_datagram_size: usize,
    parity_ratio: f32,
) -> bool {
    if frame_len == 0 || frame_len > MAX_ACCESS_UNIT {
        return false;
    }
    let max_k = max_data_shards_for_ratio(parity_ratio);
    let max_payload_v1 = max_datagram_size.saturating_sub(FEC_HEADER_SIZE);
    if max_payload_v1 < MIN_SHARD_PAYLOAD {
        return false;
    }
    let single_k = frame_len.div_ceil(max_payload_v1);
    if single_k <= max_k {
        let m = parity_shard_count_for_ratio(single_k, parity_ratio);
        return m >= 1 && single_k + m <= MAX_TOTAL_SHARDS;
    }
    let max_payload_v2 = max_datagram_size.saturating_sub(FEC_V2_HEADER_SIZE);
    if max_payload_v2 < MIN_SHARD_PAYLOAD {
        return false;
    }
    let total_shards = frame_len.div_ceil(max_payload_v2);
    let blocks = total_shards.div_ceil(max_k);
    blocks >= 2 && blocks <= MAX_FEC_BLOCKS
}

/// Returns whether a frame of `frame_len` bytes fits within FEC datagram limits for
/// `max_datagram_size` using the default 20% parity ratio.
#[cfg(test)]
pub fn can_encode_frame(frame_len: usize, max_datagram_size: usize) -> bool {
    can_encode_frame_with_ratio(frame_len, max_datagram_size, LEGACY_PARITY_RATIO)
}

/// Encodes `data_shards` equal-length slices into `parity_shards` systematic Cauchy
/// parity shards.
#[cfg(test)]
pub fn encode_parity_shards(data_shards: &[&[u8]], parity_shards: usize) -> Result<Vec<Vec<u8>>> {
    let k = data_shards.len();
    ensure!(
        (1..=MAX_DATA_SHARDS).contains(&k),
        "Invalid RS data shard count: {k}."
    );
    ensure!(
        parity_shards >= 1 && k + parity_shards <= MAX_TOTAL_SHARDS,
        "Invalid RS parity shard count: k={k}, m={parity_shards}."
    );
    let shard_len = data_shards[0].len();
    ensure!(shard_len > 0, "RS shard length must be positive.");
    for shard in data_shards {
        ensure!(shard.len() == shard_len, "RS data shard length mismatch.");
    }

    let mut parity = vec![vec![0u8; shard_len]; parity_shards];
    for (p_idx, p_buf) in parity.iter_mut().enumerate() {
        for (d_idx, d_buf) in data_shards.iter().enumerate() {
            let coeff = cauchy_coeff(k, p_idx, d_idx);
            gf_mul_slice_xor(p_buf, d_buf, coeff);
        }
    }
    Ok(parity)
}

/// Reconstructs all `k` data shards from any `>= k` received shards (indexed `0..k+m`).
///
/// Fast-paths when all `k` data shards are present (zero GF arithmetic). Otherwise,
/// solves only the `s x s` Cauchy sub-system for the `s <= m` missing data shards.
pub fn reconstruct_data_shards(
    data_shards: usize,
    parity_shards: usize,
    shard_len: usize,
    shards: &mut [Option<Vec<u8>>],
) -> Result<()> {
    let k = data_shards;
    let m = parity_shards;
    ensure!(
        (1..=MAX_DATA_SHARDS).contains(&k) && m >= 1 && k + m <= MAX_TOTAL_SHARDS,
        "Invalid RS parameters: k={k}, m={m}."
    );
    ensure!(
        shards.len() == k + m,
        "Shard buffer length ({}) does not match k+m ({}).",
        shards.len(),
        k + m
    );

    let missing_data: Vec<usize> = (0..k).filter(|&i| shards[i].is_none()).collect();
    if missing_data.is_empty() {
        return Ok(());
    }

    let needed = missing_data.len();
    let present_data: Vec<usize> = (0..k).filter(|&i| shards[i].is_some()).collect();
    let present_parity: Vec<usize> = (0..m)
        .filter(|&p| shards[k + p].is_some())
        .take(needed)
        .collect();

    ensure!(
        present_parity.len() == needed,
        "Not enough RS shards to recover: need {needed} parity shards, have {}.",
        present_parity.len()
    );

    // Build residual right-hand side for each chosen parity shard:
    //   rhs[a] = parity[q_a] ^ sum_{j in present_data} P[q_a][j] * data[j]
    //          = sum_{j in missing_data} P[q_a][j] * data[j]
    let mut rhs = Vec::with_capacity(needed);
    for &p_idx in &present_parity {
        let mut residual = shards[k + p_idx]
            .as_ref()
            .expect("selected parity shard present")
            .clone();
        ensure!(
            residual.len() == shard_len,
            "Parity shard length mismatch during RS decode."
        );
        for &d_idx in &present_data {
            let data = shards[d_idx].as_ref().expect("selected data shard present");
            ensure!(
                data.len() == shard_len,
                "Data shard length mismatch during RS decode."
            );
            let coeff = cauchy_coeff(k, p_idx, d_idx);
            gf_mul_slice_xor(&mut residual, data, coeff);
        }
        rhs.push(residual);
    }

    // Build and invert the s x s Cauchy submatrix A[a][b] = P[present_parity[a]][missing_data[b]].
    let mut submatrix = vec![vec![0u8; needed]; needed];
    for (a, &p_idx) in present_parity.iter().enumerate() {
        for (b, &d_idx) in missing_data.iter().enumerate() {
            submatrix[a][b] = cauchy_coeff(k, p_idx, d_idx);
        }
    }
    let inv = invert_matrix(submatrix)?;

    // Recover each missing data shard: data[L[b]] = sum_a inv[b][a] * rhs[a].
    for (b, &d_idx) in missing_data.iter().enumerate() {
        let mut recovered = vec![0u8; shard_len];
        for (a, rhs_row) in rhs.iter().enumerate() {
            gf_mul_slice_xor(&mut recovered, rhs_row, inv[b][a]);
        }
        shards[d_idx] = Some(recovered);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Frame-level QUIC datagram encoding & viewer reassembly
// ---------------------------------------------------------------------------

/// Metadata + payload of a recovered or transmitted video frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FecFrame {
    pub sequence: u64,
    pub timestamp: u64,
    pub host_latency_us: u32,
    pub rfi_recovery: bool,
    pub bytes: Vec<u8>,
}

/// Cumulative reassembler telemetry reported by [`FecReassembler::stats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FecReassemblerStats {
    pub completed_frames: u64,
    pub recovered_frames: u64,
    pub erased_frames: u64,
    pub recovered_shards: u64,
    pub completed_data_shards: u64,
}

#[derive(Clone, Copy, Debug)]
struct FecBlockPlan {
    block_idx: usize,
    byte_start: usize,
    byte_end: usize,
    k: usize,
    m: usize,
    shard_size: usize,
}

/// Two-phase streaming FEC encoder that emits all systematic data shards immediately
/// (before any GF(2^8) parity arithmetic runs) and computes parity shards lazily one at a
/// time. Large keyframes automatically split into balanced multi-block FEC groups
/// (`FEC_VIDEO_MAGIC_V2`) so they remain on 0-RTT QUIC datagrams.
#[derive(Debug)]
pub struct FecFrameEncoder<'a> {
    sequence: u64,
    timestamp: u64,
    host_latency_us: u32,
    rfi_recovery: bool,
    frame_len: u32,
    payload: &'a [u8],
    blocks: Vec<FecBlockPlan>,
}

impl<'a> FecFrameEncoder<'a> {
    /// Plans single- or multi-block FEC encoding for `payload` under `max_datagram_size`
    /// and `parity_ratio`. Returns `Ok(None)` if the frame exceeds datagram FEC limits.
    pub fn new(
        sequence: u64,
        timestamp: u64,
        host_latency_us: u32,
        payload: &'a [u8],
        max_datagram_size: usize,
        parity_ratio: f32,
    ) -> Result<Option<Self>> {
        if !can_encode_frame_with_ratio(payload.len(), max_datagram_size, parity_ratio) {
            return Ok(None);
        }
        let frame_len = u32::try_from(payload.len())?;
        let max_k = max_data_shards_for_ratio(parity_ratio);
        let max_payload_v1 = max_datagram_size - FEC_HEADER_SIZE;
        let single_k = payload.len().div_ceil(max_payload_v1);

        let blocks = if single_k <= max_k {
            let m = parity_shard_count_for_ratio(single_k, parity_ratio);
            let shard_size = payload.len().div_ceil(single_k);
            vec![FecBlockPlan {
                block_idx: 0,
                byte_start: 0,
                byte_end: payload.len(),
                k: single_k,
                m,
                shard_size,
            }]
        } else {
            let max_payload_v2 = max_datagram_size - FEC_V2_HEADER_SIZE;
            let total_shards = payload.len().div_ceil(max_payload_v2);
            let block_count = total_shards.div_ceil(max_k);
            if block_count < 2 || block_count > MAX_FEC_BLOCKS {
                return Ok(None);
            }
            let mut plans = Vec::with_capacity(block_count);
            for block_idx in 0..block_count {
                let (byte_start, byte_end) =
                    block_byte_range(payload.len(), block_count, block_idx);
                let block_len = byte_end - byte_start;
                let k = block_len.div_ceil(max_payload_v2);
                let m = parity_shard_count_for_ratio(k, parity_ratio);
                if k == 0 || k > MAX_DATA_SHARDS || m == 0 || k + m > MAX_TOTAL_SHARDS {
                    return Ok(None);
                }
                let shard_size = block_len.div_ceil(k);
                plans.push(FecBlockPlan {
                    block_idx,
                    byte_start,
                    byte_end,
                    k,
                    m,
                    shard_size,
                });
            }
            plans
        };

        Ok(Some(Self {
            sequence,
            timestamp,
            host_latency_us,
            rfi_recovery: false,
            frame_len,
            payload,
            blocks,
        }))
    }

    pub fn with_rfi_recovery(mut self, rfi_recovery: bool) -> Self {
        self.rfi_recovery = rfi_recovery;
        self
    }

    #[cfg(test)]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    #[cfg(test)]
    pub fn total_data_shards(&self) -> usize {
        self.blocks.iter().map(|b| b.k).sum()
    }

    #[cfg(test)]
    pub fn total_parity_shards(&self) -> usize {
        self.blocks.iter().map(|b| b.m).sum()
    }

    fn write_header(&self, buf: &mut BytesMut, block: FecBlockPlan, shard_idx: usize) {
        if self.blocks.len() == 1 {
            buf.put_u8(if self.rfi_recovery {
                FEC_VIDEO_MAGIC_RFI
            } else {
                FEC_VIDEO_MAGIC
            });
            buf.put_u64(self.sequence);
            buf.put_u64(self.timestamp);
            buf.put_u32(self.host_latency_us);
            buf.put_u32(self.frame_len);
            buf.put_u8(block.k as u8);
            buf.put_u8(block.m as u8);
            buf.put_u8(shard_idx as u8);
        } else {
            buf.put_u8(if self.rfi_recovery {
                FEC_VIDEO_MAGIC_V2_RFI
            } else {
                FEC_VIDEO_MAGIC_V2
            });
            buf.put_u64(self.sequence);
            buf.put_u64(self.timestamp);
            buf.put_u32(self.host_latency_us);
            buf.put_u32(self.frame_len);
            buf.put_u8(self.blocks.len() as u8);
            buf.put_u8(block.block_idx as u8);
            buf.put_u8(block.k as u8);
            buf.put_u8(block.m as u8);
            buf.put_u8(shard_idx as u8);
        }
    }

    fn header_size(&self) -> usize {
        if self.blocks.len() == 1 {
            FEC_HEADER_SIZE
        } else {
            FEC_V2_HEADER_SIZE
        }
    }

    /// Emits all systematic data shards across all blocks with zero GF(2^8) computation.
    pub fn data_shards(&self) -> impl Iterator<Item = Bytes> + '_ {
        let header_size = self.header_size();
        self.blocks.iter().copied().flat_map(move |block| {
            let block_bytes = &self.payload[block.byte_start..block.byte_end];
            (0..block.k).map(move |d_idx| {
                let mut buf = BytesMut::with_capacity(header_size + block.shard_size);
                self.write_header(&mut buf, block, d_idx);
                let start = d_idx * block.shard_size;
                if start < block_bytes.len() {
                    let end = (start + block.shard_size).min(block_bytes.len());
                    let slice = &block_bytes[start..end];
                    buf.put_slice(slice);
                    if slice.len() < block.shard_size {
                        buf.put_bytes(0, block.shard_size - slice.len());
                    }
                } else {
                    buf.put_bytes(0, block.shard_size);
                }
                buf.freeze()
            })
        })
    }

    /// Lazily computes and emits one Cauchy RS parity shard at a time across all blocks.
    pub fn parity_shards(&self) -> impl Iterator<Item = Bytes> + '_ {
        let header_size = self.header_size();
        self.blocks.iter().copied().flat_map(move |block| {
            let block_bytes = &self.payload[block.byte_start..block.byte_end];
            (0..block.m).map(move |p_idx| {
                let mut parity = vec![0u8; block.shard_size];
                for d_idx in 0..block.k {
                    let start = d_idx * block.shard_size;
                    if start >= block_bytes.len() {
                        break;
                    }
                    let end = (start + block.shard_size).min(block_bytes.len());
                    let slice = &block_bytes[start..end];
                    let coeff = cauchy_coeff(block.k, p_idx, d_idx);
                    gf_mul_slice_xor(&mut parity[..slice.len()], slice, coeff);
                }
                let mut buf = BytesMut::with_capacity(header_size + block.shard_size);
                self.write_header(&mut buf, block, block.k + p_idx);
                buf.put_slice(&parity);
                buf.freeze()
            })
        })
    }
}

/// Encodes a video frame into self-describing QUIC datagrams using an explicit parity
/// ratio (clamped to 5%–50%).
#[cfg(test)]
pub fn encode_frame_datagrams_with_ratio(
    sequence: u64,
    timestamp: u64,
    host_latency_us: u32,
    payload: &[u8],
    max_datagram_size: usize,
    parity_ratio: f32,
) -> Result<Option<Vec<Bytes>>> {
    let Some(encoder) = FecFrameEncoder::new(
        sequence,
        timestamp,
        host_latency_us,
        payload,
        max_datagram_size,
        parity_ratio,
    )?
    else {
        return Ok(None);
    };
    let mut packets =
        Vec::with_capacity(encoder.total_data_shards() + encoder.total_parity_shards());
    packets.extend(encoder.data_shards());
    packets.extend(encoder.parity_shards());
    Ok(Some(packets))
}

/// Encodes a video frame into `k + m` self-describing QUIC datagrams using the default
/// 20% parity ratio.
///
/// Returns `Ok(None)` if the frame does not fit within FEC datagram limits for
/// `max_datagram_size` (caller should fall back to a unidirectional QUIC stream).
#[cfg(test)]
pub fn encode_frame_datagrams(
    sequence: u64,
    timestamp: u64,
    host_latency_us: u32,
    payload: &[u8],
    max_datagram_size: usize,
) -> Result<Option<Vec<Bytes>>> {
    encode_frame_datagrams_with_ratio(
        sequence,
        timestamp,
        host_latency_us,
        payload,
        max_datagram_size,
        LEGACY_PARITY_RATIO,
    )
}

#[derive(Debug)]
struct IncompleteBlock {
    block_len: usize,
    data_shards: usize,
    parity_shards: usize,
    shard_size: usize,
    received_count: usize,
    shards: Vec<Option<Vec<u8>>>,
}

#[derive(Debug)]
struct IncompleteFrame {
    timestamp: u64,
    host_latency_us: u32,
    rfi_recovery: bool,
    frame_len: usize,
    block_count: usize,
    first_seen: Instant,
    last_seen: Instant,
    blocks: Vec<Option<IncompleteBlock>>,
    reconstructed_blocks: Vec<Option<Vec<u8>>>,
    completed_blocks: usize,
    recovered_shards: usize,
    total_data_shards: usize,
}

/// Outcome of feeding one incoming datagram into [`FecReassembler`].
#[derive(Debug, Eq, PartialEq)]
pub enum PushOutcome {
    /// Datagram was not a valid/applicable FEC video shard (or was a duplicate/stale shard).
    Ignored,
    /// Shard buffered; more shards are still needed to reconstruct this frame.
    Buffered,
    /// Frame was completely reassembled (possibly via RS erasure recovery in 0-RTT).
    Completed(FecFrame),
}

/// Stateful viewer-side reassembler for single- and multi-block FEC-protected video datagrams.
#[derive(Debug)]
pub struct FecReassembler {
    incomplete: BTreeMap<u64, IncompleteFrame>,
    completed: BTreeSet<u64>,
    timeout: Duration,
    stats: FecReassemblerStats,
}

impl Default for FecReassembler {
    fn default() -> Self {
        Self::new(FEC_FRAME_TIMEOUT)
    }
}

impl FecReassembler {
    pub fn new(timeout: Duration) -> Self {
        Self {
            incomplete: BTreeMap::new(),
            completed: BTreeSet::new(),
            timeout,
            stats: FecReassemblerStats::default(),
        }
    }

    pub fn stats(&self) -> FecReassemblerStats {
        self.stats
    }

    /// Marks `sequence` as already delivered/assembled (e.g. arrived via uni-stream) so
    /// any late shards for it are ignored.
    pub fn mark_completed(&mut self, sequence: u64) {
        self.incomplete.remove(&sequence);
        self.record_completed(sequence);
    }

    /// Advances the delivered watermark `previous`, discarding any stale incomplete or
    /// completed tracking state for sequences `<= previous` and counting abandoned
    /// incomplete frames as unrecoverable FEC erasures.
    pub fn advance_delivered(&mut self, previous: u64) {
        let mut abandoned = 0u64;
        self.incomplete.retain(|&seq, _| {
            if seq <= previous {
                abandoned += 1;
                false
            } else {
                true
            }
        });
        self.stats.erased_frames = self.stats.erased_frames.saturating_add(abandoned);
        self.completed.retain(|&seq| seq > previous);
    }

    fn frame_expiry(&self, frame: &IncompleteFrame) -> Instant {
        if frame.block_count <= 1 {
            frame.first_seen + self.timeout
        } else {
            let idle_deadline = frame.last_seen + self.timeout;
            let hard_deadline =
                frame.first_seen + self.timeout.saturating_mul(frame.block_count.min(4) as u32);
            idle_deadline.min(hard_deadline)
        }
    }

    /// Earliest instant at which an incomplete buffered frame will expire.
    pub fn next_expiry(&self) -> Option<Instant> {
        self.incomplete
            .values()
            .map(|frame| self.frame_expiry(frame))
            .min()
    }

    /// Expires incomplete frames older than their expiry deadline, returning how many
    /// genuinely unrecoverable frames were dropped.
    #[cfg(test)]
    pub fn expire(&mut self, now: Instant) -> usize {
        self.expire_with_first_seq(now).0
    }

    /// Expires incomplete frames older than their expiry deadline, returning `(dropped_count,
    /// lowest_expired_seq)` so the viewer can send an accurate `RFI_REQUEST`.
    pub fn expire_with_first_seq(&mut self, now: Instant) -> (usize, Option<u64>) {
        let mut dropped = 0usize;
        let mut first_seq = None::<u64>;
        let timeout = self.timeout;
        self.incomplete.retain(|&seq, frame| {
            let expiry = if frame.block_count <= 1 {
                frame.first_seen + timeout
            } else {
                let idle_deadline = frame.last_seen + timeout;
                let hard_deadline =
                    frame.first_seen + timeout.saturating_mul(frame.block_count.min(4) as u32);
                idle_deadline.min(hard_deadline)
            };
            let keep = now < expiry;
            if !keep {
                dropped += 1;
                first_seq = Some(first_seq.map_or(seq, |prev| prev.min(seq)));
            }
            keep
        });
        self.stats.erased_frames = self.stats.erased_frames.saturating_add(dropped as u64);
        (dropped, first_seq)
    }

    /// Processes a single incoming QUIC datagram.
    ///
    /// Returns `(PushOutcome, evicted_unrecoverable)` where `evicted_unrecoverable` is true
    /// if the incomplete-frame cap forced eviction of an older unfinished frame.
    pub fn push_datagram(
        &mut self,
        datagram: &[u8],
        now: Instant,
        delivered_up_to: Option<u64>,
    ) -> Result<(PushOutcome, bool)> {
        let (
            header_size,
            rfi_recovery,
            block_count,
            block_idx,
            data_shards,
            parity_shards,
            shard_idx,
        ) = match datagram.first().copied() {
            Some(FEC_VIDEO_MAGIC) if datagram.len() > FEC_HEADER_SIZE => (
                FEC_HEADER_SIZE,
                false,
                1usize,
                0usize,
                usize::from(datagram[25]),
                usize::from(datagram[26]),
                usize::from(datagram[27]),
            ),
            Some(FEC_VIDEO_MAGIC_RFI) if datagram.len() > FEC_HEADER_SIZE => (
                FEC_HEADER_SIZE,
                true,
                1usize,
                0usize,
                usize::from(datagram[25]),
                usize::from(datagram[26]),
                usize::from(datagram[27]),
            ),
            Some(FEC_VIDEO_MAGIC_V2) if datagram.len() > FEC_V2_HEADER_SIZE => (
                FEC_V2_HEADER_SIZE,
                false,
                usize::from(datagram[25]),
                usize::from(datagram[26]),
                usize::from(datagram[27]),
                usize::from(datagram[28]),
                usize::from(datagram[29]),
            ),
            Some(FEC_VIDEO_MAGIC_V2_RFI) if datagram.len() > FEC_V2_HEADER_SIZE => (
                FEC_V2_HEADER_SIZE,
                true,
                usize::from(datagram[25]),
                usize::from(datagram[26]),
                usize::from(datagram[27]),
                usize::from(datagram[28]),
                usize::from(datagram[29]),
            ),
            _ => return Ok((PushOutcome::Ignored, false)),
        };

        let sequence = u64::from_be_bytes(datagram[1..9].try_into()?);
        if delivered_up_to.is_some_and(|prev| sequence <= prev)
            || self.completed.contains(&sequence)
        {
            return Ok((PushOutcome::Ignored, false));
        }

        let timestamp = u64::from_be_bytes(datagram[9..17].try_into()?);
        let host_latency_us = u32::from_be_bytes(datagram[17..21].try_into()?);
        let frame_len = u32::from_be_bytes(datagram[21..25].try_into()?) as usize;

        let valid_block_header = if header_size == FEC_HEADER_SIZE {
            block_count == 1 && block_idx == 0
        } else {
            (2..=MAX_FEC_BLOCKS).contains(&block_count) && block_idx < block_count
        };

        if !valid_block_header
            || frame_len == 0
            || frame_len > MAX_ACCESS_UNIT
            || !(1..=MAX_DATA_SHARDS).contains(&data_shards)
            || parity_shards == 0
            || data_shards + parity_shards > MAX_TOTAL_SHARDS
            || shard_idx >= data_shards + parity_shards
        {
            return Ok((PushOutcome::Ignored, false));
        }

        let (block_start, block_end) = block_byte_range(frame_len, block_count, block_idx);
        let block_len = block_end - block_start;
        if block_len == 0 {
            return Ok((PushOutcome::Ignored, false));
        }
        let shard_size = block_len.div_ceil(data_shards);
        let payload = &datagram[header_size..];
        if payload.len() != shard_size {
            return Ok((PushOutcome::Ignored, false));
        }

        let mut evicted_unrecoverable = false;
        if !self.incomplete.contains_key(&sequence) {
            if self.incomplete.len() >= MAX_INCOMPLETE_FRAMES
                && let Some((&oldest_seq, _)) = self.incomplete.first_key_value()
            {
                if sequence < oldest_seq {
                    return Ok((PushOutcome::Ignored, false));
                }
                self.incomplete.pop_first();
                evicted_unrecoverable = true;
                self.stats.erased_frames = self.stats.erased_frames.saturating_add(1);
            }
            self.incomplete.insert(
                sequence,
                IncompleteFrame {
                    timestamp,
                    host_latency_us,
                    rfi_recovery,
                    frame_len,
                    block_count,
                    first_seen: now,
                    last_seen: now,
                    blocks: (0..block_count).map(|_| None).collect(),
                    reconstructed_blocks: (0..block_count).map(|_| None).collect(),
                    completed_blocks: 0,
                    recovered_shards: 0,
                    total_data_shards: 0,
                },
            );
        }

        let entry = self
            .incomplete
            .get_mut(&sequence)
            .expect("incomplete frame inserted");
        if entry.timestamp != timestamp
            || entry.host_latency_us != host_latency_us
            || entry.rfi_recovery != rfi_recovery
            || entry.frame_len != frame_len
            || entry.block_count != block_count
        {
            return Ok((PushOutcome::Ignored, evicted_unrecoverable));
        }

        if entry.reconstructed_blocks[block_idx].is_some() {
            return Ok((PushOutcome::Ignored, evicted_unrecoverable));
        }

        let block = entry.blocks[block_idx].get_or_insert_with(|| IncompleteBlock {
            block_len,
            data_shards,
            parity_shards,
            shard_size,
            received_count: 0,
            shards: vec![None; data_shards + parity_shards],
        });
        if block.data_shards != data_shards
            || block.parity_shards != parity_shards
            || block.shard_size != shard_size
        {
            return Ok((PushOutcome::Ignored, evicted_unrecoverable));
        }

        if block.shards[shard_idx].is_some() {
            return Ok((PushOutcome::Ignored, evicted_unrecoverable));
        }

        if now > entry.last_seen {
            entry.last_seen = now;
        }
        block.shards[shard_idx] = Some(payload.to_vec());
        block.received_count += 1;

        if block.received_count < block.data_shards {
            return Ok((PushOutcome::Buffered, evicted_unrecoverable));
        }

        // This block has >= k shards: reconstruct it in 0-RTT!
        let mut completed_block = entry.blocks[block_idx]
            .take()
            .expect("incomplete block present");
        let missing_data = (0..completed_block.data_shards)
            .filter(|&i| completed_block.shards[i].is_none())
            .count();
        if let Err(err) = reconstruct_data_shards(
            completed_block.data_shards,
            completed_block.parity_shards,
            completed_block.shard_size,
            &mut completed_block.shards,
        ) {
            bail!("Failed to RS-decode frame {sequence} block {block_idx}: {err}");
        }

        let mut block_out = Vec::with_capacity(completed_block.block_len);
        for slot in completed_block
            .shards
            .into_iter()
            .take(completed_block.data_shards)
        {
            let shard = slot.expect("all data shards present after RS decode");
            let remaining = completed_block.block_len - block_out.len();
            let take = remaining.min(shard.len());
            block_out.extend_from_slice(&shard[..take]);
        }

        entry.recovered_shards = entry.recovered_shards.saturating_add(missing_data);
        entry.total_data_shards = entry
            .total_data_shards
            .saturating_add(completed_block.data_shards);
        entry.reconstructed_blocks[block_idx] = Some(block_out);
        entry.completed_blocks += 1;

        if entry.completed_blocks < entry.block_count {
            return Ok((PushOutcome::Buffered, evicted_unrecoverable));
        }

        let frame = self
            .incomplete
            .remove(&sequence)
            .expect("incomplete frame present");
        let out = if frame.block_count == 1 {
            frame
                .reconstructed_blocks
                .into_iter()
                .next()
                .flatten()
                .expect("single reconstructed block present")
        } else {
            let mut assembled = Vec::with_capacity(frame.frame_len);
            for block_bytes in frame.reconstructed_blocks {
                assembled.extend_from_slice(&block_bytes.expect("all blocks reconstructed"));
            }
            assembled
        };

        self.stats.completed_frames = self.stats.completed_frames.saturating_add(1);
        self.stats.completed_data_shards = self
            .stats
            .completed_data_shards
            .saturating_add(frame.total_data_shards as u64);
        if frame.recovered_shards > 0 {
            self.stats.recovered_frames = self.stats.recovered_frames.saturating_add(1);
            self.stats.recovered_shards = self
                .stats
                .recovered_shards
                .saturating_add(frame.recovered_shards as u64);
        }

        self.record_completed(sequence);
        Ok((
            PushOutcome::Completed(FecFrame {
                sequence,
                timestamp: frame.timestamp,
                host_latency_us: frame.host_latency_us,
                rfi_recovery: frame.rfi_recovery,
                bytes: out,
            }),
            evicted_unrecoverable,
        ))
    }

    fn record_completed(&mut self, sequence: u64) {
        self.completed.insert(sequence);
        while self.completed.len() > MAX_COMPLETED_SEQUENCES {
            self.completed.pop_first();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_payload(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| {
                let x = (i as u32)
                    .wrapping_mul(2654435761)
                    .wrapping_add(u32::from(seed) * 97);
                (x >> 16) as u8
            })
            .collect()
    }

    #[test]
    fn gf256_field_axioms_and_cauchy_invertibility() {
        // Verify multiplicative inverse for all non-zero elements in GF(2^8).
        for a in 1..=255u8 {
            let inv = gf_inv(a);
            assert_eq!(gf_mul(a, inv), 1, "inverse failed for {a}");
            assert_eq!(mul_table()[usize::from(a)][usize::from(inv)], 1);
        }
        // Verify Cauchy submatrix invertibility at maximum parameters (k=180, m=36).
        let k = MAX_DATA_SHARDS;
        let m = parity_shard_count(k);
        assert_eq!(m, 36);
        let mut mat = vec![vec![0u8; m]; m];
        for i in 0..m {
            for j in 0..m {
                mat[i][j] = cauchy_coeff(k, i, j * 5);
            }
        }
        let inv = invert_matrix(mat.clone()).unwrap();
        for i in 0..m {
            for j in 0..m {
                let mut acc = 0u8;
                for t in 0..m {
                    acc ^= gf_mul(mat[i][t], inv[t][j]);
                }
                assert_eq!(acc, u8::from(i == j));
            }
        }
    }

    #[test]
    fn fec_round_trip_zero_loss_small_and_large_frames() {
        let mtu = 1200;
        for &size in &[1usize, 6, 19, 1172, 1173, 15_000, 120_000, 190_000] {
            let payload = synthetic_payload(size, (size & 0xff) as u8);
            let packets = encode_frame_datagrams(42, 90_000, 1234, &payload, mtu)
                .unwrap()
                .expect("frame should fit in FEC datagrams");
            let k = packets[0][25] as usize;
            let m = packets[0][26] as usize;
            assert_eq!(packets.len(), k + m);
            assert!(m >= 1);
            if k == 1 {
                assert_eq!(m, 1, "1-shard frames must not incur 200% parity overhead");
            }
            for pkt in &packets {
                assert!(pkt.len() <= mtu);
                assert_eq!(pkt[0], FEC_VIDEO_MAGIC);
            }

            let mut reassembler = FecReassembler::default();
            let now = Instant::now();
            let mut completed = None;
            for pkt in &packets {
                let (outcome, evicted) = reassembler.push_datagram(pkt, now, None).unwrap();
                assert!(!evicted);
                if let PushOutcome::Completed(frame) = outcome {
                    assert!(completed.is_none(), "frame must complete only once");
                    completed = Some(frame);
                }
            }
            let frame = completed.expect("frame should complete");
            assert_eq!(frame.sequence, 42);
            assert_eq!(frame.timestamp, 90_000);
            assert_eq!(frame.host_latency_us, 1234);
            assert_eq!(frame.bytes, payload);
            // Trailing parity shards must not leave any phantom incomplete buckets.
            assert!(reassembler.next_expiry().is_none());
        }
    }

    #[test]
    fn fec_recovers_single_and_max_m_losses_and_out_of_order_delivery() {
        let mtu = 1200;
        let payload = synthetic_payload(45_123, 7);
        let packets = encode_frame_datagrams(10, 123_456, 777, &payload, mtu)
            .unwrap()
            .unwrap();
        let k = packets[0][25] as usize;
        let m = packets[0][26] as usize;
        assert!(k >= 35 && m >= 7);

        // 1. Single data shard loss (shard 0 missing).
        {
            let mut reassembler = FecReassembler::default();
            let now = Instant::now();
            let mut completed = None;
            for (idx, pkt) in packets.iter().enumerate() {
                if idx == 0 {
                    continue;
                }
                if let (PushOutcome::Completed(frame), _) =
                    reassembler.push_datagram(pkt, now, None).unwrap()
                {
                    completed = Some(frame);
                }
            }
            assert_eq!(completed.unwrap().bytes, payload);
        }

        // 2. Maximum m data shards lost (first m data shards missing, only remaining k arrive),
        //    delivered in reverse/out-of-order!
        {
            let mut reassembler = FecReassembler::default();
            let now = Instant::now();
            let mut remaining: Vec<&Bytes> = packets[m..].iter().collect();
            remaining.reverse();
            assert_eq!(remaining.len(), k);
            let mut completed = None;
            for pkt in remaining {
                if let (PushOutcome::Completed(frame), _) =
                    reassembler.push_datagram(pkt, now, None).unwrap()
                {
                    completed = Some(frame);
                }
            }
            let frame = completed.expect("must recover with exactly k shards after m losses");
            assert_eq!(frame.bytes, payload);
        }

        // 3. Mixed data + parity losses totaling m, out-of-order.
        {
            let mut reassembler = FecReassembler::default();
            let now = Instant::now();
            let drop_indices: BTreeSet<usize> = (0..m)
                .map(|i| if i % 2 == 0 { i * 3 } else { k + (i / 2) })
                .collect();
            assert_eq!(drop_indices.len(), m);
            let mut kept: Vec<&Bytes> = packets
                .iter()
                .enumerate()
                .filter(|(i, _)| !drop_indices.contains(i))
                .map(|(_, p)| p)
                .collect();
            // Interleave front/back for deterministic out-of-order arrival.
            kept.sort_by_key(|p| (p[27].wrapping_mul(17)) % 251);
            let mut completed = None;
            for pkt in kept {
                if let (PushOutcome::Completed(frame), _) =
                    reassembler.push_datagram(pkt, now, None).unwrap()
                {
                    completed = Some(frame);
                }
            }
            assert_eq!(completed.unwrap().bytes, payload);
        }

        // 4. Tiny 1-shard frame uses 1 parity shard (avoiding 200% overhead) and still
        //    recovers loss of its only data shard in 0-RTT!
        {
            let tiny = b"tiny1".to_vec();
            let tiny_pkts = encode_frame_datagrams(99, 1, 2, &tiny, mtu)
                .unwrap()
                .unwrap();
            assert_eq!(tiny_pkts[0][25], 1);
            assert_eq!(tiny_pkts[0][26], 1);
            let mut reassembler = FecReassembler::default();
            // Drop data shard 0; recover from parity shard 1 alone!
            let (outcome, _) = reassembler
                .push_datagram(&tiny_pkts[1], Instant::now(), None)
                .unwrap();
            assert_eq!(
                outcome,
                PushOutcome::Completed(FecFrame {
                    sequence: 99,
                    timestamp: 1,
                    host_latency_us: 2,
                    rfi_recovery: false,
                    bytes: tiny,
                })
            );
            assert_eq!(reassembler.stats().recovered_frames, 1);
            assert_eq!(reassembler.stats().recovered_shards, 1);
        }
    }

    #[test]
    fn fec_expires_unrecoverable_frame_and_rejects_oversized_for_fallback() {
        let mtu = 1200;
        // Truly oversized 900 KiB frame exceeds MAX_FEC_BLOCKS and returns Ok(None) for uni-stream fallback.
        assert!(can_encode_frame(300 * 1024, mtu));
        assert!(!can_encode_frame(900 * 1024, mtu));
        let raw_a = [1u8, 2, 3, 4];
        let raw_b = [5u8, 6, 7, 8];
        let parity_ab = encode_parity_shards(&[&raw_a, &raw_b], 1).unwrap();
        let mut raw_slots = vec![None, Some(raw_b.to_vec()), Some(parity_ab[0].clone())];
        reconstruct_data_shards(2, 1, 4, &mut raw_slots).unwrap();
        assert_eq!(raw_slots[0].as_deref(), Some(raw_a.as_slice()));

        let large_idr = synthetic_payload(300 * 1024, 3);
        let encoder = FecFrameEncoder::new(1, 0, 0, &large_idr, mtu, DEFAULT_PARITY_RATIO)
            .unwrap()
            .expect("300 KiB keyframe should encode via multi-block FEC");
        assert!(encoder.block_count() >= 2);

        let oversized = synthetic_payload(900 * 1024, 4);
        assert!(
            encode_frame_datagrams(1, 0, 0, &oversized, mtu)
                .unwrap()
                .is_none()
        );

        // Unrecoverable frame (m + 1 shards lost) stays incomplete and expires after timeout.
        let payload = synthetic_payload(12_000, 9);
        let packets = encode_frame_datagrams(5, 500, 10, &payload, mtu)
            .unwrap()
            .unwrap();
        let k = packets[0][25] as usize;
        let mut reassembler = FecReassembler::new(Duration::from_millis(50));
        let t0 = Instant::now();
        for pkt in packets.iter().take(k - 1) {
            let (outcome, _) = reassembler.push_datagram(pkt, t0, None).unwrap();
            assert_eq!(outcome, PushOutcome::Buffered);
        }
        assert_eq!(reassembler.expire(t0 + Duration::from_millis(30)), 0);
        assert_eq!(reassembler.expire(t0 + Duration::from_millis(60)), 1);
        assert_eq!(reassembler.stats().erased_frames, 1);
        assert!(reassembler.next_expiry().is_none());

        // Advancing past an incomplete frame at reorder timeout also records an erasure.
        let mut advance_reassembler = FecReassembler::new(Duration::from_millis(50));
        let (outcome, _) = advance_reassembler
            .push_datagram(&packets[0], t0, None)
            .unwrap();
        assert_eq!(outcome, PushOutcome::Buffered);
        advance_reassembler.advance_delivered(5);
        assert_eq!(advance_reassembler.stats().erased_frames, 1);
    }

    #[test]
    fn fec_streaming_encoder_emits_systematic_data_before_parity() {
        let mtu = 1200;
        let payload = synthetic_payload(50_000, 13);
        let encoder = FecFrameEncoder::new(7, 90_000, 500, &payload, mtu, 0.25)
            .unwrap()
            .unwrap();
        assert_eq!(encoder.block_count(), 1);
        let data: Vec<Bytes> = encoder.data_shards().collect();
        let parity: Vec<Bytes> = encoder.parity_shards().collect();
        let k = data.len();
        let m = parity.len();
        assert_eq!(k, encoder.total_data_shards());
        assert_eq!(m, encoder.total_parity_shards());
        for (idx, pkt) in data.iter().enumerate() {
            assert_eq!(pkt[0], FEC_VIDEO_MAGIC);
            assert_eq!(pkt[27] as usize, idx);
        }
        for (p_idx, pkt) in parity.iter().enumerate() {
            assert_eq!(pkt[0], FEC_VIDEO_MAGIC);
            assert_eq!(pkt[27] as usize, k + p_idx);
        }
        // Receiving only the systematic data shards reconstructs with zero RS recovery.
        let mut reassembler = FecReassembler::default();
        let now = Instant::now();
        let mut completed = None;
        for pkt in &data {
            if let (PushOutcome::Completed(frame), _) =
                reassembler.push_datagram(pkt, now, None).unwrap()
            {
                completed = Some(frame);
            }
        }
        assert_eq!(completed.unwrap().bytes, payload);
        assert_eq!(reassembler.stats().completed_frames, 1);
        assert_eq!(reassembler.stats().recovered_frames, 0);
    }

    #[test]
    fn fec_multiblock_round_trip_and_cross_block_erasure_recovery() {
        let mtu = 1200;
        let payload = synthetic_payload(450 * 1024, 29);
        let encoder = FecFrameEncoder::new(88, 180_000, 1_500, &payload, mtu, 0.25)
            .unwrap()
            .expect("450 KiB keyframe fits in multi-block FEC");
        let blocks = encoder.block_count();
        assert!(blocks >= 3 && blocks <= MAX_FEC_BLOCKS);

        let all_packets: Vec<Bytes> = encoder
            .data_shards()
            .chain(encoder.parity_shards())
            .collect();
        for pkt in &all_packets {
            assert_eq!(pkt[0], FEC_VIDEO_MAGIC_V2);
            assert!(pkt.len() <= mtu);
            assert_eq!(pkt[25] as usize, blocks);
        }

        // Drop up to m data shards in EVERY block and deliver out of order.
        let mut kept = Vec::new();
        for pkt in &all_packets {
            let m = pkt[28] as usize;
            let idx = pkt[29] as usize;
            if idx < m {
                continue;
            }
            kept.push(pkt.clone());
        }
        kept.reverse();

        let mut reassembler = FecReassembler::default();
        let now = Instant::now();
        let mut completed = None;
        for pkt in &kept {
            let (outcome, evicted) = reassembler.push_datagram(pkt, now, None).unwrap();
            assert!(!evicted);
            if let PushOutcome::Completed(frame) = outcome {
                assert!(completed.is_none());
                completed = Some(frame);
            }
        }
        let frame =
            completed.expect("multi-block frame must reconstruct after max losses per block");
        assert_eq!(frame.sequence, 88);
        assert_eq!(frame.timestamp, 180_000);
        assert_eq!(frame.host_latency_us, 1_500);
        assert_eq!(frame.bytes, payload);
        assert_eq!(reassembler.stats().completed_frames, 1);
        assert_eq!(reassembler.stats().recovered_frames, 1);
        assert!(reassembler.stats().recovered_shards >= blocks as u64);
        assert!(reassembler.next_expiry().is_none());
    }

    #[test]
    fn adaptive_fec_controller_ramps_on_loss_and_decays_when_clean() {
        let t0 = Instant::now();
        let mut ctrl = AdaptiveFecController::new(t0);
        assert!((ctrl.parity_ratio() - DEFAULT_PARITY_RATIO).abs() < 1e-6);

        // 1-shard frame never exceeds 1 parity shard across the entire 5%..=35% range.
        for ratio in [MIN_PARITY_RATIO, 0.10, 0.25, MAX_PARITY_RATIO] {
            assert_eq!(parity_shard_count_for_ratio(1, ratio), 1);
        }
        assert_eq!(parity_shard_count_for_ratio(20, MIN_PARITY_RATIO), 1);
        assert_eq!(parity_shard_count_for_ratio(20, MAX_PARITY_RATIO), 7);

        // Unrecoverable erasure ramps parity aggressively and clamps at 35%.
        ctrl.record_viewer_feedback(0, 1, 0, 20, t0 + Duration::from_millis(50));
        assert!(ctrl.parity_ratio() >= 0.20);
        for step in 1..=5u64 {
            ctrl.record_viewer_feedback(0, 2, 0, 20, t0 + Duration::from_millis(100 * step));
        }
        assert!((ctrl.parity_ratio() - MAX_PARITY_RATIO).abs() < 1e-6);

        // Steady 2% recovered loss with zero erasures converges parity downward toward ~9%.
        let mut converge_t = t0 + Duration::from_secs(1);
        for _ in 0..20 {
            converge_t += Duration::from_millis(600);
            ctrl.record_viewer_feedback(1, 0, 2, 100, converge_t);
        }
        assert!(
            ctrl.parity_ratio() <= 0.12,
            "expected downward convergence near 9%, got {}",
            ctrl.parity_ratio()
        );

        // Sustained clean intervals decay smoothly down to the 5% floor.
        let mut t = converge_t + Duration::from_secs(2);
        let mut sent = 100u64;
        for _ in 0..40 {
            for _ in 0..30 {
                sent += 10;
                t += Duration::from_millis(20);
                ctrl.observe_transport_sample(sent, 0, t);
            }
        }
        assert!((ctrl.parity_ratio() - MIN_PARITY_RATIO).abs() < 1e-6);

        // Recovered shards bump ratio above 2x measured loss rate.
        t += Duration::from_millis(100);
        ctrl.record_viewer_feedback(1, 0, 4, 40, t); // 10% shard loss -> target ~25%
        assert!(ctrl.parity_ratio() >= 0.24 && ctrl.parity_ratio() <= MAX_PARITY_RATIO);
    }

    #[test]
    fn gf_mul_slice_xor_matches_naive_scalar_all_coeffs_lengths_and_unaligned() {
        const LENGTHS: &[usize] = &[0, 1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 1200, 1397];
        const CANARY_BEFORE: u8 = 0xA5;
        const CANARY_AFTER: u8 = 0x5A;

        // 1. Exhaustively verify split tables match `gf_mul` for all 256x256 inputs.
        let split_tables = split_mul_tables();
        for coeff in 0..=255u8 {
            let row = &split_tables[usize::from(coeff)];
            for val in 0..=255u8 {
                let split = row.lo[usize::from(val & 0x0F)] ^ row.hi[usize::from(val >> 4)];
                assert_eq!(
                    split,
                    gf_mul(coeff, val),
                    "split table mismatch for coeff={coeff}, val={val}"
                );
            }
        }

        // 2. Exhaustive bit-for-bit equivalence across all 256 coefficients, diverse lengths,
        //    both aligned and unaligned sub-slices (`&buf[1..]`), with non-zero initial `dst`
        //    and canary guard bytes.
        let max_len = *LENGTHS.iter().max().unwrap();
        let base_src = synthetic_payload(max_len + 4, 41);
        let base_dst = synthetic_payload(max_len + 4, 83);

        for &len in LENGTHS {
            for &offset in &[0usize, 1usize] {
                let src = &base_src[offset..offset + len];
                let init_dst = &base_dst[offset..offset + len];

                for coeff in 0..=255u8 {
                    let mut expected = init_dst.to_vec();
                    for (d, &s) in expected.iter_mut().zip(src) {
                        *d ^= gf_mul(coeff, s);
                    }

                    // Surround the target sub-slice with canary bytes to verify no OOB writes.
                    let mut actual_buf = vec![CANARY_BEFORE; offset + len + 2];
                    actual_buf[offset..offset + len].copy_from_slice(init_dst);
                    actual_buf[offset + len] = CANARY_AFTER;

                    gf_mul_slice_xor(&mut actual_buf[offset..offset + len], src, coeff);

                    assert_eq!(
                        &actual_buf[offset..offset + len],
                        expected.as_slice(),
                        "gf_mul_slice_xor mismatch: coeff={coeff}, len={len}, offset={offset}"
                    );
                    if offset > 0 {
                        assert_eq!(actual_buf[offset - 1], CANARY_BEFORE);
                    }
                    assert_eq!(actual_buf[offset + len], CANARY_AFTER);
                }
            }
        }

        // 3. Directly exercise architecture-specific SIMD kernels across all lengths
        //    (including `< 16` tails) and unaligned offsets.
        for &len in LENGTHS {
            let src = &base_src[1..1 + len];
            let init_dst = &base_dst[1..1 + len];
            for coeff in [0u8, 1, 2, 7, 17, 127, 128, 255] {
                let mut expected = init_dst.to_vec();
                for (d, &s) in expected.iter_mut().zip(src) {
                    *d ^= gf_mul(coeff, s);
                }
                let row = &split_tables[usize::from(coeff)];

                #[cfg(target_arch = "aarch64")]
                if std::arch::is_aarch64_feature_detected!("neon") {
                    let mut actual = vec![CANARY_BEFORE; len + 2];
                    actual[1..1 + len].copy_from_slice(init_dst);
                    actual[1 + len] = CANARY_AFTER;
                    // SAFETY: NEON support verified above.
                    unsafe {
                        gf_mul_slice_xor_neon(&mut actual[1..1 + len], src, &row.lo, &row.hi);
                    }
                    assert_eq!(&actual[1..1 + len], expected.as_slice());
                    assert_eq!(actual[0], CANARY_BEFORE);
                    assert_eq!(actual[1 + len], CANARY_AFTER);
                }

                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut actual = vec![CANARY_BEFORE; len + 2];
                    actual[1..1 + len].copy_from_slice(init_dst);
                    actual[1 + len] = CANARY_AFTER;
                    // SAFETY: AVX2 support verified above.
                    unsafe {
                        gf_mul_slice_xor_avx2(&mut actual[1..1 + len], src, &row.lo, &row.hi);
                    }
                    assert_eq!(&actual[1..1 + len], expected.as_slice());
                    assert_eq!(actual[0], CANARY_BEFORE);
                    assert_eq!(actual[1 + len], CANARY_AFTER);
                }

                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("ssse3") {
                    let mut actual = vec![CANARY_BEFORE; len + 2];
                    actual[1..1 + len].copy_from_slice(init_dst);
                    actual[1 + len] = CANARY_AFTER;
                    // SAFETY: SSSE3 support verified above.
                    unsafe {
                        gf_mul_slice_xor_ssse3(&mut actual[1..1 + len], src, &row.lo, &row.hi);
                    }
                    assert_eq!(&actual[1..1 + len], expected.as_slice());
                    assert_eq!(actual[0], CANARY_BEFORE);
                    assert_eq!(actual[1 + len], CANARY_AFTER);
                }
            }
        }
    }

    #[test]
    fn fec_preserves_rfi_recovery_flag_across_single_and_multiblock_erasure_recovery() {
        let mtu = 1200;
        for (seq, size) in [(7u64, 24_000usize), (8u64, 260_000usize)] {
            let payload = synthetic_payload(size, seq as u8);
            let encoder = FecFrameEncoder::new(seq, 123_456, 789, &payload, mtu, 0.20)
                .unwrap()
                .expect("fits in FEC")
                .with_rfi_recovery(true);
            let pkts: Vec<Bytes> = encoder
                .data_shards()
                .chain(encoder.parity_shards())
                .collect();
            let expected_magic = if encoder.block_count() == 1 {
                FEC_VIDEO_MAGIC_RFI
            } else {
                FEC_VIDEO_MAGIC_V2_RFI
            };
            assert!(pkts.iter().all(|p| p[0] == expected_magic));

            let mut reassembler = FecReassembler::default();
            let now = Instant::now();
            let mut recovered = None;
            // Drop the first data shard so Reed-Solomon erasure recovery is exercised.
            for pkt in pkts.into_iter().skip(1) {
                let (outcome, evicted) = reassembler.push_datagram(&pkt, now, None).unwrap();
                assert!(!evicted);
                if let PushOutcome::Completed(frame) = outcome {
                    recovered = Some(frame);
                }
            }
            let frame = recovered.expect("RFI frame should reconstruct");
            assert_eq!(frame.sequence, seq);
            assert_eq!(frame.timestamp, 123_456);
            assert_eq!(frame.host_latency_us, 789);
            assert!(frame.rfi_recovery);
            assert_eq!(frame.bytes, payload);
        }
    }
}
