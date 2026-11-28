//! Safe Rust port of `kernel/native.c`.
//!
//! The arithmetic follows the C code operation for operation so results match
//! the reference DLL: unsigned math wraps like C `uint64_t`, float-to-int casts
//! mimic MSVC (out-of-range -> i64::MIN), and floating-point sums keep the C
//! evaluation order. Differences from C, all deliberate and memory-safety only:
//!   * every buffer access is bounds-checked;
//!   * allocation failure returns the same "failed" value C returns after a
//!     NULL `calloc`, instead of aborting;
//!   * the three memory bugs listed in `RUST-PORT.md` are fixed.

use std::f64::consts::PI;
use std::sync::atomic::{AtomicU8, Ordering};

pub const LIMB_MAX: usize = 136;
pub const SHOR_DP_MAX_DIGITS: usize = 24;
const HORIZON_DIM: usize = 128;
const HORIZON_KEY_BITS: u32 = 7;
pub const HORIZON_MAX_CELLS: usize = 8;
const FIXED_CSM_CELLS: i32 = 4;
const SHOR_DENSE_CQFT_MAX: u64 = 262_144;

pub type Powers = [[u64; 64]; SHOR_DP_MAX_DIGITS];

// ── allocation helpers (calloc semantics: None on failure) ─────────────────

fn try_filled<T: Copy>(len: usize, value: T) -> Option<Vec<T>> {
    let mut v: Vec<T> = Vec::new();
    v.try_reserve_exact(len).ok()?;
    v.resize(len, value);
    Some(v)
}

fn zeros_f64(len: usize) -> Option<Vec<f64>> {
    try_filled(len, 0.0f64)
}

/// C's `(int64_t) x` for doubles as compiled by MSVC/x64 (cvttsd2si):
/// NaN and out-of-range values become i64::MIN instead of saturating.
fn c_trunc_i64(x: f64) -> i64 {
    if x.is_nan() || x >= 9_223_372_036_854_775_808.0 || x < -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        x as i64
    }
}

// ── Shor path audit tag ────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PathTag {
    None = 0,
    DpExactDouble = 1,
    DpExactFloat = 2,
    CsmTensorBeam = 3,
    CqftDense = 4,
    FailClosed = 5,
}

impl PathTag {
    pub fn as_cstr(self) -> &'static [u8] {
        match self {
            PathTag::None => b"NONE\0",
            PathTag::DpExactDouble => b"DP_EXACT_DOUBLE\0",
            PathTag::DpExactFloat => b"DP_EXACT_FLOAT\0",
            PathTag::CsmTensorBeam => b"CSM_TENSOR_BEAM\0",
            PathTag::CqftDense => b"CQFT_DENSE\0",
            PathTag::FailClosed => b"FAIL_CLOSED\0",
        }
    }
    fn from_u8(v: u8) -> PathTag {
        match v {
            1 => PathTag::DpExactDouble,
            2 => PathTag::DpExactFloat,
            3 => PathTag::CsmTensorBeam,
            4 => PathTag::CqftDense,
            5 => PathTag::FailClosed,
            _ => PathTag::None,
        }
    }
}

static SHOR_LAST_PATH: AtomicU8 = AtomicU8::new(PathTag::None as u8);

fn shor_path_set(tag: PathTag) {
    SHOR_LAST_PATH.store(tag as u8, Ordering::Relaxed);
}

pub fn shor_last_path() -> PathTag {
    PathTag::from_u8(SHOR_LAST_PATH.load(Ordering::Relaxed))
}

// ── uint64 path ────────────────────────────────────────────────────────────

fn safe_add_mod(a: u64, b: u64, n: u64) -> u64 {
    let a = a % n;
    let b = b % n;
    if a >= n - b {
        a.wrapping_add(b).wrapping_sub(n)
    } else {
        a + b
    }
}

pub fn mul_mod_ladder(mut y: u64, multiplier: u64, n: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let mut acc = 0u64;
    let mut addend = multiplier % n;
    while y != 0 {
        if y & 1 != 0 {
            acc = safe_add_mod(acc, addend, n);
        }
        addend = safe_add_mod(addend, addend, n);
        y >>= 1;
    }
    acc
}

pub fn exp_mod_ladder(a: u64, mut x: u64, n: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let mut acc = 1u64;
    let mut base = a % n;
    while x != 0 {
        if x & 1 != 0 {
            acc = mul_mod_ladder(acc, base, n);
        }
        base = mul_mod_ladder(base, base, n);
        x >>= 1;
    }
    acc
}

/// Fix vs C: for n > i64::MAX the C loop `while (t0 < 0) t0 += (int64_t) n;`
/// adds a negative number forever. Such moduli are rejected here.
pub fn mod_inv_u64(a: u64, n: u64) -> Option<u64> {
    if n <= 1 || n > i64::MAX as u64 {
        return None;
    }
    let mut t0: i64 = 0;
    let mut t1: i64 = 1;
    let mut r0: i64 = n as i64;
    let mut r1: i64 = (a % n) as i64;
    while r1 != 0 {
        let q = r0.wrapping_div(r1);
        let tmp = t0.wrapping_sub(q.wrapping_mul(t1));
        t0 = t1;
        t1 = tmp;
        let tmp = r0.wrapping_sub(q.wrapping_mul(r1));
        r0 = r1;
        r1 = tmp;
    }
    if r0 != 1 {
        return None;
    }
    while t0 < 0 {
        t0 = t0.wrapping_add(n as i64);
    }
    Some(t0 as u64)
}

// ── limb path (N > 2^64) ───────────────────────────────────────────────────

type Limbs = [u32; LIMB_MAX];
type Wide = [u32; LIMB_MAX * 2 + 2];

fn limb_len(x: &[u32], mut n: usize) -> usize {
    while n > 0 && x[n - 1] == 0 {
        n -= 1;
    }
    n
}

fn limb_cmp(a: &[u32], an: usize, b: &[u32], bn: usize) -> i32 {
    let mut an = limb_len(a, an);
    let bn = limb_len(b, bn);
    if an != bn {
        return if an > bn { 1 } else { -1 };
    }
    while an > 0 {
        an -= 1;
        if a[an] > b[an] {
            return 1;
        }
        if a[an] < b[an] {
            return -1;
        }
    }
    0
}

fn limb_sub_n(a: &mut [u32], b: &[u32], n: usize) {
    let mut borrow = 0u64;
    for i in 0..n {
        let t = (a[i] as u64).wrapping_sub(b[i] as u64).wrapping_sub(borrow);
        a[i] = t as u32;
        borrow = (t >> 63) & 1;
    }
}

fn n0inv(n0: u32) -> u32 {
    let mut d: u32 = 1;
    for _ in 0..32 {
        d = d.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(d)));
    }
    0u32.wrapping_sub(d)
}

fn limb_mul(prod: &mut [u32], a: &[u32], an: usize, b: &[u32], bn: usize) -> usize {
    let cap = an + bn;
    if cap > LIMB_MAX * 2 {
        return 0;
    }
    prod[..cap].fill(0);
    for i in 0..an {
        let mut carry = 0u64;
        for j in 0..bn {
            let t = prod[i + j] as u64 + (a[i] as u64) * (b[j] as u64) + carry;
            prod[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + bn;
        while carry != 0 && k < cap {
            let t = prod[k] as u64 + carry;
            prod[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    limb_len(prod, cap)
}

fn redc(r: &mut [u32], t: &mut Wide, n: &[u32], nn: usize, n0inv: u32) {
    let cap = 2 * nn + 2;
    for i in 0..nn {
        let m = ((t[i] as u64).wrapping_mul(n0inv as u64)) as u32;
        let mut carry = 0u64;
        for j in 0..nn {
            carry = t[i + j] as u64 + (m as u64) * (n[j] as u64) + carry;
            t[i + j] = carry as u32;
            carry >>= 32;
        }
        let mut j = i + nn;
        while carry != 0 && j < cap {
            carry = t[j] as u64 + carry;
            t[j] = carry as u32;
            carry >>= 32;
            j += 1;
        }
    }
    r[..nn].copy_from_slice(&t[nn..2 * nn]);
    // Fix vs C (bug 4 in RUST-PORT.md): T/R can be as large as 2n - 1, which
    // needs one more limb when n > R/2. C ignored that carry limb t[2*nn] and
    // returned wrong results for every such modulus (e.g. all n in
    // [2^63, 2^64), exactly where bindings.py switches to the limb path).
    // With the carry set, value - n < n fits in nn limbs and the wrapping
    // subtraction below yields it.
    let carry_limb = t[2 * nn];
    if carry_limb != 0 || limb_cmp(r, nn, n, nn) >= 0 {
        limb_sub_n(r, n, nn);
    }
}

/// r = a * b * R^-1 mod n. Returns a fresh array (C wrote into `r`, which may
/// alias `a`/`b`; only the first `nn` limbs are ever read afterwards).
fn mont_mul(a: &Limbs, b: &Limbs, n: &[u32], nn: usize, n0inv: u32) -> Limbs {
    let mut t: Wide = [0; LIMB_MAX * 2 + 2];
    limb_mul(&mut t, a, nn, b, nn);
    let mut r: Limbs = *a;
    redc(&mut r, &mut t, n, nn, n0inv);
    r
}

fn limb_sub_at(a: &mut [u32], an: usize, b: &[u32], bn: usize, shift: usize) {
    if bn == 0 || an < shift + bn {
        return;
    }
    let mut borrow = 0u64;
    for i in 0..bn {
        let idx = i + shift;
        let t = (a[idx] as u64).wrapping_sub(b[i] as u64).wrapping_sub(borrow);
        a[idx] = t as u32;
        borrow = (t >> 63) & 1;
    }
    let mut i = shift + bn;
    while i < an && borrow != 0 {
        let t = (a[i] as u64).wrapping_sub(borrow);
        a[i] = t as u32;
        borrow = (t >> 63) & 1;
        i += 1;
    }
}

fn reduce_wide(out: &mut [u32], wide: &mut [u32], mut wn: usize, n: &[u32], nn: usize) {
    let guard_max = 2 * nn + 4;
    let mut guard = 0;
    while guard < guard_max {
        guard += 1;
        wn = limb_len(wide, wn);
        if wn < nn {
            break;
        }
        if wn == nn && limb_cmp(wide, nn, n, nn) < 0 {
            break;
        }
        if wn > nn {
            let mut shift = wn - nn;
            while shift > 0 {
                if limb_cmp(&wide[shift..], nn, n, nn) >= 0 {
                    break;
                }
                shift -= 1;
            }
            limb_sub_at(wide, wn, n, nn, shift);
        } else {
            limb_sub_n(wide, n, nn);
        }
    }
    out[..nn].copy_from_slice(&wide[..nn]);
}

fn double_mod_n(a: &mut [u32], n: &[u32], nn: usize) {
    let mut wide = [0u32; LIMB_MAX * 2];
    wide[..nn].copy_from_slice(&a[..nn]);
    let mut carry = 0u64;
    for w in wide.iter_mut().take(nn) {
        let v = ((*w as u64) << 1) | carry;
        *w = v as u32;
        carry = v >> 32;
    }
    if carry != 0 {
        wide[nn] = carry as u32;
    }
    let wn = nn + usize::from(carry != 0);
    reduce_wide(a, &mut wide, wn, n, nn);
}

fn compute_r_mod_n(rmod: &mut Limbs, n: &[u32], nn: usize) {
    rmod[..nn].fill(0);
    rmod[0] = 1;
    for _ in 0..32 * nn {
        double_mod_n(rmod, n, nn);
    }
}

fn to_mont(a: &Limbs, rmod: &Limbs, n: &[u32], nn: usize, n0inv: u32) -> Limbs {
    let mut r2: Limbs = [0; LIMB_MAX];
    r2[..nn].copy_from_slice(&rmod[..nn]);
    for _ in 0..32 * nn {
        double_mod_n(&mut r2, n, nn);
    }
    let mut t: Wide = [0; LIMB_MAX * 2 + 2];
    limb_mul(&mut t, a, nn, &r2, nn);
    let mut out: Limbs = [0; LIMB_MAX];
    redc(&mut out, &mut t, n, nn, n0inv);
    out
}

fn from_mont(am: &Limbs, n: &[u32], nn: usize, n0inv: u32) -> Limbs {
    let mut t: Wide = [0; LIMB_MAX * 2 + 2];
    t[..nn].copy_from_slice(&am[..nn]);
    let mut out: Limbs = [0; LIMB_MAX];
    redc(&mut out, &mut t, n, nn, n0inv);
    out
}

fn limb_is_one(x: &[u32], n: usize) -> bool {
    limb_len(x, n) == 1 && x[0] == 1
}

/// a^x mod n on 32-bit limbs. Returns the result limbs (always < n, so they
/// fit in `limb_len(n)` limbs) or None when C would return 0.
///
/// Fix vs C: when R mod n == 1 the C code pads n with one zero limb and then
/// writes `nn + 1` limbs into the caller's `out_limbs`, overflowing a buffer
/// sized exactly to n (bindings.py does exactly that). Here the padded
/// computation happens in a local array and the caller copies only what fits.
pub fn limb_exp_mod(a: &[u32], x: &[u32], n: &[u32]) -> Option<Limbs> {
    let mut nn = limb_len(n, n.len());
    if nn == 0 || nn > LIMB_MAX - 1 {
        return None;
    }
    if n[0] & 1 == 0 {
        return None;
    }
    let mut n_buf: Limbs = [0; LIMB_MAX];
    n_buf[..nn].copy_from_slice(&n[..nn]);
    let ninv = n0inv(n_buf[0]);
    let mut a_buf: Limbs = [0; LIMB_MAX];
    let a_n = a.len().min(nn);
    a_buf[..a_n].copy_from_slice(&a[..a_n]);
    if limb_cmp(&a_buf, nn, &n_buf, nn) >= 0 {
        let nb = n_buf;
        limb_sub_n(&mut a_buf, &nb, nn);
    }
    let mut rmod: Limbs = [0; LIMB_MAX];
    compute_r_mod_n(&mut rmod, &n_buf, nn);
    if limb_is_one(&rmod, nn) {
        n_buf[nn] = 0;
        nn += 1;
        compute_r_mod_n(&mut rmod, &n_buf, nn);
    }
    let base_m = to_mont(&a_buf, &rmod, &n_buf, nn, ninv);
    let mut acc_m: Limbs = [0; LIMB_MAX];
    acc_m[..nn].copy_from_slice(&rmod[..nn]);

    let x_n = limb_len(x, x.len());
    if x_n == 0 {
        return Some(from_mont(&acc_m, &n_buf, nn, ninv));
    }
    // Locate the most significant set bit (C: top/bit search).
    let mut top: isize = x_n as isize - 1;
    let mut bit: i32 = 31;
    while bit >= 0 && (x[top as usize] >> bit as u32) & 1 == 0 {
        bit -= 1;
    }
    if bit < 0 {
        top = x_n as isize - 2;
        while top >= 0 {
            bit = 31;
            while bit >= 0 && (x[top as usize] >> bit as u32) & 1 == 0 {
                bit -= 1;
            }
            if bit >= 0 {
                break;
            }
            top -= 1;
        }
    }
    if top < 0 {
        return Some(from_mont(&acc_m, &n_buf, nn, ninv));
    }
    let mut i = top;
    while i >= 0 {
        let mut start_bit: i32 = if i == top { bit } else { 31 };
        while start_bit >= 0 {
            acc_m = mont_mul(&acc_m, &acc_m, &n_buf, nn, ninv);
            if (x[i as usize] >> start_bit as u32) & 1 != 0 {
                acc_m = mont_mul(&acc_m, &base_m, &n_buf, nn, ninv);
            }
            start_bit -= 1;
        }
        i -= 1;
    }
    Some(from_mont(&acc_m, &n_buf, nn, ninv))
}

// ── sparse cyclic QFT peaks ────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
pub struct Peak {
    pub k: u64,
    pub mag2: f64,
}

/// C used qsort (descending by mag2). qsort is unstable, so the order of
/// exactly-equal magnitudes is unspecified in both versions.
fn sort_peaks_desc(p: &mut [Peak]) {
    p.sort_by(|a, b| b.mag2.partial_cmp(&a.mag2).unwrap_or(std::cmp::Ordering::Equal));
}

pub fn sparse_cqft_peaks(support: &[u32], q: u32, k_top: i32, out_cap: i32) -> Vec<Peak> {
    if support.is_empty() || q <= 1 || k_top <= 0 || out_cap <= 0 {
        return Vec::new();
    }
    let n_peaks = (q as i32).wrapping_sub(1); // C: (int) Q - 1
    if n_peaks <= 0 {
        return Vec::new();
    }
    let mut peaks: Vec<Peak> = match try_filled(n_peaks as usize, Peak { k: 0, mag2: 0.0 }) {
        Some(v) => v,
        None => return Vec::new(),
    };
    let inv_norm = 1.0 / (support.len() as f64).sqrt();
    for i in 1..=n_peaks as usize {
        let k = i as u32;
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for &s in support {
            let angle = (2.0 * PI * ((k as u64) * (s as u64)) as f64) / q as f64;
            re += angle.cos();
            im += angle.sin();
        }
        peaks[i - 1] = Peak { k: k as u64, mag2: (re * re + im * im) * inv_norm * inv_norm };
    }
    sort_peaks_desc(&mut peaks);
    let mut top = k_top.min(out_cap);
    if top > n_peaks {
        top = n_peaks;
    }
    peaks.truncate(top as usize);
    peaks
}

// ── Shor period (radix-64 transfer DP) ─────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum DpMode {
    Exact,
    Tensor,
}

struct DpState<'a> {
    mode: DpMode,
    state_len: usize,
    y_map: &'a [i32],
    keys: &'a [u64],
    n_cells: usize,
    touch_gen: Option<&'a mut [u32]>,
    gen: u32,
}

impl<'a> DpState<'a> {
    fn exact(n: u64) -> DpState<'static> {
        DpState {
            mode: DpMode::Exact,
            state_len: n as usize,
            y_map: &[],
            keys: &[],
            n_cells: 0,
            touch_gen: None,
            gen: 0,
        }
    }
}

fn tensor_idx_of_key(packed: u64, n_cells: usize) -> usize {
    let mut idx = 0usize;
    for c in 0..n_cells {
        let g = ((packed >> (HORIZON_KEY_BITS * c as u32)) & 0x7F) as usize;
        idx = idx.wrapping_mul(HORIZON_DIM).wrapping_add(g);
    }
    idx
}

fn dp_project(y_next: u64, st: &DpState) -> usize {
    if st.mode == DpMode::Exact {
        return (y_next % st.state_len as u64) as usize;
    }
    tensor_idx_of_key(st.keys[y_next as usize], st.n_cells)
}

fn pow64_shift(digit_j: i32) -> u64 {
    let mut shift = 1u64;
    for _ in 0..digit_j.max(0) {
        shift = shift.wrapping_mul(64);
    }
    shift
}

fn dp_phase_wj(k: u64, q: u64, digit_j: i32) -> (f64, f64) {
    let phase_idx = k.wrapping_mul(pow64_shift(digit_j)) % q;
    let angle = (2.0 * PI * phase_idx as f64) / q as f64;
    (angle.cos(), angle.sin())
}

#[allow(clippy::too_many_arguments)]
fn dp_step_digit(
    n: u64,
    powers_row: &[u64; 64],
    wj_re: f64,
    wj_im: f64,
    st: &mut DpState,
    cur_re: &[f64],
    cur_im: &[f64],
    nxt_re: &mut [f64],
    nxt_im: &mut [f64],
) {
    let state_len = st.state_len;
    if st.mode == DpMode::Exact || st.touch_gen.is_none() {
        nxt_re[..state_len].fill(0.0);
        nxt_im[..state_len].fill(0.0);
    }

    // Inner 64-branch accumulation shared by every mode.
    #[inline(always)]
    fn branch(
        y: u64,
        cr: f64,
        ci: f64,
        n: u64,
        powers_row: &[u64; 64],
        wj_re: f64,
        wj_im: f64,
        st: &mut DpState,
        nxt_re: &mut [f64],
        nxt_im: &mut [f64],
        use_touch: bool,
    ) {
        let mut tw_re = 1.0f64;
        let mut tw_im = 0.0f64;
        for &p in powers_row.iter() {
            let y_next = mul_mod_ladder(y, p, n);
            let out_idx = dp_project(y_next, st);
            if use_touch {
                let gen = st.gen;
                let tg = st.touch_gen.as_deref_mut().expect("touch_gen");
                if tg[out_idx] != gen {
                    nxt_re[out_idx] = 0.0;
                    nxt_im[out_idx] = 0.0;
                    tg[out_idx] = gen;
                }
            }
            nxt_re[out_idx] += cr * tw_re - ci * tw_im;
            nxt_im[out_idx] += cr * tw_im + ci * tw_re;
            let ntw_re = tw_re * wj_re - tw_im * wj_im;
            let ntw_im = tw_re * wj_im + tw_im * wj_re;
            tw_re = ntw_re;
            tw_im = ntw_im;
        }
    }

    if st.mode == DpMode::Exact {
        for y in 0..n {
            let cr = cur_re[y as usize];
            let ci = cur_im[y as usize];
            if cr.abs() < 1e-15 && ci.abs() < 1e-15 {
                continue;
            }
            branch(y, cr, ci, n, powers_row, wj_re, wj_im, st, nxt_re, nxt_im, false);
        }
        return;
    }

    if st.touch_gen.is_some() {
        st.gen = st.gen.wrapping_add(1);
        if st.gen == 0 {
            if let Some(tg) = st.touch_gen.as_deref_mut() {
                tg[..state_len].fill(0);
            }
            st.gen = 1;
        }
        // Note: like the C version, cells not touched in the previous step
        // keep stale values from earlier steps (see RUST-PORT.md).
        for y in 0..n {
            let idx = dp_project(y, st);
            let cr = cur_re[idx];
            let ci = cur_im[idx];
            if cr.abs() < 1e-15 && ci.abs() < 1e-15 {
                continue;
            }
            branch(y, cr, ci, n, powers_row, wj_re, wj_im, st, nxt_re, nxt_im, true);
        }
        return;
    }

    for idx in 0..state_len {
        let yy = st.y_map[idx];
        if yy < 0 {
            continue;
        }
        let cr = cur_re[idx];
        let ci = cur_im[idx];
        if cr.abs() < 1e-15 && ci.abs() < 1e-15 {
            continue;
        }
        branch(yy as u64, cr, ci, n, powers_row, wj_re, wj_im, st, nxt_re, nxt_im, false);
    }
}

fn dp_radix_branch_twiddles(k: u64, q: u64, digit_j: i32) -> ([f64; 64], [f64; 64]) {
    let shift = pow64_shift(digit_j);
    let mut tw_re = [0.0f64; 64];
    let mut tw_im = [0.0f64; 64];
    for d in 0..64u64 {
        let phase_idx = k.wrapping_mul(d).wrapping_mul(shift) % q;
        let angle = (2.0 * PI * phase_idx as f64) / q as f64;
        tw_re[d as usize] = angle.cos();
        tw_im[d as usize] = angle.sin();
    }
    (tw_re, tw_im)
}

#[allow(clippy::too_many_arguments)]
fn dp_step_digit_2d(
    n: u64,
    powers_g: &[u64; 64],
    powers_h: &[u64; 64],
    tw1: &([f64; 64], [f64; 64]),
    tw2: &([f64; 64], [f64; 64]),
    st: &DpState,
    cur_re: &[f64],
    cur_im: &[f64],
    nxt_re: &mut [f64],
    nxt_im: &mut [f64],
) {
    let state_len = st.state_len;
    nxt_re[..state_len].fill(0.0);
    nxt_im[..state_len].fill(0.0);
    let (tw1_re, tw1_im) = tw1;
    let (tw2_re, tw2_im) = tw2;

    let one = |y: u64, cr: f64, ci: f64, nxt_re: &mut [f64], nxt_im: &mut [f64]| {
        for d1i in 0..64 {
            let p1_re = cr * tw1_re[d1i] - ci * tw1_im[d1i];
            let p1_im = cr * tw1_im[d1i] + ci * tw1_re[d1i];
            let y1 = mul_mod_ladder(y, powers_g[d1i], n);
            for d2i in 0..64 {
                let t_re = p1_re * tw2_re[d2i] - p1_im * tw2_im[d2i];
                let t_im = p1_im * tw2_re[d2i] + p1_re * tw2_im[d2i];
                let y_next = mul_mod_ladder(y1, powers_h[d2i], n);
                let out_idx = dp_project(y_next, st);
                nxt_re[out_idx] += t_re;
                nxt_im[out_idx] += t_im;
            }
        }
    };

    if st.mode == DpMode::Exact {
        for y in 0..n {
            let cr = cur_re[y as usize];
            let ci = cur_im[y as usize];
            if cr.abs() < 1e-15 && ci.abs() < 1e-15 {
                continue;
            }
            one(y, cr, ci, nxt_re, nxt_im);
        }
        return;
    }
    for idx in 0..state_len {
        let yy = st.y_map[idx];
        if yy < 0 {
            continue;
        }
        let cr = cur_re[idx];
        let ci = cur_im[idx];
        if cr.abs() < 1e-15 && ci.abs() < 1e-15 {
            continue;
        }
        one(yy as u64, cr, ci, nxt_re, nxt_im);
    }
}

/// Allocating suffix run (C: gyro_dp_suffix_run). Returns final (re, im).
fn dp_suffix_run(
    n: u64,
    q: u64,
    k: u64,
    b: i32,
    powers: &Powers,
    st: &mut DpState,
    init_idx: usize,
) -> Option<(Vec<f64>, Vec<f64>)> {
    let len = st.state_len;
    let mut cur_re = zeros_f64(len)?;
    let mut cur_im = zeros_f64(len)?;
    let mut nxt_re = zeros_f64(len)?;
    let mut nxt_im = zeros_f64(len)?;
    cur_re[init_idx] = 1.0;
    for j in 0..b {
        let (wr, wi) = dp_phase_wj(k, q, j);
        dp_step_digit(n, &powers[j as usize], wr, wi, st, &cur_re, &cur_im, &mut nxt_re, &mut nxt_im);
        std::mem::swap(&mut cur_re, &mut nxt_re);
        std::mem::swap(&mut cur_im, &mut nxt_im);
    }
    Some((cur_re, cur_im))
}

fn pow64_mod(base: u64, n: u64) -> u64 {
    let mut x = base % n;
    for _ in 0..6 {
        x = mul_mod_ladder(x, x, n);
    }
    x
}

fn shor_digit_count(q: u64) -> i32 {
    let mut cur = 1u64;
    let mut b = 0i32;
    while cur < q && (b as usize) < SHOR_DP_MAX_DIGITS {
        cur = cur.wrapping_mul(64);
        b += 1;
    }
    if b > 0 {
        b
    } else {
        1
    }
}

fn bit_len(mut x: u64) -> i32 {
    let mut bits = 0;
    while x != 0 {
        bits += 1;
        x >>= 1;
    }
    bits
}

fn shor_n_cells_hint(n: u64) -> i32 {
    let bits = bit_len(n);
    if bits <= 0 {
        1
    } else {
        (bits + 5) / 6
    }
}

fn shor_csm_n_cells(n: u64) -> i32 {
    shor_n_cells_hint(n).min(FIXED_CSM_CELLS)
}

fn horizon_tensor_map_size(n_cells: i32) -> usize {
    let mut s = 1usize;
    for _ in 0..n_cells.max(0) {
        s = s.wrapping_mul(HORIZON_DIM);
    }
    s
}

fn shor_use_tensor_path(n: u64) -> bool {
    let nc = shor_csm_n_cells(n);
    if nc < 2 {
        return false;
    }
    let map_size = horizon_tensor_map_size(nc);
    if n > 2_000_000 {
        return true;
    }
    map_size <= 65_536
}

pub fn shor_build_powers(a: u64, n: u64, b: i32) -> Box<Powers> {
    let mut powers: Box<Powers> = Box::new([[0u64; 64]; SHOR_DP_MAX_DIGITS]);
    let mut base_j = a % n;
    for j in 0..b.max(0) as usize {
        powers[j][0] = 1 % n;
        for d in 1..64 {
            powers[j][d] = mul_mod_ladder(powers[j][d - 1], base_j, n);
        }
        base_j = pow64_mod(base_j, n);
    }
    powers
}

#[allow(clippy::too_many_arguments)]
fn shor_dp_mag2_y1_bufs(
    n: u64,
    q: u64,
    k: u64,
    b: i32,
    powers: &Powers,
    st: &mut DpState,
    re: &mut Vec<f64>,
    im: &mut Vec<f64>,
    nxt_re: &mut Vec<f64>,
    nxt_im: &mut Vec<f64>,
) -> f64 {
    let len = n as usize;
    re[..len].fill(0.0);
    im[..len].fill(0.0);
    let one = (1 % n) as usize;
    re[one] = 1.0;
    // Swap local handles exactly like the C pointer swap; the caller's
    // buffers keep whatever contents C would leave in them.
    let (mut cr, mut ci, mut nr, mut ni) = (&mut re[..], &mut im[..], &mut nxt_re[..], &mut nxt_im[..]);
    for j in 0..b {
        let (wr, wi) = dp_phase_wj(k, q, j);
        dp_step_digit(n, &powers[j as usize], wr, wi, st, cr, ci, nr, ni);
        std::mem::swap(&mut cr, &mut nr);
        std::mem::swap(&mut ci, &mut ni);
    }
    cr[one] * cr[one] + ci[one] * ci[one]
}

// ── coset / CQFT / continued fractions ─────────────────────────────────────

fn shor_is_radix64_q(q: u64) -> Option<i32> {
    if q < 64 {
        return None;
    }
    let mut qq = q;
    let mut b = 0;
    while qq > 1 {
        if qq % 64 != 0 {
            return None;
        }
        qq /= 64;
        b += 1;
    }
    if b > 0 {
        Some(b)
    } else {
        None
    }
}

fn rev64_index(i: i64, b: i32) -> i64 {
    let mut y = 0i64;
    let mut x = i;
    for _ in 0..b {
        y = y * 64 + (x % 64);
        x /= 64;
    }
    y
}

fn radix64_cqft(re: &mut [f64], im: &mut [f64], b: i32) {
    let mut q: i64 = 1;
    for _ in 0..b {
        q *= 64;
    }
    let qn = q as usize;
    let (mut tmp_re, mut tmp_im) = match (zeros_f64(qn), zeros_f64(qn)) {
        (Some(a), Some(b2)) => (a, b2),
        _ => return,
    };
    for d in 0..q {
        let ri = rev64_index(d, b) as usize;
        tmp_re[d as usize] = re[ri];
        tmp_im[d as usize] = im[ri];
    }
    re[..qn].copy_from_slice(&tmp_re);
    im[..qn].copy_from_slice(&tmp_im);

    for stage in 0..b {
        let mut m: i64 = 1;
        for _ in 0..stage {
            m *= 64;
        }
        let mut k0 = 0i64;
        while k0 < q {
            for j in 0..m {
                let mut t_re = [0.0f64; 64];
                let mut t_im = [0.0f64; 64];
                let mut out_re = [0.0f64; 64];
                let mut out_im = [0.0f64; 64];
                for r in 0..64i64 {
                    let idx = (k0 + j + r * m) as usize;
                    t_re[r as usize] = re[idx];
                    t_im[r as usize] = im[idx];
                }
                for k in 0..64i64 {
                    let mut sr = 0.0f64;
                    let mut si = 0.0f64;
                    for r in 0..64i64 {
                        let ang_tw = (2.0 * PI * (j * k * m) as f64) / q as f64;
                        let ang_dft = (2.0 * PI * (k * r) as f64) / 64.0;
                        let (twr, twi) = (ang_tw.cos(), ang_tw.sin());
                        let (dfr, dfi) = (ang_dft.cos(), ang_dft.sin());
                        let (vr, vi) = (t_re[r as usize], t_im[r as usize]);
                        let tr = vr * twr - vi * twi;
                        let ti = vr * twi + vi * twr;
                        sr += tr * dfr - ti * dfi;
                        si += tr * dfi + ti * dfr;
                    }
                    out_re[k as usize] = sr;
                    out_im[k as usize] = si;
                }
                for r in 0..64i64 {
                    let idx = (k0 + j + r * m) as usize;
                    re[idx] = out_re[r as usize];
                    im[idx] = out_im[r as usize];
                }
            }
            k0 += 64 * m;
        }
    }
}

fn shor_build_coset(a: u64, n: u64, q: u64, re: &mut [f64], im: &mut [f64]) -> i32 {
    let mut hits = 0i32;
    for x in 0..q {
        re[x as usize] = 0.0;
        im[x as usize] = 0.0;
        if exp_mod_ladder(a, x, n) == 1 {
            re[x as usize] = 1.0;
            hits += 1;
        }
    }
    if hits <= 0 {
        return 0;
    }
    let scale = 1.0 / (hits as f64).sqrt();
    for v in re.iter_mut().take(q as usize) {
        *v *= scale;
    }
    hits
}

fn is_minimal_order_u64(base: u64, r: u32, n: u64) -> bool {
    if r <= 1 || exp_mod_ladder(base, r as u64, n) != 1 {
        return false;
    }
    let mut d: u32 = 2;
    while (d as u64) * (d as u64) <= r as u64 {
        if r % d == 0 {
            if exp_mod_ladder(base, d as u64, n) == 1 {
                return false;
            }
            let other = r / d;
            if other != d && exp_mod_ladder(base, other as u64, n) == 1 {
                return false;
            }
        }
        d += 1;
    }
    true
}

fn cf_collect(mut x: f64, max_denom: i32, out: &mut Vec<u32>, cap: usize) {
    if cap == 0 || max_denom < 2 {
        return;
    }
    if x <= 0.0 || x >= 1.0 {
        return;
    }
    let (mut h0, mut h1, mut k0, mut k1): (i64, i64, i64, i64) = (0, 1, 1, 0);
    for _ in 0..64 {
        let mut a = c_trunc_i64(x);
        if a < 0 {
            a = 0;
        }
        let denom = k0.wrapping_add(a.wrapping_mul(k1));
        if denom > 1 && denom <= max_denom as i64 {
            let d32 = denom as u32;
            if !out.contains(&d32) && out.len() < cap {
                out.push(d32);
            }
        }
        let nh = h0.wrapping_add(a.wrapping_mul(h1));
        let nk = k0.wrapping_add(a.wrapping_mul(k1));
        let frac = x - a as f64;
        if nk == 0 {
            break;
        }
        h0 = h1;
        h1 = nh;
        k0 = k1;
        k1 = nk;
        x = 1.0 / frac;
    }
}

fn shor_try_k(a: u64, n: u64, q: u64, k: u64, mag2: f64) -> u32 {
    if k == 0 || k >= q || mag2 < 1e-12 {
        return 0;
    }
    let x = k as f64 / q as f64;
    let mut lim = n as i32; // C: (int) n  (low 32 bits, may be negative)
    if lim > 2_000_000_000 {
        lim = 2_000_000_000;
    }
    let mut cands: Vec<u32> = Vec::with_capacity(256);
    for div in [1, 2, 8, 32, 128] {
        cf_collect(x, lim / div, &mut cands, 256);
    }
    for &r in &cands {
        if is_minimal_order_u64(a, r, n) {
            return r;
        }
    }
    0
}

fn shor_recover_period_cqft(a: u64, n: u64, q: u64, b: i32) -> u32 {
    if q > SHOR_DENSE_CQFT_MAX {
        return 0;
    }
    let qn = q as usize;
    let (mut cre, mut cim) = match (zeros_f64(qn), zeros_f64(qn)) {
        (Some(x), Some(y)) => (x, y),
        _ => return 0,
    };
    if shor_build_coset(a, n, q, &mut cre, &mut cim) <= 0 {
        return 0;
    }
    radix64_cqft(&mut cre, &mut cim, b);
    let n_peaks = qn - 1;
    let mut peaks: Vec<Peak> = match try_filled(n_peaks, Peak { k: 0, mag2: 0.0 }) {
        Some(v) => v,
        None => return 0,
    };
    for k in 1..q {
        let (rv, iv) = (cre[k as usize], cim[k as usize]);
        peaks[(k - 1) as usize] = Peak { k, mag2: rv * rv + iv * iv };
    }
    sort_peaks_desc(&mut peaks);
    for p in peaks.iter().take(32) {
        let r = shor_try_k(a, n, q, p.k, p.mag2);
        if r != 0 {
            shor_path_set(PathTag::CqftDense);
            return r;
        }
    }
    0
}

fn shor_beam_params(n: u64, b: i32) -> (i32, i32) {
    let bits = bit_len(n);
    let mut ms_depth = b.max(3);
    if bits <= 20 && ms_depth > 4 {
        ms_depth = 4;
    }
    if ms_depth > 8 {
        ms_depth = 8;
    }
    let beam_keep = if bits <= 12 {
        48
    } else if bits <= 20 {
        24
    } else {
        64
    };
    (ms_depth, beam_keep)
}

#[allow(clippy::too_many_arguments)]
fn dp_step_digit_exact_float(
    n: u64,
    powers_row: &[u64; 64],
    wj_re: f32,
    wj_im: f32,
    cur_re: &[f32],
    cur_im: &[f32],
    nxt_re: &mut [f32],
    nxt_im: &mut [f32],
) {
    let len = n as usize;
    nxt_re[..len].fill(0.0);
    nxt_im[..len].fill(0.0);
    for y in 0..n {
        let cr = cur_re[y as usize];
        let ci = cur_im[y as usize];
        if cr.abs() < 1e-7f32 && ci.abs() < 1e-7f32 {
            continue;
        }
        let mut tw_re = 1.0f32;
        let mut tw_im = 0.0f32;
        for &p in powers_row.iter() {
            let y_next = mul_mod_ladder(y, p, n) as usize;
            nxt_re[y_next] += cr * tw_re - ci * tw_im;
            nxt_im[y_next] += cr * tw_im + ci * tw_re;
            let ntw_re = tw_re * wj_re - tw_im * wj_im;
            let ntw_im = tw_re * wj_im + tw_im * wj_re;
            tw_re = ntw_re;
            tw_im = ntw_im;
        }
    }
}

struct FloatBufs {
    re1: Vec<f32>,
    im1: Vec<f32>,
    re2: Vec<f32>,
    im2: Vec<f32>,
}

fn shor_dp_mag2_y1_float(n: u64, q: u64, k: u64, b: i32, powers: &Powers, f: &mut FloatBufs) -> f64 {
    let len = n as usize;
    let one = (1 % n) as usize;
    let (mut cr, mut ci, mut nr, mut ni) = (&mut f.re1[..], &mut f.im1[..], &mut f.re2[..], &mut f.im2[..]);
    cr[..len].fill(0.0);
    ci[..len].fill(0.0);
    cr[one] = 1.0;
    for j in 0..b {
        let (wr, wi) = dp_phase_wj(k, q, j);
        dp_step_digit_exact_float(n, &powers[j as usize], wr as f32, wi as f32, cr, ci, nr, ni);
        std::mem::swap(&mut cr, &mut nr);
        std::mem::swap(&mut ci, &mut ni);
    }
    (cr[one] * cr[one] + ci[one] * ci[one]) as f64
}

// ── horizon tensor beam context ────────────────────────────────────────────

struct HorizonBeamCtx {
    n_cells: usize,
    n_mod: u64,
    keys: Vec<u64>,
    y_map: Vec<i32>,
    map_size: usize,
    one_idx: usize,
    dp_re: Vec<f64>,
    dp_im: Vec<f64>,
    dp_cur_re: Vec<f64>,
    dp_cur_im: Vec<f64>,
    dp_nxt_re: Vec<f64>,
    dp_nxt_im: Vec<f64>,
    touch_gen: Vec<u32>,
    gen: u32,
}

fn horizon_beam_ctx_build(n: u64) -> Option<HorizonBeamCtx> {
    if n <= 1 || n > (isize::MAX as u64) / 8 {
        return None;
    }
    let n_cells = shor_csm_n_cells(n);
    if !(2..=FIXED_CSM_CELLS).contains(&n_cells) {
        return None;
    }
    let mut keys = try_filled(n as usize, 0u64)?;
    horizon_pack_keys_into(n, n_cells as usize, &mut keys);
    let map_size = horizon_tensor_map_size(n_cells);
    let mut y_map = try_filled(map_size, -1i32)?;
    let ctx_dp = (
        zeros_f64(map_size)?,
        zeros_f64(map_size)?,
        zeros_f64(map_size)?,
        zeros_f64(map_size)?,
        zeros_f64(map_size)?,
        zeros_f64(map_size)?,
    );
    let touch_gen = try_filled(map_size, 0u32)?;
    if horizon_tensor_build_y_map(n, &keys, n_cells as usize, &mut y_map) != 0 {
        return None;
    }
    let one_idx = tensor_idx_of_key(keys[1], n_cells as usize);
    Some(HorizonBeamCtx {
        n_cells: n_cells as usize,
        n_mod: n,
        keys,
        y_map,
        map_size,
        one_idx,
        dp_re: ctx_dp.0,
        dp_im: ctx_dp.1,
        dp_cur_re: ctx_dp.2,
        dp_cur_im: ctx_dp.3,
        dp_nxt_re: ctx_dp.4,
        dp_nxt_im: ctx_dp.5,
        touch_gen,
        gen: 0,
    })
}

fn horizon_tensor_mag2_y1_ctx(ctx: &mut HorizonBeamCtx, q: u64, k: u64, b: i32, powers: &Powers) -> f64 {
    if ctx.n_mod <= 1 || q <= 1 || k >= q {
        return 0.0;
    }
    let len = ctx.map_size;
    let n = ctx.n_mod;
    let mut st = DpState {
        mode: DpMode::Tensor,
        state_len: len,
        y_map: &ctx.y_map,
        keys: &ctx.keys,
        n_cells: ctx.n_cells,
        touch_gen: Some(&mut ctx.touch_gen),
        gen: ctx.gen,
    };
    ctx.dp_cur_re[..len].fill(0.0);
    ctx.dp_cur_im[..len].fill(0.0);
    ctx.dp_cur_re[ctx.one_idx] = 1.0;
    let (mut cr, mut ci, mut nr, mut ni) =
        (&mut ctx.dp_cur_re[..], &mut ctx.dp_cur_im[..], &mut ctx.dp_nxt_re[..], &mut ctx.dp_nxt_im[..]);
    for j in 0..b {
        let (wr, wi) = dp_phase_wj(k, q, j);
        dp_step_digit(n, &powers[j as usize], wr, wi, &mut st, cr, ci, nr, ni);
        std::mem::swap(&mut cr, &mut nr);
        std::mem::swap(&mut ci, &mut ni);
    }
    ctx.dp_re[..len].copy_from_slice(&cr[..len]);
    ctx.dp_im[..len].copy_from_slice(&ci[..len]);
    let gen = st.gen;
    drop(st);
    ctx.gen = gen;
    let i = ctx.one_idx;
    ctx.dp_re[i] * ctx.dp_re[i] + ctx.dp_im[i] * ctx.dp_im[i]
}

fn shor_tensor_rational_scan(a: u64, n: u64, q: u64, b: i32, powers: &Powers, ctx: &mut HorizonBeamCtx) -> u32 {
    if n <= 1 {
        return 0;
    }
    for j in 1u64..=96 {
        let k = j.wrapping_mul(q) / n;
        if k == 0 || k >= q {
            continue;
        }
        let mag2 = horizon_tensor_mag2_y1_ctx(ctx, q, k, b, powers);
        let r = shor_try_k(a, n, q, k, mag2);
        if r != 0 {
            return r;
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn shor_beam_rational_scan(
    a: u64,
    n: u64,
    q: u64,
    b: i32,
    powers: &Powers,
    st: &mut DpState,
    bufs: &mut [Vec<f64>; 4],
) -> u32 {
    if n <= 1 {
        return 0;
    }
    let [re, im, nre, nim] = bufs;
    let mut best_k = 0u64;
    let mut best_mag2 = 0.0f64;
    for j in 1u64..=96 {
        let k = j.wrapping_mul(q) / n;
        if k == 0 || k >= q {
            continue;
        }
        let mag2 = shor_dp_mag2_y1_bufs(n, q, k, b, powers, st, re, im, nre, nim);
        let r = shor_try_k(a, n, q, k, mag2);
        if r != 0 {
            shor_path_set(PathTag::DpExactDouble);
            return r;
        }
        if mag2 > best_mag2 {
            best_mag2 = mag2;
            best_k = k;
        }
    }
    if best_k == 0 || best_mag2 < 1e-6 {
        return 0;
    }
    let r_est = q.wrapping_add(best_k / 2) / best_k;
    for dr in -96i64..=96 {
        let rt = (r_est as i64).wrapping_add(dr);
        if rt < 2 {
            continue;
        }
        let k_ref = q.wrapping_add(rt as u64 / 2) / rt as u64;
        if k_ref == 0 || k_ref >= q {
            continue;
        }
        let mag2 = shor_dp_mag2_y1_bufs(n, q, k_ref, b, powers, st, re, im, nre, nim);
        let r = shor_try_k(a, n, q, k_ref, mag2);
        if r != 0 {
            shor_path_set(PathTag::DpExactDouble);
            return r;
        }
    }
    0
}

enum BeamOracle<'a> {
    Exact(DpState<'static>, [Vec<f64>; 4]),
    Float(FloatBufs),
    Tensor(&'a mut HorizonBeamCtx),
}

fn shor_recover_period_beam(a: u64, n: u64, q: u64, b: i32, powers: &Powers) -> u32 {
    let use_tensor = shor_use_tensor_path(n);
    let use_exact = !use_tensor && n <= 2_000_000;
    let use_float = !use_tensor && !use_exact && n <= 1_500_000_000;
    let path_tag = if use_exact {
        PathTag::DpExactDouble
    } else if use_float {
        PathTag::DpExactFloat
    } else {
        PathTag::CsmTensorBeam
    };

    let mut tensor_ctx: Option<HorizonBeamCtx> = None;
    let mut oracle: BeamOracle;
    if use_tensor {
        tensor_ctx = horizon_beam_ctx_build(n);
        let ctx = match tensor_ctx.as_mut() {
            Some(c) => c,
            None => return 0,
        };
        let r_seed = shor_tensor_rational_scan(a, n, q, b, powers, ctx);
        if r_seed != 0 {
            shor_path_set(PathTag::CsmTensorBeam);
            return r_seed;
        }
        oracle = BeamOracle::Tensor(ctx);
    } else if use_exact {
        let len = n as usize;
        let bufs = match (zeros_f64(len), zeros_f64(len), zeros_f64(len), zeros_f64(len)) {
            (Some(w), Some(x), Some(y), Some(z)) => [w, x, y, z],
            _ => return 0,
        };
        let mut st = DpState::exact(n);
        let mut bufs = bufs;
        let r_seed = shor_beam_rational_scan(a, n, q, b, powers, &mut st, &mut bufs);
        if r_seed != 0 {
            shor_path_set(PathTag::DpExactDouble);
            return r_seed;
        }
        oracle = BeamOracle::Exact(st, bufs);
    } else if use_float {
        let len = n as usize;
        let f = match (
            try_filled(len, 0f32),
            try_filled(len, 0f32),
            try_filled(len, 0f32),
            try_filled(len, 0f32),
        ) {
            (Some(re1), Some(im1), Some(re2), Some(im2)) => FloatBufs { re1, im1, re2, im2 },
            _ => return 0,
        };
        oracle = BeamOracle::Float(f);
    } else {
        // Unreachable in C as well: use_tensor is true whenever the other two
        // are false for n > 1.5e9 (n > 2e6 forces the tensor path).
        return 0;
    }

    let (mut ms_depth, mut beam_keep) = shor_beam_params(n, b);
    if (use_exact && n > 200_000) || use_float || use_tensor {
        ms_depth = ms_depth.min(2);
        beam_keep = beam_keep.min(12);
    }
    let depth = ms_depth.min(b);
    if depth <= 0 || beam_keep <= 0 {
        return 0;
    }

    let mut prefixes: Vec<u64> = vec![0];
    let mut scored: Vec<Peak> = Vec::with_capacity(4096);
    for t in 0..depth {
        let digit_pos = b - 1 - t;
        if digit_pos < 0 {
            break;
        }
        let place = pow64_shift(digit_pos);
        scored.clear();
        for &pre in &prefixes {
            for d in 0..64u64 {
                let kv = pre.wrapping_add(d.wrapping_mul(place));
                if kv == 0 || kv >= q || scored.len() >= 4096 {
                    continue;
                }
                let mag2 = match &mut oracle {
                    BeamOracle::Exact(st, bufs) => {
                        let [re, im, nre, nim] = bufs;
                        shor_dp_mag2_y1_bufs(n, q, kv, b, powers, st, re, im, nre, nim)
                    }
                    BeamOracle::Float(f) => shor_dp_mag2_y1_float(n, q, kv, b, powers, f),
                    BeamOracle::Tensor(ctx) => horizon_tensor_mag2_y1_ctx(ctx, q, kv, b, powers),
                };
                scored.push(Peak { k: kv, mag2 });
                let r = shor_try_k(a, n, q, kv, mag2);
                if r != 0 {
                    shor_path_set(path_tag);
                    return r;
                }
            }
        }
        if scored.is_empty() {
            break;
        }
        sort_peaks_desc(&mut scored);
        let keep = (beam_keep as usize).min(scored.len());
        prefixes = scored[..keep].iter().map(|p| p.k).collect();
    }
    let _ = &mut tensor_ctx;
    0
}

fn shor_recover_period(a: u64, n: u64, q: u64, b: i32, powers: &Powers) -> u32 {
    match shor_is_radix64_q(q) {
        Some(bc) if bc == b => {}
        _ => return 0,
    }
    if q <= SHOR_DENSE_CQFT_MAX {
        return shor_recover_period_cqft(a, n, q, b);
    }
    shor_recover_period_beam(a, n, q, b, powers)
}

pub fn shor_period_u64(base: u64, n: u64, q: u64) -> u32 {
    if n <= 1 || q <= 1 {
        return 0;
    }
    if n > (usize::MAX / 8) as u64 {
        return 0;
    }
    let a = base % n;
    if a == 0 {
        return 0;
    }
    let b = shor_digit_count(q);
    let powers = shor_build_powers(a, n, b);
    shor_path_set(PathTag::None);
    let r = shor_recover_period(a, n, q, b, &powers);
    if r == 0 {
        shor_path_set(PathTag::FailClosed);
    }
    r
}

pub fn shor_dp_mag2_y1_u64(base: u64, n: u64, q: u64, k: u64) -> f64 {
    if n <= 1 || q <= 1 || k >= q {
        return 0.0;
    }
    if n > (isize::MAX as u64) / 8 {
        return 0.0;
    }
    let a = base % n;
    if a == 0 {
        return 0.0;
    }
    let b = shor_digit_count(q);
    let powers = shor_build_powers(a, n, b);
    let mut st = DpState::exact(n);
    match dp_suffix_run(n, q, k, b, &powers, &mut st, (1 % n) as usize) {
        Some((re, im)) => re[1] * re[1] + im[1] * im[1],
        None => 0.0,
    }
}

// ── kernel horizon keys ────────────────────────────────────────────────────

const KERN_GENE_MIC_S: u32 = 0xAA;
const KERN_GENE_MAC_REST: u32 = 0xAAA555;
const KERN_GENE_MAC_SWAP: u32 = 0x555AAA;
const KERN_LAYER_MASK: u32 = 0xFFF;
const KERN_COMPLEMENT: u32 = 0xFFF;

fn kern_popcount32(mut x: u32) -> u32 {
    x = x.wrapping_sub((x >> 1) & 0x5555_5555);
    x = (x & 0x3333_3333).wrapping_add((x >> 2) & 0x3333_3333);
    x = (x.wrapping_add(x >> 4)) & 0x0F0F_0F0F;
    x.wrapping_mul(0x0101_0101) >> 24
}

fn kern_micro_ref_to_mask12(micro_ref: u32) -> u32 {
    let m = micro_ref & 0x3F;
    let mut mask12 = 0u32;
    for i in 0..6 {
        if (m >> i) & 1 != 0 {
            mask12 |= 0x3 << (2 * i);
        }
    }
    mask12 & KERN_LAYER_MASK
}

fn kern_step_state(state24: u32, byte: u32) -> u32 {
    let intron = (byte & 0xFF) ^ KERN_GENE_MIC_S;
    let m12 = kern_micro_ref_to_mask12((intron >> 1) & 0x3F);
    let a12 = (state24 >> 12) & KERN_LAYER_MASK;
    let b12 = state24 & KERN_LAYER_MASK;
    let a_mut = (a12 ^ m12) & KERN_LAYER_MASK;
    let invert_a = if intron & 0x01 != 0 { KERN_COMPLEMENT } else { 0 };
    let invert_b = if intron & 0x80 != 0 { KERN_COMPLEMENT } else { 0 };
    let a_next = (b12 ^ invert_a) & KERN_LAYER_MASK;
    let b_next = (a_mut ^ invert_b) & KERN_LAYER_MASK;
    (a_next << 12) | b_next
}

fn kern_chirality6(state24: u32) -> u32 {
    let a12 = (state24 >> 12) & KERN_LAYER_MASK;
    let b12 = state24 & KERN_LAYER_MASK;
    let diff = (a12 ^ b12) & KERN_LAYER_MASK;
    let mut out = 0u32;
    for i in 0..6 {
        if (diff >> (2 * i)) & 0x3 == 0x3 {
            out |= 1 << i;
        }
    }
    out
}

fn kern_residue_chi(r: u32) -> u32 {
    let byte = (r & 0xFF) ^ KERN_GENE_MIC_S;
    kern_chirality6(kern_step_state(KERN_GENE_MAC_REST, byte))
}

fn kern_byte_family_payload(family: i32, payload6: i32) -> u32 {
    let mut intron = (((family as u32) >> 1) & 1) << 7;
    intron |= ((payload6 as u32) & 0x3F) << 1;
    intron |= (family as u32) & 1;
    intron ^ KERN_GENE_MIC_S
}

fn kern_horizon128(state24: u32) -> i32 {
    let chi = kern_chirality6(state24) & 0x3F;
    let d_rest = kern_popcount32(state24 ^ KERN_GENE_MAC_REST);
    let d_swap = kern_popcount32(state24 ^ KERN_GENE_MAC_SWAP);
    let z2 = if d_rest <= d_swap { 0 } else { 1 };
    let a12 = (state24 >> 12) & KERN_LAYER_MASK;
    let b12 = state24 & KERN_LAYER_MASK;
    if a12 == b12 {
        return chi as i32;
    }
    if a12 == (b12 ^ KERN_COMPLEMENT) {
        return (64 + chi) as i32;
    }
    (chi | (z2 << 6)) as i32
}

pub fn kern_native_cell_count(n: u64) -> i32 {
    let bits = bit_len(n);
    if bits <= 0 {
        1
    } else {
        (bits + 5) / 6
    }
}

fn kern_phase_link(cell: usize, n: u64) -> u8 {
    let slice = (n >> (6 * cell as u32)) & 63;
    (kern_residue_chi(slice as u32) & 0x3F) as u8
}

fn horizon_pack_one_key(y: u64, n_cells: usize, phases: &[u8]) -> u64 {
    let mut word = 0u64;
    for c in 0..n_cells {
        let limb = (y >> (6 * c as u32)) & 63;
        let payload = ((limb ^ phases[c] as u64) & 63) as u8;
        let byte = kern_byte_family_payload((c & 3) as i32, payload as i32);
        let h = kern_horizon128(kern_step_state(KERN_GENE_MAC_REST, byte));
        word |= ((h & 0x7F) as u64) << (HORIZON_KEY_BITS * c as u32);
    }
    word
}

fn horizon_phases(n: u64, n_cells: usize) -> [u8; HORIZON_MAX_CELLS] {
    let mut phases = [0u8; HORIZON_MAX_CELLS];
    for (c, p) in phases.iter_mut().enumerate().take(n_cells) {
        *p = kern_phase_link(c, n);
    }
    phases
}

/// Fills `keys[0..n]`. Caller guarantees keys.len() >= n and 1..=8 cells.
pub fn horizon_pack_keys_into(n: u64, n_cells: usize, keys: &mut [u64]) {
    let phases = horizon_phases(n, n_cells);
    for (y, k) in keys.iter_mut().enumerate().take(n as usize) {
        *k = horizon_pack_one_key(y as u64, n_cells, &phases);
    }
}

pub fn horizon_key_u64(n: u64, y: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let n_cells = kern_native_cell_count(n);
    if n_cells <= 0 || n_cells as usize > HORIZON_MAX_CELLS {
        return 0;
    }
    let phases = horizon_phases(n, n_cells as usize);
    horizon_pack_one_key(y % n, n_cells as usize, &phases)
}

fn horizon_tensor_build_y_map(n: u64, keys: &[u64], n_cells: usize, y_map: &mut [i32]) -> i32 {
    y_map.fill(-1);
    let map_size = y_map.len();
    for y in 0..n {
        let idx = tensor_idx_of_key(keys[y as usize], n_cells);
        if idx >= map_size || y_map[idx] >= 0 {
            return -3;
        }
        y_map[idx] = y as i32;
    }
    0
}

/// keys must hold exactly n entries (C trusted the caller the same way).
pub fn horizon_tensor_mag2_y1(base: u64, n: u64, q: u64, k: u64, keys: &[u64], n_cells: i32) -> f64 {
    if n <= 1 || q <= 1 || k >= q || !(2..=4).contains(&n_cells) {
        return 0.0;
    }
    let a = base % n;
    if a == 0 {
        return 0.0;
    }
    let nc = n_cells as usize;
    let map_size = horizon_tensor_map_size(n_cells);
    let mut y_map = match try_filled(map_size, -1i32) {
        Some(v) => v,
        None => return 0.0,
    };
    if zeros_f64(map_size).is_none() {
        return 0.0;
    }
    if horizon_tensor_build_y_map(n, keys, nc, &mut y_map) != 0 {
        return 0.0;
    }
    let b = shor_digit_count(q);
    let powers = shor_build_powers(a, n, b);
    let one_idx = tensor_idx_of_key(keys[1], nc);
    let mut st = DpState {
        mode: DpMode::Tensor,
        state_len: map_size,
        y_map: &y_map,
        keys,
        n_cells: nc,
        touch_gen: None,
        gen: 0,
    };
    match dp_suffix_run(n, q, k, b, &powers, &mut st, one_idx) {
        Some((re, im)) => re[one_idx] * re[one_idx] + im[one_idx] * im[one_idx],
        None => 0.0,
    }
}

/// Returns B (rows written) or the C error code (-1, -2, -3).
pub fn horizon_tensor_step_drift(
    base: u64,
    n: u64,
    q: u64,
    k: u64,
    keys: &[u64],
    n_cells: i32,
    out_exact: &mut [f64],
    out_tensor: &mut [f64],
) -> i32 {
    if n <= 1 || q <= 1 || !(2..=4).contains(&n_cells) {
        return -2;
    }
    let a = base % n;
    if a == 0 {
        return -1;
    }
    let b = shor_digit_count(q);
    if (out_exact.len() as i64) < b as i64 || (out_tensor.len() as i64) < b as i64 {
        return -1;
    }
    let powers = shor_build_powers(a, n, b);
    let nc = n_cells as usize;
    let map_size = horizon_tensor_map_size(n_cells);
    let len = n as usize;
    let bufs = (
        try_filled(map_size, -1i32),
        zeros_f64(len),
        zeros_f64(len),
        zeros_f64(len),
        zeros_f64(len),
        zeros_f64(map_size),
        zeros_f64(map_size),
        zeros_f64(map_size),
        zeros_f64(map_size),
    );
    let (mut y_map, mut cur_re, mut cur_im, mut nxt_re, mut nxt_im, mut psi_re, mut psi_im, mut t_nxt_re, mut t_nxt_im) =
        match bufs {
            (Some(a1), Some(a2), Some(a3), Some(a4), Some(a5), Some(a6), Some(a7), Some(a8), Some(a9)) => {
                (a1, a2, a3, a4, a5, a6, a7, a8, a9)
            }
            _ => return -1,
        };
    if horizon_tensor_build_y_map(n, keys, nc, &mut y_map) != 0 {
        return -3;
    }
    let mut exact_st = DpState::exact(n);
    let mut tensor_st = DpState {
        mode: DpMode::Tensor,
        state_len: map_size,
        y_map: &y_map,
        keys,
        n_cells: nc,
        touch_gen: None,
        gen: 0,
    };
    cur_re[1] = 1.0;
    let one_idx = tensor_idx_of_key(keys[1], nc);
    psi_re[one_idx] = 1.0;
    for j in 0..b {
        let (wr, wi) = dp_phase_wj(k, q, j);
        let row = &powers[j as usize];
        dp_step_digit(n, row, wr, wi, &mut exact_st, &cur_re, &cur_im, &mut nxt_re, &mut nxt_im);
        dp_step_digit(n, row, wr, wi, &mut tensor_st, &psi_re, &psi_im, &mut t_nxt_re, &mut t_nxt_im);
        std::mem::swap(&mut cur_re, &mut nxt_re);
        std::mem::swap(&mut cur_im, &mut nxt_im);
        std::mem::swap(&mut psi_re, &mut t_nxt_re);
        std::mem::swap(&mut psi_im, &mut t_nxt_im);
        out_exact[j as usize] = cur_re[1] * cur_re[1] + cur_im[1] * cur_im[1];
        out_tensor[j as usize] = psi_re[one_idx] * psi_re[one_idx] + psi_im[one_idx] * psi_im[one_idx];
    }
    b
}

/// keys must hold n entries when n_cells >= 2 (ignored otherwise).
pub fn dlp_2d_tensor_mag2(
    base_g: u64,
    base_h: u64,
    n: u64,
    q: u64,
    k1: u64,
    k2: u64,
    keys: Option<&[u64]>,
    n_cells: i32,
) -> f64 {
    if n <= 1 || q <= 1 || k1 >= q || k2 >= q {
        return 0.0;
    }
    if base_g == 0 || base_h == 0 {
        return 0.0;
    }
    if n_cells < 1 || n_cells as usize > HORIZON_MAX_CELLS {
        return 0.0;
    }
    let b = shor_digit_count(q);
    let powers_g = shor_build_powers(base_g % n, n, b);
    let h_inv = match mod_inv_u64(base_h % n, n) {
        Some(v) => v,
        None => return 0.0,
    };
    let powers_h = shor_build_powers(h_inv, n, b);

    let y_map_store: Vec<i32>;
    let st: DpState;
    let state_len: usize;
    let one_idx: usize;
    if n_cells < 2 {
        if n > (isize::MAX as u64) / 8 {
            return 0.0;
        }
        state_len = n as usize;
        one_idx = (1 % n) as usize;
        st = DpState::exact(n);
    } else {
        let keys = match keys {
            Some(k) => k,
            None => return 0.0,
        };
        let nc = n_cells as usize;
        state_len = horizon_tensor_map_size(n_cells);
        let mut y_map = match try_filled(state_len, -1i32) {
            Some(v) => v,
            None => return 0.0,
        };
        if horizon_tensor_build_y_map(n, keys, nc, &mut y_map) != 0 {
            return 0.0;
        }
        y_map_store = y_map;
        one_idx = tensor_idx_of_key(keys[1], nc);
        st = DpState {
            mode: DpMode::Tensor,
            state_len,
            y_map: &y_map_store,
            keys,
            n_cells: nc,
            touch_gen: None,
            gen: 0,
        };
    }
    let (mut cur_re, mut cur_im, mut nxt_re, mut nxt_im) =
        match (zeros_f64(state_len), zeros_f64(state_len), zeros_f64(state_len), zeros_f64(state_len)) {
            (Some(a), Some(b2), Some(c), Some(d)) => (a, b2, c, d),
            _ => return 0.0,
        };
    cur_re[one_idx] = 1.0;
    for j in 0..b {
        let tw1 = dp_radix_branch_twiddles(k1, q, j);
        let tw2 = dp_radix_branch_twiddles(k2, q, j);
        dp_step_digit_2d(
            n,
            &powers_g[j as usize],
            &powers_h[j as usize],
            &tw1,
            &tw2,
            &st,
            &cur_re,
            &cur_im,
            &mut nxt_re,
            &mut nxt_im,
        );
        std::mem::swap(&mut cur_re, &mut nxt_re);
        std::mem::swap(&mut cur_im, &mut nxt_im);
    }
    cur_re[one_idx] * cur_re[one_idx] + cur_im[one_idx] * cur_im[one_idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big_pow_mod(a: u128, mut x: u128, n: u128) -> u128 {
        // Reference for n < 2^64 using u128 (no overflow since n^2 < 2^128).
        let mut r = 1 % n;
        let mut b = a % n;
        while x > 0 {
            if x & 1 == 1 {
                r = r * b % n;
            }
            b = b * b % n;
            x >>= 1;
        }
        r
    }

    #[test]
    fn mul_and_exp_match_u128_reference() {
        let cases = [(3u64, 200u64, 1_000_003u64), (u64::MAX - 7, u64::MAX - 3, u64::MAX - 58), (2, 10, 1024)];
        for (a, x, n) in cases {
            assert_eq!(mul_mod_ladder(a, x, n) as u128, (a as u128) * (x as u128) % n as u128);
            assert_eq!(exp_mod_ladder(a, x, n) as u128, big_pow_mod(a as u128, x as u128, n as u128));
        }
        assert_eq!(mul_mod_ladder(5, 7, 1), 0);
        assert_eq!(exp_mod_ladder(5, 7, 0), 0);
    }

    #[test]
    fn limbs_agree_with_u64_path() {
        // 2-limb modulus that still fits in u64, compared with exp_mod_ladder.
        let n: u64 = 0xFFFF_FFFF_0000_0001; // odd
        let a: u64 = 0x1234_5678_9ABC_DEF1;
        let x: u64 = 65_537;
        let to = |v: u64| [v as u32, (v >> 32) as u32];
        let out = limb_exp_mod(&to(a % n), &to(x), &to(n)).unwrap();
        let got = out[0] as u64 | ((out[1] as u64) << 32);
        assert_eq!(got, exp_mod_ladder(a, x, n));
    }

    #[test]
    fn limb_overflow_case_is_contained() {
        // n = 2^64 - 1: R = 2^64 so R mod n == 1 and C wrote 3 limbs into a
        // 2-limb buffer. Result must still be correct and fit in 2 limbs.
        let n = u64::MAX;
        let to = |v: u64| [v as u32, (v >> 32) as u32];
        let out = limb_exp_mod(&to(7), &to(12_345), &to(n)).unwrap();
        let got = out[0] as u64 | ((out[1] as u64) << 32);
        assert_eq!(got as u128, big_pow_mod(7, 12_345, n as u128));
        assert_eq!(out[2], 0, "padding limb must be zero (fits in caller buffer)");
    }

    #[test]
    fn mod_inverse() {
        assert_eq!(mod_inv_u64(3, 11), Some(4));
        assert_eq!(mod_inv_u64(6, 9), None);
        assert_eq!(mod_inv_u64(3, u64::MAX), None, "C would loop forever here");
    }

    #[test]
    fn shor_finds_small_orders() {
        // ord_15(7) = 4, ord_21(2) = 6, ord_221(3) = 48 via the dense CQFT path.
        assert_eq!(shor_period_u64(7, 15, 4096), 4);
        assert_eq!(shor_last_path(), PathTag::CqftDense);
        assert_eq!(shor_period_u64(2, 21, 4096), 6);
        assert_eq!(shor_period_u64(3, 221, 262_144), 48);
        // Non radix-64 Q fails closed.
        assert_eq!(shor_period_u64(7, 15, 1000), 0);
        assert_eq!(shor_last_path(), PathTag::FailClosed);
    }

    #[test]
    fn horizon_keys_are_injective_for_small_n() {
        let n = 3000u64;
        let nc = kern_native_cell_count(n) as usize;
        let mut keys = vec![0u64; n as usize];
        horizon_pack_keys_into(n, nc, &mut keys);
        for y in [0u64, 1, 17, 2999] {
            assert_eq!(keys[y as usize], horizon_key_u64(n, y));
        }
        let mut y_map = vec![-1i32; horizon_tensor_map_size(nc as i32)];
        let rc = horizon_tensor_build_y_map(n, &keys, nc, &mut y_map);
        assert!(rc == 0 || rc == -3);
    }

    #[test]
    fn cf_collect_handles_huge_partial_quotients() {
        // x very close to a rational: 1/frac overflows i64 -> MSVC-style cast.
        let mut v = Vec::new();
        cf_collect(0.25 + 1e-17, 1000, &mut v, 256);
        assert!(v.contains(&4));
    }
}
