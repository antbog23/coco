# gyrocrypt native kernel: Rust port

`kernel/rust/` is a memory-safe Rust port of `kernel/native.c`. It builds a
library with the same name and the same 15 exported C functions as
`native.h`, so `kernel/bindings.py` uses it without any other change.

```sh
cargo test --release          # unit tests (7)
cargo build --release         # -> target/release/gyrocrypt_native.dll / .so / .dylib
python -I tests/compare_with_c.py ../_build/gyrocrypt_native.dll target/release/gyrocrypt_native.dll
```

`bindings.py` picks the implementation with `GYROCRYPT_NATIVE=rust|c|auto`
(default `auto`: Rust when cargo or a built library exists, else C) and
`bindings.native_impl()` reports which one is loaded.

## How it was checked (2026-11-28)

`tests/compare_with_c.py` loads the committed C DLL and the Rust DLL side by side
and compares them in 11,911 checks (full run: 3 min; `--quick`: 1,685 checks in
seconds): u64 modular arithmetic (also against
Python's `pow`), limb modexp up to 512 bits, sparse CQFT peaks, Shor period and
path tag (dense CQFT, tensor beam and exact-double beam paths), horizon keys,
tensor/drift and 2-D DLP readouts.

* Integer results (periods, path tags, keys, return codes) match exactly.
* Floating-point results match within 1e-9 relative error. The two builds use
  different math libraries (MSVC CRT vs mingw libm) whose `cos`/`sin` can differ
  in the last bit.
* Where they differ, it is one of the C bugs below, and Rust is checked against
  ground truth instead. Full run result: limb modexp wrong in C 596 times (all
  n > R/2), in Rust 0 times; overflow canary overwritten by C, intact with Rust.
* One expected difference: for `shor_period_u64(3, 10403, 64^4)` both return the
  same period, but the C DLL reports path `CSM_TENSOR_BEAM` and Rust reports
  `DP_EXACT_DOUBLE`. The committed `native.c` (`gyro_shor_use_tensor_path`:
  3 cells -> 128^3 map > 65,536 and n <= 2M -> exact path) agrees with Rust, so
  the DLL was built with a different threshold (see "native.c does not compile"
  below). The port follows the committed source.

The arithmetic follows the C code operation for operation: `uint64_t` math wraps,
`(int64_t)` casts of doubles mimic MSVC (`i64::MIN` when out of range), C's
`(int) n` truncation is kept where it shapes results, and floating-point sums
keep the C evaluation order. Allocation failure returns the C failure value
instead of aborting.

## Bugs in native.c fixed by the port

| # | Where | Bug | Effect | Rust |
|---|---|---|---|---|
| 1 | `gyroscopic_exp_mod_ladder_limbs` | When R mod n == 1 (e.g. n = 2^64-1, or n = 3, 5, 17, 257, 65537 on one limb) the code pads n with a zero limb and writes `nn + 1` limbs into `out_limbs`, which callers size to `n_n`. | **Heap buffer overflow** (4 bytes past the caller's buffer). `bindings.py` passes an exactly sized buffer, so it is reachable from Python. Shown by the canary test in `compare_with_c.py`. | Computes in a local array and copies only what fits (the result is < n, so it always fits). |
| 2 | `gyroscopic_horizon_pack_keys_u64` | Checks `cap < (int) n`. For n = 2^32 + 5 and cap = 5 the truncated check passes, then n keys are written. | **Heap buffer overflow** of up to 32 GiB. | Requires `cap >= n` without truncation. |
| 3 | `gyro_mod_inv_u64` | For n > 2^63, `(int64_t) n` is negative and `while (t0 < 0) t0 += n` never ends. | Infinite loop (hang) in the DLP path. | Rejects such moduli (returns "no inverse"). |
| 4 | `gyro_redc` (Montgomery reduction) | T/R can reach 2n - 1, which needs one more limb when n > R/2; the carry limb was dropped. | **Wrong modexp results for every modulus with n > R/2**, which includes every n in [2^63, 2^64): exactly where `bindings.py` switches to the limb path. 91 of 200 random cases wrong. | Subtracts n when the carry limb is set. Rust matches `pow` in 100% of cases. |

Also fixed in `bindings.py`: `exp_mod_ladder_limbs` sized the exponent to the
modulus width, so exponents wider than n silently lost their high bits. The
exponent now gets its own width, and the output buffer has a spare limb so the
C library (bug 1) can no longer overflow it.

## Other findings

* **`native.c` does not compile as committed.** It uses `GyroHorizonBeamCtx`
  before its typedef, calls `gyro_shor_try_k` / `gyro_horizon_beam_ctx_free`
  before declaring them, and writes `st->gen` through a `const` pointer. The
  committed DLL was built from a different revision. On a fresh clone the C
  path in `bindings.py` also tries to rebuild (git gives `native.c` a newer
  timestamp than the DLL) and fails without a compiler. The Rust build has
  neither problem.
* **Stale tensor buffers (kept as-is).** In the tensor beam path, cells not
  touched in the previous DP step keep values from earlier steps (the C code
  relies on `touch_gen` but reads every projected cell). The port reproduces
  this so results stay identical; it is marked in `kernel.rs` and worth fixing
  as a separate, results-changing decision.
* The library is pure computation: no file, network or process access, and no
  third-party crates.
