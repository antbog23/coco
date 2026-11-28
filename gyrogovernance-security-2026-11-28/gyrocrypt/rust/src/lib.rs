//! C ABI for the Rust port of gyrocrypt's native kernel.
//!
//! Exports exactly the functions declared in `kernel/native.h`, with the same
//! signatures, so `kernel/bindings.py` loads this library unchanged.
//!
//! Safety contract (same as the C library): pointer/length pairs must describe
//! valid memory, and `keys` arrays must hold `n` entries. Every function
//! checks null pointers and lengths before touching memory, and returns the
//! C library's failure value instead of panicking.

#![allow(clippy::missing_safety_doc)]

pub mod kernel;

use kernel::*;
use std::os::raw::{c_char, c_int};
use std::slice;

/// Builds a slice only when the pointer is non-null and the length is sane.
unsafe fn slice_or_none<'a, T>(ptr: *const T, len: u64) -> Option<&'a [T]> {
    if ptr.is_null() || len > (isize::MAX as u64) / std::mem::size_of::<T>().max(1) as u64 {
        return None;
    }
    Some(slice::from_raw_parts(ptr, len as usize))
}

unsafe fn slice_mut_or_none<'a, T>(ptr: *mut T, len: u64) -> Option<&'a mut [T]> {
    if ptr.is_null() || len > (isize::MAX as u64) / std::mem::size_of::<T>().max(1) as u64 {
        return None;
    }
    Some(slice::from_raw_parts_mut(ptr, len as usize))
}

#[no_mangle]
pub extern "C" fn gyroscopic_mul_mod_ladder(y: u64, multiplier: u64, n: u64) -> u64 {
    mul_mod_ladder(y, multiplier, n)
}

#[no_mangle]
pub extern "C" fn gyroscopic_exp_mod_ladder(a: u64, x: u64, n: u64) -> u64 {
    exp_mod_ladder(a, x, n)
}

#[no_mangle]
pub unsafe extern "C" fn gyroscopic_exp_mod_ladder_limbs(
    a_limbs: *const u32,
    a_n: c_int,
    x_limbs: *const u32,
    x_n: c_int,
    n_limbs: *const u32,
    n_n: c_int,
    out_limbs: *mut u32,
    out_n: c_int,
) -> c_int {
    if a_limbs.is_null()
        || x_limbs.is_null()
        || n_limbs.is_null()
        || out_limbs.is_null()
        || a_n < 0
        || x_n < 0
        || n_n <= 0
        || out_n < n_n
        || n_n as usize > LIMB_MAX
    {
        return 0;
    }
    let (Some(a), Some(x), Some(n), Some(out)) = (
        slice_or_none(a_limbs, a_n as u64),
        slice_or_none(x_limbs, x_n as u64),
        slice_or_none(n_limbs, n_n as u64),
        slice_mut_or_none(out_limbs, out_n as u64),
    ) else {
        return 0;
    };
    out.fill(0);
    match limb_exp_mod(a, x, n) {
        Some(res) => {
            // The result is < n, so it fits in n_n limbs; copy only what the
            // caller's buffer holds (C overflowed here, see RUST-PORT.md).
            let take = out.len().min(LIMB_MAX);
            out[..take].copy_from_slice(&res[..take]);
            1
        }
        None => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn gyroscopic_sparse_cqft_peaks(
    support: *const u32,
    n_support: c_int,
    q: u32,
    k_top: c_int,
    out_k: *mut u32,
    out_mag2: *mut f64,
    out_cap: c_int,
) -> c_int {
    if support.is_null() || out_k.is_null() || out_mag2.is_null() || n_support <= 0 || q <= 1 || k_top <= 0 || out_cap <= 0
    {
        return 0;
    }
    let (Some(sup), Some(ok), Some(om)) = (
        slice_or_none(support, n_support as u64),
        slice_mut_or_none(out_k, out_cap as u64),
        slice_mut_or_none(out_mag2, out_cap as u64),
    ) else {
        return 0;
    };
    let peaks = sparse_cqft_peaks(sup, q, k_top, out_cap);
    for (i, p) in peaks.iter().enumerate() {
        ok[i] = p.k as u32;
        om[i] = p.mag2;
    }
    peaks.len() as c_int
}

#[no_mangle]
pub extern "C" fn gyroscopic_shor_period_u64(base: u64, n: u64, q: u64) -> u32 {
    shor_period_u64(base, n, q)
}

#[no_mangle]
pub extern "C" fn gyroscopic_shor_last_path_tag() -> *const c_char {
    shor_last_path().as_cstr().as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn gyroscopic_shor_dp_mag2_y1_u64(base: u64, n: u64, q: u64, k: u64) -> f64 {
    shor_dp_mag2_y1_u64(base, n, q, k)
}

/// Fix vs C: C compared `cap < (int) n`, so n = 2^32 + 5 with cap = 5 passed
/// the check and then wrote 2^32 + 5 keys. Here cap must really cover n.
#[no_mangle]
pub unsafe extern "C" fn gyroscopic_horizon_pack_keys_u64(n: u64, keys_out: *mut u64, cap: c_int) -> c_int {
    if keys_out.is_null() || n <= 1 {
        return -1;
    }
    if cap < 0 || (cap as u64) < n {
        return -1;
    }
    let n_cells = kern_native_cell_count(n);
    if n_cells <= 0 || n_cells as usize > HORIZON_MAX_CELLS {
        return -1;
    }
    let Some(keys) = slice_mut_or_none(keys_out, n) else {
        return -1;
    };
    horizon_pack_keys_into(n, n_cells as usize, keys);
    n_cells
}

#[no_mangle]
pub extern "C" fn gyroscopic_horizon_n_cells_u64(n: u64) -> c_int {
    if n <= 1 {
        return -1;
    }
    kern_native_cell_count(n)
}

#[no_mangle]
pub extern "C" fn gyroscopic_horizon_key_u64(n: u64, y: u64) -> u64 {
    horizon_key_u64(n, y)
}

#[no_mangle]
pub unsafe extern "C" fn gyroscopic_horizon_tensor_mag2_y1_u64(
    base: u64,
    n: u64,
    q: u64,
    k: u64,
    keys: *const u64,
    n_cells: c_int,
) -> f64 {
    if n <= 1 {
        return 0.0;
    }
    match slice_or_none(keys, n) {
        Some(k_slice) => horizon_tensor_mag2_y1(base, n, q, k, k_slice, n_cells),
        None => 0.0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn gyroscopic_horizon_tensor_step_drift_u64(
    base: u64,
    n: u64,
    q: u64,
    k: u64,
    keys: *const u64,
    n_cells: c_int,
    out_exact_mag2: *mut f64,
    out_tensor_mag2: *mut f64,
    out_cap: c_int,
) -> c_int {
    if !(2..=4).contains(&n_cells) {
        return -2;
    }
    if keys.is_null() || out_exact_mag2.is_null() || out_tensor_mag2.is_null() {
        return -1;
    }
    if n <= 1 || q <= 1 {
        return -2;
    }
    let cap = out_cap.max(0) as u64;
    let (Some(k_slice), Some(ex), Some(tn)) =
        (slice_or_none(keys, n), slice_mut_or_none(out_exact_mag2, cap), slice_mut_or_none(out_tensor_mag2, cap))
    else {
        return -1;
    };
    horizon_tensor_step_drift(base, n, q, k, k_slice, n_cells, ex, tn)
}

#[no_mangle]
pub unsafe extern "C" fn gyroscopic_dlp_2d_tensor_mag2_u64(
    base_g: u64,
    base_h: u64,
    n: u64,
    q: u64,
    k1: u64,
    k2: u64,
    keys: *const u64,
    n_cells: c_int,
) -> f64 {
    let k_slice = if n_cells >= 2 && n > 1 { slice_or_none(keys, n) } else { None };
    dlp_2d_tensor_mag2(base_g, base_h, n, q, k1, k2, k_slice, n_cells)
}
