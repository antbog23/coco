# Staying close to upstream Open WebUI

AI Inspector Studio is a fork of [Open WebUI](https://github.com/open-webui/open-webui).
Most security fixes land upstream first, so the cheapest way to stay secure is to
merge upstream releases regularly and keep Studio's own changes small.

## Current position (2026-11-28)

| | |
|---|---|
| Based on | upstream **v0.11.4** |
| Latest upstream | **v0.13.5** (2,569 commits not merged) |
| Studio-only commits | 14, touching 142 files (mostly docs, branding, `backend/open_webui/studio/`) |
| Dry-run merge of v0.13.5 | 27 conflicting files (branding conflicts auto-resolved) |

Run `node scripts/upstream-sync.mjs status` for live numbers.

## Workflow

```sh
node scripts/upstream-sync.mjs fetch            # once per session; read-only remote
node scripts/upstream-sync.mjs status           # how far behind are we?
node scripts/upstream-sync.mjs preview v0.13.5  # which files would conflict? (changes nothing)
node scripts/upstream-sync.mjs merge v0.13.5    # merge on branch upstream-sync/v0.13.5
```

After a merge (and after resolving any conflicts):

```sh
npm ci && npm run build          # frontend still builds
uv sync --locked                 # backend deps match uv.lock
node scripts/security-check.mjs  # npm/pip audits, signatures, lockfile sources
```

Then open a pull request from the `upstream-sync/<tag>` branch. The script never pushes.

## Rules that keep merges cheap

1. **Put Studio features in Studio-owned files.** New code goes under
   `backend/open_webui/studio/`, `src/lib/studio/` or new routes, not inside
   upstream files. Every edit to an upstream file is a future conflict.
2. **Change upstream files with hooks, not rewrites.** When you must touch an
   upstream file, keep the edit small and mark it `// STUDIO:` so it is easy to
   re-apply after a conflict.
3. **Branding is automatic.** Logos and favicons listed in `.gitattributes` use
   `merge=ours`, so Studio's copies win without manual work.
4. **Security settings live in `.env`,** not in code (see `docs/SECURITY-CONFIG.md`),
   so upstream merges can't silently revert them.
5. **Merge every upstream minor release** (roughly monthly). Small, frequent
   merges are far easier than one large one.

## Tags

Studio has its own tags with the same names as upstream (`v0.11.4` exists in
both). Upstream tags are therefore fetched as `refs/tags/upstream/<tag>`; always
use `upstream/v…` when you refer to upstream in git commands.
