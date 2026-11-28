#!/usr/bin/env node
// Keep AI Inspector Studio close to upstream Open WebUI.
//
//   node scripts/upstream-sync.mjs fetch            add/refresh the upstream remote and tags
//   node scripts/upstream-sync.mjs status           where studio stands vs upstream
//   node scripts/upstream-sync.mjs preview [TAG]    dry-run merge: list conflicting files (no changes)
//   node scripts/upstream-sync.mjs merge TAG        merge on a new branch upstream-sync/TAG (never pushes)
//
// Upstream tags are stored as refs/tags/upstream/<tag> because studio has its
// own tags with the same names (e.g. v0.11.4). TAG defaults to the newest
// upstream release. See docs/UPSTREAM.md for the full workflow.

import { execFileSync, spawnSync } from 'node:child_process';

const UPSTREAM_URL = 'https://github.com/open-webui/open-webui.git';
const REMOTE = 'upstream';

function git(args, opts = {}) {
	return execFileSync('git', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], ...opts }).trim();
}

function gitOk(args) {
	return spawnSync('git', args, { stdio: 'ignore' }).status === 0;
}

function die(msg, code = 2) {
	console.error(`upstream-sync: ${msg}`);
	process.exit(code);
}

function upstreamTags() {
	const out = git(['tag', '-l', 'upstream/v*', '--sort=-v:refname']);
	return out ? out.split('\n').filter((t) => /^upstream\/v\d+\.\d+\.\d+$/.test(t)) : [];
}

function ensureRemote() {
	const remotes = git(['remote']).split('\n');
	if (!remotes.includes(REMOTE)) {
		git(['remote', 'add', REMOTE, UPSTREAM_URL]);
		console.log(`added remote '${REMOTE}' -> ${UPSTREAM_URL}`);
	}
	// Upstream is read-only for this fork: make an accidental push impossible.
	git(['remote', 'set-url', '--push', REMOTE, 'DISABLED-read-only-upstream']);
	// Lets `merge=ours` in .gitattributes keep Studio branding on merges.
	git(['config', 'merge.ours.driver', 'true']);
}

function fetchUpstream() {
	ensureRemote();
	console.log('fetching upstream branches and tags (tags go to refs/tags/upstream/*)...');
	execFileSync('git', ['fetch', REMOTE, '--no-tags', '--prune', '+refs/heads/main:refs/remotes/upstream/main'], {
		stdio: 'inherit'
	});
	execFileSync('git', ['fetch', REMOTE, '--no-tags', '+refs/tags/*:refs/tags/upstream/*'], { stdio: 'inherit' });
	console.log(`upstream release tags available: ${upstreamTags().length}`);
}

function baseTag() {
	// Newest upstream release already merged into HEAD.
	for (const t of upstreamTags()) {
		if (gitOk(['merge-base', '--is-ancestor', `${t}^{commit}`, 'HEAD'])) return t;
	}
	return null;
}

function resolveTarget(arg) {
	const tags = upstreamTags();
	if (!tags.length) die("no upstream tags found; run 'fetch' first");
	if (!arg) return tags[0];
	const t = arg.startsWith('upstream/') ? arg : `upstream/${arg}`;
	if (!tags.includes(t)) die(`unknown upstream tag '${arg}' (try: ${tags.slice(0, 5).join(', ')})`);
	return t;
}

function status() {
	const base = baseTag();
	const latest = upstreamTags()[0];
	if (!base || !latest) die("no upstream history found; run 'fetch' first");
	const behind = git(['rev-list', '--count', `HEAD..${latest}^{commit}`]);
	const ours = git(['rev-list', '--count', '--no-merges', `${base}^{commit}..HEAD`]);
	const files = git(['diff', '--name-only', `${base}^{commit}`, 'HEAD']).split('\n').filter(Boolean);
	const areas = {};
	for (const f of files) {
		const key = f.split('/').slice(0, 2).join('/');
		areas[key] = (areas[key] || 0) + 1;
	}
	console.log(`based on upstream:     ${base.replace('upstream/', '')}`);
	console.log(`latest upstream:       ${latest.replace('upstream/', '')}  (${behind} upstream commits not merged yet)`);
	console.log(`studio-only commits:   ${ours}`);
	console.log(`files differing from base: ${files.length}`);
	for (const [k, v] of Object.entries(areas).sort((a, b) => b[1] - a[1]).slice(0, 15)) {
		console.log(`  ${String(v).padStart(4)}  ${k}`);
	}
	return { base, latest, behind: Number(behind) };
}

function preview(arg) {
	const target = resolveTarget(arg);
	// git merge-tree --write-tree performs the merge in memory only.
	const r = spawnSync('git', ['merge-tree', '--write-tree', '--name-only', '--no-messages', 'HEAD', `${target}^{commit}`], {
		encoding: 'utf8'
	});
	if (r.status !== 0 && r.status !== 1) die(`git merge-tree failed: ${r.stderr}`);
	const lines = r.stdout.trim().split('\n');
	const conflicts = lines.slice(1).filter(Boolean);
	console.log(`dry-run merge of ${target.replace('upstream/', '')} into HEAD: ${conflicts.length} conflicting file(s)`);
	for (const f of conflicts) console.log(`  CONFLICT  ${f}`);
	if (!conflicts.length) console.log('clean: `merge` would apply without manual resolution');
	return conflicts;
}

function merge(arg) {
	if (!arg) die('merge needs an explicit tag, e.g. `merge v0.13.5`');
	const target = resolveTarget(arg);
	if (git(['status', '--porcelain', '--untracked-files=no'])) die('working tree has uncommitted changes; commit or stash first');
	const name = target.replace('upstream/', '');
	const branch = `upstream-sync/${name}`;
	if (gitOk(['rev-parse', '--verify', '--quiet', `refs/heads/${branch}`])) die(`branch ${branch} already exists`);
	git(['switch', '-c', branch]);
	console.log(`on new branch ${branch}; merging upstream ${name}...`);
	const r = spawnSync('git', ['merge', '--no-ff', '--no-edit', '-m', `Merge upstream Open WebUI ${name}`, `${target}^{commit}`], {
		stdio: 'inherit'
	});
	if (r.status !== 0) {
		console.log('\nmerge stopped with conflicts. Resolve them, then:');
		console.log('  git add <files> && git commit');
		console.log('  npm ci && npm run build && node scripts/security-check.mjs');
		process.exit(1);
	}
	console.log('\nmerged cleanly. Next: npm ci && npm run build && node scripts/security-check.mjs');
	console.log('Nothing was pushed.');
}

const [cmd, arg] = process.argv.slice(2);
switch (cmd) {
	case 'fetch':
		fetchUpstream();
		break;
	case 'status':
		status();
		break;
	case 'preview':
		process.exit(preview(arg).length ? 1 : 0);
		break;
	case 'merge':
		merge(arg);
		break;
	default:
		console.log('usage: node scripts/upstream-sync.mjs <fetch|status|preview [TAG]|merge TAG>');
		process.exit(cmd ? 2 : 0);
}
