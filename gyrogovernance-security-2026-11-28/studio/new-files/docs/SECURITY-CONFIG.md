# Security configuration

Studio's security settings live in `.env`, not in code, so upstream merges and
script edits cannot silently weaken them. `node scripts/check-config.mjs`
verifies them; `node scripts/security-check.mjs` runs that check together with
the dependency audits.

## First setup

```sh
node scripts/check-config.mjs --init   # .env from .env.example + a random WEBUI_SECRET_KEY
node scripts/check-config.mjs          # must report 0 failing
```

`scripts/start.ps1` does the same when `.env` is missing. The first account you
create becomes the admin; sign-up stays closed for everyone else.

## Rules

| Setting | Required value | Why |
|---|---|---|
| `WEBUI_AUTH` | not `false` | Without login, anything that can reach the port (other local programs, a malicious web page using DNS rebinding) acts as admin. |
| `WEBUI_SECRET_KEY` | 32+ random characters | Signs session tokens. A known or empty key lets anyone forge a login. |
| `RAG_EMBEDDING_MODEL_TRUST_REMOTE_CODE`, `RAG_RERANKING_MODEL_TRUST_REMOTE_CODE` | `false` | Upstream defaults to `true`, which runs arbitrary Python shipped inside a model repository. |
| `CORS_ALLOW_ORIGIN` | explicit origins, no `*` | Upstream defaults to `*`. |
| `FORWARDED_ALLOW_IPS` | `127.0.0.1` (your proxy), never `*` | `*` lets any client spoof its IP address. |
| `CHROMA_HTTP_HOST` | empty | Keeps Chroma embedded. The Chroma *server* has unpatched advisories (see `security/accepted-risks.json`). |
| `ENABLE_SIGNUP` | `false` (warning) | Upstream default is `true`. |
| `ENABLE_COMMUNITY_SHARING`, `ENABLE_OTEL`, telemetry | off (warning) | No data leaves the machine unless you choose so. |
| `OLLAMA_BASE_URL` | local or HTTPS (warning) | Plain HTTP to another host exposes prompts on the network. |
| `.env` | ignored by git | Never commit the secret. |

## Network exposure

- The backend binds to `127.0.0.1` in every launcher (`dev-backend.ps1`,
  `start.ps1`, the desktop app). Do not change it to `0.0.0.0` without a reverse
  proxy with TLS in front.
- `scripts/dev-backend.ps1` and `scripts/start.ps1` only fall back to "no login"
  when `.env` does not set `WEBUI_AUTH`, and they print a warning when they do.

## Desktop app

`desktop/runtime.cjs` runs single-user without login (`WEBUI_AUTH=False`) on a
random localhost port with a per-install secret and CORS limited to its own
origin. That is a product choice; its remaining risk is a local program or a
DNS-rebinding web page finding the port. Requiring login (or an unguessable
per-launch token) would close it.
