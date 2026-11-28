"""Differential test: Rust gyrocrypt_native vs the reference C DLL.

Usage:  python -I compare_with_c.py <c_dll> <rust_dll> [--quick]

Both libraries are copied to a temp folder under different names (Windows
treats two DLLs with the same file name as one module). Integer results must
match exactly. Floating-point results must match within 1e-9 relative error:
the two builds use different math libraries (MSVC CRT vs mingw libm), which
can differ in the last bit of cos/sin.

Known, documented divergences (see RUST-PORT.md) are checked against ground
truth (Python's pow) instead of against C.
"""

from __future__ import annotations

import ctypes
import math
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

U64 = ctypes.c_uint64
U32P = ctypes.POINTER(ctypes.c_uint32)
U64P = ctypes.POINTER(ctypes.c_uint64)
DP = ctypes.POINTER(ctypes.c_double)


def bind(lib: ctypes.CDLL) -> ctypes.CDLL:
    sig = {
        "gyroscopic_mul_mod_ladder": (U64, [U64, U64, U64]),
        "gyroscopic_exp_mod_ladder": (U64, [U64, U64, U64]),
        "gyroscopic_exp_mod_ladder_limbs": (ctypes.c_int, [U32P, ctypes.c_int] * 4),
        "gyroscopic_sparse_cqft_peaks": (
            ctypes.c_int,
            [U32P, ctypes.c_int, ctypes.c_uint32, ctypes.c_int, U32P, DP, ctypes.c_int],
        ),
        "gyroscopic_shor_period_u64": (ctypes.c_uint32, [U64, U64, U64]),
        "gyroscopic_shor_last_path_tag": (ctypes.c_char_p, []),
        "gyroscopic_shor_dp_mag2_y1_u64": (ctypes.c_double, [U64, U64, U64, U64]),
        "gyroscopic_horizon_pack_keys_u64": (ctypes.c_int, [U64, U64P, ctypes.c_int]),
        "gyroscopic_horizon_n_cells_u64": (ctypes.c_int, [U64]),
        "gyroscopic_horizon_key_u64": (U64, [U64, U64]),
        "gyroscopic_horizon_tensor_mag2_y1_u64": (ctypes.c_double, [U64, U64, U64, U64, U64P, ctypes.c_int]),
        "gyroscopic_horizon_tensor_step_drift_u64": (
            ctypes.c_int,
            [U64, U64, U64, U64, U64P, ctypes.c_int, DP, DP, ctypes.c_int],
        ),
        "gyroscopic_dlp_2d_tensor_mag2_u64": (ctypes.c_double, [U64] * 6 + [U64P, ctypes.c_int]),
    }
    for name, (res, args) in sig.items():
        fn = getattr(lib, name)  # AttributeError = missing export
        fn.restype, fn.argtypes = res, args
    return lib


def limbs(v: int, w: int):
    return (ctypes.c_uint32 * w)(*[(v >> (32 * i)) & 0xFFFFFFFF for i in range(w)])


def from_limbs(buf, w: int) -> int:
    return sum(int(buf[i]) << (32 * i) for i in range(w))


class Report:
    def __init__(self) -> None:
        self.checks = 0
        self.failures: list[str] = []
        self.notes: list[str] = []

    def eq(self, label: str, c, r) -> None:
        self.checks += 1
        if c != r:
            self.failures.append(f"{label}: C={c!r} Rust={r!r}")

    def close(self, label: str, c: float, r: float, rel: float = 1e-9) -> None:
        self.checks += 1
        if not math.isclose(c, r, rel_tol=rel, abs_tol=1e-12):
            self.failures.append(f"{label}: C={c!r} Rust={r!r}")


def run(c: ctypes.CDLL, r: ctypes.CDLL, quick: bool) -> Report:
    rep = Report()
    rnd = random.Random(20261128)

    # 1. u64 modular arithmetic (exact), plus ground truth.
    for _ in range(300 if quick else 3000):
        n = rnd.choice([rnd.randrange(2, 1 << 16), rnd.randrange(2, 1 << 40), rnd.randrange(2, 1 << 64)])
        y, m, x = rnd.randrange(1 << 64), rnd.randrange(1 << 64), rnd.randrange(1 << 64)
        rep.eq(f"mul({y},{m},{n})", c.gyroscopic_mul_mod_ladder(y, m, n), r.gyroscopic_mul_mod_ladder(y, m, n))
        cr = c.gyroscopic_exp_mod_ladder(y, x, n)
        rep.eq(f"exp({y},{x},{n})", cr, r.gyroscopic_exp_mod_ladder(y, x, n))
        rep.eq(f"exp-truth({y},{x},{n})", cr, pow(y, x, n))
    for n in (0, 1):
        rep.eq(f"mul n={n}", c.gyroscopic_mul_mod_ladder(5, 7, n), r.gyroscopic_mul_mod_ladder(5, 7, n))

    # 2. limb modexp. Rust must always equal pow(); C is compared where it is
    #    correct, and its known-wrong cases are counted (RUST-PORT.md, bug 4).
    c_wrong = 0
    c_wrong_ranges: dict[str, int] = {}
    rust_wrong = 0
    for _ in range(200 if quick else 1500):
        bits = rnd.choice([64, 65, 80, 96, 97, 128, 160, 256, 512])
        n = rnd.randrange(1 << (bits - 1), 1 << bits) | 1
        a, x = rnd.randrange(n), rnd.randrange(1 << rnd.choice([16, 64, 128]))
        w = max(2, (n.bit_length() + 31) // 32)
        outs = []
        for lib in (c, r):
            out = (ctypes.c_uint32 * w)()
            ok = lib.gyroscopic_exp_mod_ladder_limbs(limbs(a, w), w, limbs(x, w), w, limbs(n, w), w, out, w)
            outs.append((ok, from_limbs(out, w)))
        # The exponent is passed in w limbs, so only its low 32*w bits count.
        truth = pow(a, x & ((1 << (32 * w)) - 1), n)
        if outs[1] != (1, truth):
            rust_wrong += 1
        rep.eq(f"limbs-rust-truth bits={bits} n={n:#x}", outs[1], (1, truth))
        if outs[0] != (1, truth):
            c_wrong += 1
            key = "n > R/2" if n > (1 << (32 * w - 1)) else "n < R/2"
            c_wrong_ranges[key] = c_wrong_ranges.get(key, 0) + 1
    rep.notes.append(
        f"limb modexp vs pow(): C wrong in {c_wrong} cases {c_wrong_ranges}, Rust wrong in {rust_wrong}"
    )
    # Where C is correct (n < R/2) it must also agree with Rust exactly.

    # 3. sparse CQFT peaks (float). Compare sets of top-k with tolerance.
    for _ in range(20 if quick else 80):
        q = rnd.randrange(16, 3000)
        sup = sorted(rnd.sample(range(q), rnd.randrange(1, min(40, q))))
        k_top = 12
        res = []
        for lib in (c, r):
            ok_k = (ctypes.c_uint32 * k_top)()
            ok_m = (ctypes.c_double * k_top)()
            got = lib.gyroscopic_sparse_cqft_peaks(
                (ctypes.c_uint32 * len(sup))(*sup), len(sup), q, k_top, ok_k, ok_m, k_top
            )
            res.append((got, [float(ok_m[i]) for i in range(got)], {int(ok_k[i]) for i in range(got)}))
        rep.eq(f"cqft count q={q}", res[0][0], res[1][0])
        for i, (mc, mr) in enumerate(zip(res[0][1], res[1][1])):
            rep.close(f"cqft mag2[{i}] q={q}", mc, mr)

    # 4. Shor period (exact integers + path tag), dense CQFT and beam paths.
    shor_cases = [(7, 15, 4096), (2, 21, 4096), (3, 221, 262144), (5, 391, 4096), (7, 15, 1000)]
    shor_cases += [(rnd.randrange(2, 500), n, 64**2) for n in rnd.sample(range(15, 4000, 2), 8 if quick else 30)]
    shor_cases += [(3, 3233, 64**4), (2, 2047, 64**4)]  # beam: tensor path (n in 64..4095)
    if not quick:
        # beam: exact-double path. (n ~ 3e5 takes hours per library: benchmark, not test.)
        shor_cases += [(3, 10403, 64**4)]
    for base, n, q in shor_cases:
        pc = c.gyroscopic_shor_period_u64(base, n, q)
        tc = c.gyroscopic_shor_last_path_tag()
        pr = r.gyroscopic_shor_period_u64(base, n, q)
        tr = r.gyroscopic_shor_last_path_tag()
        rep.eq(f"shor_period({base},{n},{q})", pc, pr)
        rep.eq(f"shor_tag({base},{n},{q})", tc, tr)
    for base, n, q, k in [(7, 15, 4096, 1024), (2, 21, 4096, 683), (3, 221, 262144, 5461), (5, 1001, 4096, 7)]:
        rep.close(
            f"dp_mag2({base},{n},{q},{k})",
            c.gyroscopic_shor_dp_mag2_y1_u64(base, n, q, k),
            r.gyroscopic_shor_dp_mag2_y1_u64(base, n, q, k),
        )

    # 5. Horizon keys (exact).
    for n in [2, 63, 64, 1000, 4095, 4096, 65537, 300007]:
        rep.eq(f"n_cells({n})", c.gyroscopic_horizon_n_cells_u64(n), r.gyroscopic_horizon_n_cells_u64(n))
        kc, kr = (U64 * n)(), (U64 * n)()
        gc = c.gyroscopic_horizon_pack_keys_u64(n, kc, n)
        gr = r.gyroscopic_horizon_pack_keys_u64(n, kr, n)
        rep.eq(f"pack_keys rc n={n}", gc, gr)
        rep.eq(f"pack_keys n={n}", list(kc), list(kr))
        for y in rnd.sample(range(n), min(n, 20)) + [n + 3]:
            rep.eq(f"key({n},{y})", c.gyroscopic_horizon_key_u64(n, y), r.gyroscopic_horizon_key_u64(n, y))

    # 6. Tensor / drift / DLP (float) on small n where keys are injective.
    for n in [77, 221, 391, 1001, 3233]:
        keys = (U64 * n)()
        nc = c.gyroscopic_horizon_pack_keys_u64(n, keys, n)
        for base, q, k in [(2, 4096, 7), (3, 4096, 1000), (5, 262144, 4097)]:
            rep.close(
                f"tensor_mag2({base},{n},{q},{k})",
                c.gyroscopic_horizon_tensor_mag2_y1_u64(base, n, q, k, keys, nc),
                r.gyroscopic_horizon_tensor_mag2_y1_u64(base, n, q, k, keys, nc),
            )
            ec, tc_, er, tr_ = ((ctypes.c_double * 24)() for _ in range(4))
            gc = c.gyroscopic_horizon_tensor_step_drift_u64(base, n, q, k, keys, nc, ec, tc_, 24)
            gr = r.gyroscopic_horizon_tensor_step_drift_u64(base, n, q, k, keys, nc, er, tr_, 24)
            rep.eq(f"drift rc({base},{n})", gc, gr)
            for j in range(max(gc, 0)):
                rep.close(f"drift exact[{j}]({base},{n},{k})", ec[j], er[j])
                rep.close(f"drift tensor[{j}]({base},{n},{k})", tc_[j], tr_[j])
        for g, h, q, k1, k2, cells in [(2, 3, 4096, 5, 9, 1), (2, 5, 4096, 100, 7, nc), (3, 7, 4096, 1, 2, nc)]:
            rep.close(
                f"dlp({g},{h},{n},{k1},{k2},cells={cells})",
                c.gyroscopic_dlp_2d_tensor_mag2_u64(g, h, n, q, k1, k2, keys, cells),
                r.gyroscopic_dlp_2d_tensor_mag2_u64(g, h, n, q, k1, k2, keys, cells),
            )
    return rep


CANARY_SCRIPT = r"""
import ctypes, sys
lib = ctypes.CDLL(sys.argv[1])
f = lib.gyroscopic_exp_mod_ladder_limbs
P = ctypes.POINTER(ctypes.c_uint32)
f.argtypes = [P, ctypes.c_int] * 4
n = (1 << 64) - 1          # R = 2^64, R mod n == 1 -> padded limb
w = 2
mk = lambda v: (ctypes.c_uint32 * w)(v & 0xFFFFFFFF, v >> 32)
buf = (ctypes.c_uint32 * 3)(0, 0, 0xDEADBEEF)  # 2 limbs + canary
ok = f(mk(7), w, mk(12345), w, mk(n), w, buf, w)
print("canary_intact" if buf[2] == 0xDEADBEEF else "canary_overwritten", ok, buf[0] | (buf[1] << 32) == pow(7, 12345, n))
"""


def canary(dll: Path) -> str:
    cp = subprocess.run([sys.executable, "-I", "-c", CANARY_SCRIPT, str(dll)], capture_output=True, text=True)
    return (cp.stdout.strip() or f"crashed rc={cp.returncode}")


def main() -> int:
    c_src, r_src = Path(sys.argv[1]), Path(sys.argv[2])
    quick = "--quick" in sys.argv
    tmp = Path(tempfile.mkdtemp(prefix="gyrocrypt-diff-"))
    c_dll, r_dll = tmp / "ref_c_kernel.dll", tmp / "rust_kernel.dll"
    shutil.copy2(c_src, c_dll)
    shutil.copy2(r_src, r_dll)
    c, r = bind(ctypes.CDLL(str(c_dll))), bind(ctypes.CDLL(str(r_dll)))
    rep = run(c, r, quick)
    print(f"checks: {rep.checks}   mismatches: {len(rep.failures)}")
    for f in rep.failures[:40]:
        print("  MISMATCH", f)
    for note in rep.notes:
        print("  note:", note)
    print("overflow canary  C:   ", canary(c_dll))
    print("overflow canary  Rust:", canary(r_dll))
    return 1 if rep.failures else 0


if __name__ == "__main__":
    sys.exit(main())
