# gyrogovernance security hardening (2026-11-28)

Follow-up to the 2026-11-28 security audit of the gyrogovernance repositories.
This folder is a bundle of changes for two of them; it does not change anything
in coco itself.

| Folder | For | Base commit |
|---|---|---|
| `studio/` | [gyrogovernance/studio](https://github.com/gyrogovernance/studio) | `ba08b44d3e25e7dabdfc263d40d25601ccc1b40b` |
| `gyrocrypt/` | [gyrogovernance/superintelligence](https://github.com/gyrogovernance/superintelligence) `secret_lab_ignore/gyrocrypt/kernel/` | `b99f65ce5efe79e4c948582947eb15d577d5b6a8` |

`INSTALL-NOTES.md` has the full write-up: what changed, why, accepted risks and
open decisions.

## Apply

```sh
# Studio: the audit's studio.patch plus every fix below, as one patch (26 paths)
git clone https://github.com/gyrogovernance/studio && cd studio
git checkout ba08b44d3e25e7dabdfc263d40d25601ccc1b40b -b security-hardening
git apply ../gyrogovernance-security-2026-11-28/studio/studio-security.patch

# gyrocrypt: Rust port + bindings.py
cd superintelligence/secret_lab_ignore/gyrocrypt/kernel
cp -r ../../../../gyrogovernance-security-2026-11-28/gyrocrypt/rust .
git apply ../../../../gyrogovernance-security-2026-11-28/gyrocrypt/bindings.patch
```

`studio/new-files/` holds plain copies of the 7 new files for reading on GitHub;
they are also inside the patch.

## Studio changes

1. **Audit patch applied** (action SHAs pinned and verified against their tags).
2. **Fix: blank UI after the audit's Vite 6 upgrade.** A custom `resolve.conditions`
   replaces Vite 6's defaults, so Svelte resolved to its server build. `vite.config.ts`
   now appends `...defaultClientConditions`.
3. **Fix: Python fixes never installed.** The audit did not update `uv.lock`;
   regenerated, plus 15 vulnerable transitive packages upgraded (urllib3, werkzeug,
   pyasn1, oauthlib, gitpython, torch, setuptools, ...). `[tool.uv] dependency-metadata`
   lets uv lock without executing source packages.
4. **npm:** katex 0.19.1 (0.18.11 deprecated as breaking), xlsx from the SheetJS CDN
   (hash pinned), cypress and 6 unused packages removed, scoped overrides.
5. **Desktop:** Electron 44.7.0 -> 44.11.6 (high advisory), undici and fast-uri fixed.
6. **Config:** dev scripts obey `.env` for `WEBUI_AUTH` instead of forcing login off;
   hardened `.env.example`; `scripts/check-config.mjs` (`--init` makes a secure `.env`).
7. **Maintenance tooling:** `scripts/security-check.mjs` + `security/accepted-risks.json`
   (reviewed advisories with review dates), `.github/workflows/security.yaml` (push,
   PR, weekly), Dependabot for `desktop/`, `scripts/upstream-sync.mjs`,
   `.gitattributes merge=ours` for branding, `docs/UPSTREAM.md`, `docs/SECURITY-CONFIG.md`.

## gyrocrypt changes

Memory-safe Rust port of `native.c` with the same 15-function C ABI; `bindings.py`
uses it by default (`GYROCRYPT_NATIVE=rust|c|auto`). Fixes 4 C bugs: 2 heap buffer
overflows, an infinite loop, and wrong modexp results for every modulus with
n > R/2 (all n in [2^63, 2^64)). Also fixes exponent truncation in `bindings.py`.
Details in `gyrocrypt/rust/RUST-PORT.md`.

## Tested (Windows 11, Node 22.23.5, Python 3.12.16, Rust 1.100.1)

| Check | Result |
|---|---|
| Patches apply to the base commits above | both clean; result byte-identical to the tested tree |
| `npm ci` (strict) frontend and desktop, `npm ls` | pass, no tree problems |
| `npm audit signatures` | frontend 883 verified; desktop blocked by an npm registry bug (non-JSON attestation reply), lockfile hashes still enforced |
| `node scripts/security-check.mjs` | 9/9 pass; verified to fail on a new advisory and on an expired review date |
| Frontend production build | pass; root layout bundles client code again |
| `npm run check` (svelte-check) | 6,998 errors, the same as before (inherited upstream type debt) |
| `vitest` frontend, `npm test` desktop | pass (1 file), pass (2/2) |
| `uv lock --check`, `uv sync --locked` | pass, 0 source builds |
| Backend smoke test (localhost only) | `/health` OK; bound to 127.0.0.1; first sign-up = admin, second = 403; unauthenticated API = 401; PNG/XLSX uploads embedded into embedded Chroma on torch 2.15 |
| Browser | sign-in page renders, sign-in loads the app, no Svelte/i18n console errors (failed before the Vite fix) |
| `dev-backend.ps1` with the hardened `.env` | login enforced (`auth: true`, 401) |
| `start.ps1` `.env` creation + auth default | generated `.env` passes all rules; both auth branches behave |
| `upstream-sync.mjs` | fetch/status/preview/guards; branding rule cut a real v0.13.5 merge from 37 to 27 conflicts (throwaway worktree) |
| Rust port | `cargo test` 7/7, 0 warnings; 11,911 differential checks vs the C DLL: integers identical, floats within 1e-9, Rust wrong 0x on limb modexp (C 596x), C overflow canary reproduced and fixed |

## Not tested

- The CI workflow and Dependabot on GitHub itself (YAML validated, actions SHA-checked, command run locally).
- Building or launching the desktop installer with Electron 44.11.6 (lockfile, audit and unit tests only).
- Chat with a real model, KaTeX/Mermaid rendering in a chat, and the in-browser XLSX preview (SheetJS round trip tested in Node only).
- `scripts/start.ps1` as a whole (pieces tested individually) and `upstream-sync.mjs merge` itself (the same `git merge` was tested by hand).
- The Rust port on Linux/macOS; the C path of `bindings.py` (it can't rebuild here; the C DLL was tested directly).
