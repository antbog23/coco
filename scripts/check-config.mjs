#!/usr/bin/env node
// Checks a Studio .env file against the hardening rules in docs/SECURITY-CONFIG.md.
//
//   node scripts/check-config.mjs [path/to/.env]     (default: ./.env)
//   node scripts/check-config.mjs --init             create .env from .env.example with a new secret
//
// Exit 1 if any FAIL rule is violated; WARN rules only print.

import { spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const envPath = process.argv[2] || join(ROOT, '.env');

export function parseEnv(text) {
	const env = {};
	for (const raw of text.split(/\r?\n/)) {
		const line = raw.trim();
		if (!line || line.startsWith('#')) continue;
		const m = line.match(/^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/);
		if (!m) continue;
		let v = m[2].trim();
		if ((v.startsWith("'") && v.endsWith("'")) || (v.startsWith('"') && v.endsWith('"'))) v = v.slice(1, -1);
		else v = v.replace(/\s+#.*$/, '');
		env[m[1]] = v;
	}
	return env;
}

const isTrue = (v) => /^(true|1|yes)$/i.test(String(v ?? '').trim());
const isFalse = (v) => /^(false|0|no)$/i.test(String(v ?? '').trim());
const PLACEHOLDERS = ['', 'change-me', 'changeme', 'secret', 't0p-s3cr3t', 'your-secret-key'];

export function checkEnv(env) {
	const out = [];
	const rule = (level, ok, msg) => out.push({ level: ok ? 'OK' : level, msg });

	rule('FAIL', !isFalse(env.WEBUI_AUTH), 'WEBUI_AUTH must not be false (login required)');
	const key = env.WEBUI_SECRET_KEY ?? env.WEBUI_JWT_SECRET_KEY ?? '';
	rule('FAIL', key.length >= 32 && !PLACEHOLDERS.includes(key.toLowerCase()), 'WEBUI_SECRET_KEY set to a random value of 32+ characters');
	rule('FAIL', !isTrue(env.RAG_EMBEDDING_MODEL_TRUST_REMOTE_CODE ?? 'true'), 'RAG_EMBEDDING_MODEL_TRUST_REMOTE_CODE=false (upstream default is true)');
	rule('FAIL', !isTrue(env.RAG_RERANKING_MODEL_TRUST_REMOTE_CODE ?? 'true'), 'RAG_RERANKING_MODEL_TRUST_REMOTE_CODE=false (upstream default is true)');
	rule('FAIL', (env.CORS_ALLOW_ORIGIN ?? '*').split(';').every((o) => o.trim() && o.trim() !== '*'), 'CORS_ALLOW_ORIGIN lists explicit origins (no *; upstream default is *)');
	rule('FAIL', (env.FORWARDED_ALLOW_IPS ?? '127.0.0.1').trim() !== '*', "FORWARDED_ALLOW_IPS is not '*' (trusting every proxy lets clients spoof their IP)");
	rule('FAIL', !(env.CHROMA_HTTP_HOST ?? '').trim(), 'CHROMA_HTTP_HOST empty: embedded Chroma only (accepted chromadb advisories assume no Chroma server)');
	rule('WARN', isFalse(env.ENABLE_SIGNUP), 'ENABLE_SIGNUP=false after the first admin exists (upstream default is true)');
	rule('WARN', !isTrue(env.ENABLE_COMMUNITY_SHARING ?? 'true'), 'ENABLE_COMMUNITY_SHARING=false (upstream default is true)');
	rule('WARN', !isTrue(env.ENABLE_OTEL), 'ENABLE_OTEL off unless you run your own collector');
	rule('WARN', isTrue(env.SCARF_NO_ANALYTICS) && isTrue(env.DO_NOT_TRACK) && isFalse(env.ANONYMIZED_TELEMETRY), 'telemetry off (SCARF_NO_ANALYTICS, DO_NOT_TRACK, ANONYMIZED_TELEMETRY)');
	rule('WARN', !/^http:\/\/(?!127\.0\.0\.1|localhost)/i.test(env.OLLAMA_BASE_URL ?? ''), 'OLLAMA_BASE_URL is local or HTTPS (plain HTTP to another host exposes prompts)');
	return out;
}

function init() {
	const target = join(ROOT, '.env');
	if (existsSync(target)) {
		console.error('check-config --init: .env already exists; not overwriting');
		process.exit(1);
	}
	const secret = randomBytes(48).toString('base64url');
	const text = readFileSync(join(ROOT, '.env.example'), 'utf8').replace(/^WEBUI_SECRET_KEY=.*$/m, `WEBUI_SECRET_KEY='${secret}'`);
	writeFileSync(target, text, { mode: 0o600 });
	console.log('created .env with a new random WEBUI_SECRET_KEY (not printed)');
}

function main() {
	if (process.argv[2] === '--init') return init();
	if (!existsSync(envPath)) {
		console.error(`check-config: ${envPath} not found (copy .env.example to .env)`);
		process.exit(1);
	}
	const results = checkEnv(parseEnv(readFileSync(envPath, 'utf8')));
	const rel = relative(ROOT, envPath).replace(/\\/g, '/');
	const ignored = spawnSync('git', ['check-ignore', '-q', rel], { cwd: ROOT }).status === 0;
	if (!rel.startsWith('..')) results.push({ level: ignored ? 'OK' : 'FAIL', msg: `${rel} is ignored by git (never commit secrets)` });
	for (const r of results) console.log(`${r.level.padEnd(4)} ${r.msg}`);
	const fails = results.filter((r) => r.level === 'FAIL').length;
	const warns = results.filter((r) => r.level === 'WARN').length;
	console.log(`\n${fails} failing, ${warns} warnings`);
	process.exit(fails ? 1 : 0);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) main();
