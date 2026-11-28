#!/usr/bin/env node
// One command for the dependency and configuration checks.
//
//   node scripts/security-check.mjs            run all checks (exit 1 on any failure)
//   node scripts/security-check.mjs --ci       same, without the local .env check
//   node scripts/security-check.mjs --list     print every current advisory id (to review / accept)
//
// Accepted risks live in security/accepted-risks.json. Each entry names the
// exact advisory, why it does not apply, and a review-by date. A new advisory,
// or an accepted one past its review date, fails the run.

import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const CI = process.argv.includes('--ci');
const LIST = process.argv.includes('--list');
const isWin = process.platform === 'win32';

const accepted = JSON.parse(readFileSync(join(ROOT, 'security', 'accepted-risks.json'), 'utf8'));
const today = new Date().toISOString().slice(0, 10);
const results = [];
const listed = [];

function record(name, ok, detail = '', level = ok ? 'PASS' : 'FAIL') {
	results.push({ name, ok, level });
	console.log(`[${level}] ${name}${detail ? `\n       ${detail.split('\n').join('\n       ')}` : ''}`);
}

function run(cmd, args, cwd = ROOT) {
	// Windows needs a shell for npm.cmd/uvx.cmd; quote arguments that contain
	// spaces (e.g. paths under "gyro super") so the shell keeps them whole.
	const argv = isWin ? args.map((a) => (/[\s&()^]/.test(a) ? `"${a}"` : a)) : args;
	const r = spawnSync(cmd, argv, { cwd, encoding: 'utf8', shell: isWin, maxBuffer: 256 * 1024 * 1024 });
	return { code: r.status, out: r.stdout || '', err: r.stderr || '' };
}

function acceptedEntry(ecosystem, id) {
	return (accepted[ecosystem] || []).find((a) => a.id === id);
}

function judge(ecosystem, findings, label) {
	// findings: [{ id, pkg, severity, title }]
	const fresh = [];
	const expired = [];
	for (const f of findings) {
		listed.push(`${ecosystem}\t${f.id}\t${f.pkg}\t${f.severity}\t${f.title}`);
		const a = acceptedEntry(ecosystem, f.id);
		if (!a) fresh.push(f);
		else if (a.review_by < today) expired.push({ ...f, review_by: a.review_by });
	}
	const lines = [
		...fresh.map((f) => `NEW      ${f.severity.padEnd(8)} ${f.pkg}: ${f.title} (${f.id})`),
		...expired.map((f) => `EXPIRED  review_by ${f.review_by}: ${f.pkg} (${f.id})`)
	];
	record(
		`${label}: ${findings.length} advisories, ${findings.length - fresh.length - expired.length} accepted`,
		fresh.length === 0 && expired.length === 0,
		lines.join('\n')
	);
}

// ── npm ─────────────────────────────────────────────────────────────────────

function npmLockPolicy(dir, label) {
	const lockPath = join(ROOT, dir, 'package-lock.json');
	if (!existsSync(lockPath)) return record(`${label}: package-lock.json present`, false);
	const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
	const allowSources = accepted.npm_sources || [];
	const problems = [];
	const scripts = [];
	for (const [key, v] of Object.entries(lock.packages || {})) {
		if (!key) continue;
		if (v.resolved && !v.resolved.startsWith('https://registry.npmjs.org/')) {
			const allow = allowSources.find((s) => s.resolved === v.resolved);
			if (!allow) problems.push(`non-registry source: ${key} -> ${v.resolved}`);
			else if (allow.integrity !== v.integrity) problems.push(`pinned source changed hash: ${key}`);
		}
		if (v.resolved && !(v.integrity || '').startsWith('sha512-')) problems.push(`missing sha512 integrity: ${key}`);
		if (v.hasInstallScript) scripts.push(key.replace(/^.*node_modules\//, ''));
	}
	const knownScripts = new Set(accepted.npm_install_scripts?.[dir || '.'] || []);
	const newScripts = scripts.filter((s) => !knownScripts.has(s));
	if (newScripts.length) problems.push(`new packages with install scripts: ${newScripts.join(', ')}`);
	record(`${label}: lockfile sources, integrity, install scripts`, problems.length === 0, problems.join('\n'));
}

function npmAudit(dir, label, ecosystem) {
	const r = run('npm', ['audit', '--json'], join(ROOT, dir));
	let data;
	try {
		data = JSON.parse(r.out);
	} catch {
		return record(`${label}: npm audit`, false, `could not parse npm audit output: ${r.err.slice(0, 300)}`);
	}
	const findings = [];
	const seen = new Set();
	for (const [pkg, v] of Object.entries(data.vulnerabilities || {})) {
		for (const via of v.via || []) {
			if (typeof via !== 'object' || !via.url) continue;
			const id = via.url.split('/').pop();
			if (seen.has(id)) continue;
			seen.add(id);
			findings.push({ id, pkg, severity: via.severity || v.severity, title: via.title || '' });
		}
	}
	judge(ecosystem, findings, `${label}: npm audit`);
}

function npmSignatures(dir, label) {
	const r = run('npm', ['audit', 'signatures'], join(ROOT, dir));
	const text = r.out + r.err;
	const verified = (text.match(/(\d+) packages? ha(?:s|ve) verified registry signatures?/) || [])[1];
	const bad = [...text.matchAll(/(\d+) packages? ha(?:s|ve) (?:invalid|missing) (?:registry signatures?|attestations?)/gi)];
	if (bad.some((m) => Number(m[1]) > 0)) {
		return record(`${label}: npm registry signatures`, false, text.trim().slice(0, 600));
	}
	if (r.code !== 0 && /invalid json response body at \S*\/attestations\//.test(text)) {
		// npm registry bug: some attestation endpoints answer "OK" in plain text.
		return record(
			`${label}: npm registry signatures`,
			true,
			'registry attestation endpoint returned non-JSON (npm-side issue); lockfile hashes still enforced',
			'WARN'
		);
	}
	record(`${label}: npm registry signatures${verified ? ` (${verified} verified)` : ''}`, r.code === 0, r.code ? text.slice(0, 600) : '');
}

// ── Python ──────────────────────────────────────────────────────────────────

function uvAvailable() {
	return run('uv', ['--version']).code === 0;
}

function pythonChecks() {
	if (!uvAvailable()) return record('python: uv available', false, 'install uv: https://docs.astral.sh/uv/');
	const lockCheck = run('uv', ['lock', '--check']);
	record('python: uv.lock matches pyproject.toml', lockCheck.code === 0, lockCheck.code ? (lockCheck.err || lockCheck.out).trim().slice(0, 500) : '');

	const exp = run('uv', ['export', '--frozen', '--all-extras', '--no-dev', '--no-emit-project', '--format', 'requirements-txt']);
	if (exp.code !== 0) return record('python: export locked requirements', false, exp.err.slice(0, 400));
	// pip-audit reads the locked, hash-pinned requirements from a temp file.
	const tmpDir = join(ROOT, 'node_modules', '.cache');
	mkdirSync(tmpDir, { recursive: true });
	const tmp = join(tmpDir, 'security-check-requirements.txt');
	writeFileSync(tmp, exp.out);
	const audit = run('uvx', ['--no-build', 'pip-audit', '-r', tmp, '--no-deps', '--disable-pip', '--progress-spinner', 'off', '-f', 'json']);
	let data;
	try {
		data = JSON.parse(audit.out);
	} catch {
		return record('python: pip-audit', false, (audit.err || audit.out).slice(0, 500));
	}
	const findings = [];
	for (const d of data.dependencies || []) {
		for (const v of d.vulns || []) {
			findings.push({ id: v.id, pkg: `${d.name}==${d.version}`, severity: 'n/a', title: (v.description || '').slice(0, 90) });
		}
	}
	judge('python', findings, `python: pip-audit (${(data.dependencies || []).length} locked packages)`);
}

// ── local configuration ─────────────────────────────────────────────────────

function configCheck() {
	if (CI) return;
	if (!existsSync(join(ROOT, '.env'))) {
		return record('config: .env hardening', true, 'no .env yet (copy .env.example)', 'WARN');
	}
	// Run node directly (no shell): its own path may contain spaces.
	const r = spawnSync(process.execPath, [join(ROOT, 'scripts', 'check-config.mjs')], { cwd: ROOT, encoding: 'utf8' });
	const lines = ((r.stdout || '') + (r.stderr || '')).split('\n').filter((l) => /^(FAIL|WARN)/.test(l));
	record('config: .env hardening (scripts/check-config.mjs)', r.status === 0, lines.join('\n'));
}

// ── main ────────────────────────────────────────────────────────────────────

console.log(`AI Inspector Studio security check (${today})\n`);
npmLockPolicy('', 'frontend');
npmLockPolicy('desktop', 'desktop');
npmAudit('', 'frontend', 'npm');
npmAudit('desktop', 'desktop', 'npm-desktop');
npmSignatures('', 'frontend');
npmSignatures('desktop', 'desktop');
pythonChecks();
configCheck();

if (LIST) {
	console.log('\nAll current advisories (ecosystem, id, package, severity, title):');
	for (const l of listed) console.log('  ' + l);
}
const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed${failed.length ? `; FAILED: ${failed.map((f) => f.name.split(':')[0] + ':' + f.name.split(':')[1]).join(', ')}` : ''}`);
process.exit(failed.length ? 1 : 0);
