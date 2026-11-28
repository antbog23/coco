# AI Inspector Studio: secure local install (2026-11-28)

Studio is cloned at `studio\` on branch `security/audit-2026-11-28`. It contains
the audited `studio.patch` plus the fixes below. **Nothing is committed or
pushed.** The gyrocrypt Rust port is in `repos\superintelligence\` (also uncommitted).

## Start it

```powershell
cd studio
npm run build                      # once (needs NODE_OPTIONS=--max-old-space-size=8192 on this PC)
powershell -File scripts\dev-backend.ps1
```

Open http://127.0.0.1:8081. **The first account you create becomes the admin**,
and after that sign-up stays closed. Your real data folder (`backend\data`) has
no users yet; all testing used a throwaway folder.

Before every update: `node scripts/security-check.mjs` (must pass).

## What was done

| Area | Result |
|---|---|
| Toolchain | Git 2.56.1, Node 22.23.5, uv 0.13.10, GitHub CLI 2.106.0, Rust 1.100.1 (official sources, hashes verified) |
| Patch | Applied cleanly; all 8 pinned GitHub Action SHAs verified against their tags; npm sources all registry.npmjs.org with sha512 |
| **Bug: UI blank** | The patch's Vite 6 upgrade made Svelte resolve to its server build (app stuck on splash). Fixed in `vite.config.ts` (`...defaultClientConditions`). Verified by building the unpatched original side by side. |
| **Bug: Python fixes never installed** | The patch didn't update `uv.lock`, so `uv sync` installed the old vulnerable versions. Regenerated, with no source builds. |
| **Bug: 15 vulnerable transitive Python packages** | urllib3, werkzeug, pyasn1, oauthlib, gitpython, torch, setuptools and others. They were pinned old in `uv.lock`; the audit had only checked a fresh resolution. Upgraded and re-tested. |
| npm (frontend) | katex 0.18.11 (deprecated, breaking) -> 0.19.1; xlsx -> SheetJS 0.20.3 (hash-pinned); cypress removed; 6 dead packages removed (39 fewer locked packages); scoped overrides. Advisories 22 -> 6, all reviewed. |
| npm (desktop, missed by the audit) | **Electron 44.7.0 -> 44.11.6** (high: compromised eMudhra intermediate certs), undici and fast-uri fixed. High advisories 2 -> 0. |
| Config | Hardened `.env` (login required, secret generated locally, `TRUST_REMOTE_CODE` off: upstream defaults it to on), dev scripts now obey `.env` instead of forcing login off. |
| Verified | Production build; svelte-check unchanged (6,998 inherited errors); frontend test; backend on 127.0.0.1 only; login, 403 on 2nd sign-up, 401 without token; uploads through embeddings on torch 2.15 |

## Maintenance tools (items 1-5)

1. **Upstream:** `node scripts/upstream-sync.mjs status|preview|merge` with a read-only upstream remote; branding auto-resolves (`.gitattributes merge=ours`). Merging upstream v0.13.5 now has 27 conflicts, down from 37. See `studio\docs\UPSTREAM.md`.
2. **Security automation:** `scripts/security-check.mjs` (npm + desktop + Python audits, signatures, lockfile policy, config), with reviewed risks in `security/accepted-risks.json` (each with a reason and a 2027-02-28 review date). `.github/workflows/security.yaml` runs it on push, PR and weekly; Dependabot now covers `desktop/` too.
3. **Trim:** 6 unused npm packages removed. No Python package could be removed safely (all 26 "unused" ones are loaded indirectly).
4. **Config:** `scripts/check-config.mjs` (`--init` creates a hardened `.env`); `studio\docs\SECURITY-CONFIG.md`.
5. **Rust:** gyrocrypt kernel ported (`kernel\rust\`, same C ABI, `bindings.py` uses it by default). 11,911 differential checks against the C DLL. It fixes 4 C bugs: 2 heap overflows, a hang, and **wrong modexp results for every n > R/2**. See `kernel\rust\RUST-PORT.md`.

## Accepted risks (no fix exists or not reachable)

- SvelteKit advisories: need kit 3 (vite 8, TS 6); Studio is a client-only SPA without the affected server features.
- chromadb (server-only advisories; Studio runs Chroma embedded), accelerate (untrusted checkpoints only), filelock (local-only; held below 4 by `unstructured`), mariadb (optional extra).
- electron-builder's minimatch (build time only); i18next-parser (dev tool).

## Open decisions

- **Desktop app runs without login** (`desktop/runtime.cjs`). A local program or a DNS-rebinding web page that finds its random port acts as admin.
- **Merge upstream v0.13.5** (2,569 commits, 27 conflicts) to pick up upstream security fixes.
- `prepare-pyodide.js` downloads the latest PyPI wheels unpinned on every build (it pulled mypy-extensions 1.2.0 this time).
- `superintelligence/secret_lab_ignore/` is public; the gyrocrypt C source there doesn't compile as committed.
- Commit both repos' changes.
