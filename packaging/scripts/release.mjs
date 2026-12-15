#!/usr/bin/env node
// Bump the package version, commit, tag, and push — cutting a release
// is then just `git tag` + the publish workflow. Usage:
//   npm run release                # patch bump (default)
//   npm run release -- minor       # minor bump
//   npm run release -- major       # major bump
//   npm run release -- 1.2.3       # set an explicit version
//   npm run release -- --dry-run   # print the plan, write nothing
import { readFileSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(path.dirname(path.dirname(fileURLToPath(import.meta.url))));
const args = process.argv.slice(2);
const dryRun = args.includes('--dry-run');
const kinds = args.filter((arg) => arg !== '--dry-run');
const kind = kinds[0] ?? 'patch';
const explicitVersion = /^\d+\.\d+\.\d+$/.test(kind) ? kind : null;

if (
    !explicitVersion &&
    (!['major', 'minor', 'patch'].includes(kind) || kinds.length > 1)
) {
    console.error('Usage: node scripts/release.mjs [major|minor|patch|X.Y.Z] [--dry-run]');
    process.exit(1);
}

function git(...commandArgs) {
    return execFileSync('git', commandArgs, { cwd: root, encoding: 'utf8' }).trim();
}

function fail(message) {
    console.error(`release: ${message}`);
    process.exit(1);
}

// --- current version from the [package] section of Cargo.toml ---
const cargoTomlPath = path.join(root, 'Cargo.toml');
const cargoToml = readFileSync(cargoTomlPath, 'utf8');
const lines = cargoToml.split('\n');
let inPackage = false;
let packageVersionIndex = -1;
let current = null;
for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (/^\[/.test(line)) {
        inPackage = line.trim() === '[package]';
        continue;
    }
    if (inPackage) {
        const match = line.match(/^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"/);
        if (match) {
            packageVersionIndex = i;
            current = match.slice(1).map(Number);
            break;
        }
    }
}
if (!current) fail('could not find [package] version in Cargo.toml');

const [major, minor, patch] = current;
const nextParts = explicitVersion
    ? explicitVersion.split('.').map(Number)
    : kind === 'major'
      ? [major + 1, 0, 0]
      : kind === 'minor'
        ? [major, minor + 1, 0]
        : [major, minor, patch + 1];
const next = nextParts.join('.');
if (explicitVersion && next === current.join('.')) {
    console.error(`release: version is already ${next}; nothing to do.`);
    process.exit(1);
}
const tag = `v${next}`;

console.log(
    `current: ${current.join('.')}  bump: ${explicitVersion ? `set ${next}` : kind}  next: ${next}  tag: ${tag}`,
);

if (dryRun) {
    console.log('dry run — no files changed, nothing committed, tagged, or pushed.');
    console.log('would update: Cargo.toml, Cargo.lock');
    console.log(`would commit: chore: release ${tag}`);
    console.log(`would push:   origin main ${tag}`);
    process.exit(0);
}

// --- guards ---
if (git('status', '--porcelain')) {
    fail('working tree is not clean; commit or stash your changes first.');
}
const branch = git('branch', '--show-current');
if (branch !== 'main') {
    fail(`refusing to release from branch "${branch}"; switch to main first.`);
}
let tagExistsLocal = true;
try {
    git('rev-parse', '--verify', '--quiet', `refs/tags/${tag}`);
} catch {
    tagExistsLocal = false;
}
if (tagExistsLocal) fail(`tag ${tag} already exists locally.`);
const remoteTag = git('ls-remote', '--tags', 'origin', `refs/tags/${tag}`);
if (remoteTag) fail(`tag ${tag} already exists on origin.`);

// --- bump Cargo.toml [package] version ---
lines[packageVersionIndex] = lines[packageVersionIndex].replace(
    /^\s*version\s*=\s*"[^"]+"/,
    `version = "${next}"`,
);
writeFileSync(cargoTomlPath, lines.join('\n'));

// --- bump the cv-rust entry in Cargo.lock ---
const lockPath = path.join(root, 'Cargo.lock');
const lockLines = readFileSync(lockPath, 'utf8').split('\n');
const nameIndex = lockLines.findIndex((line) => line.trim() === 'name = "cv-rust"');
if (nameIndex === -1) fail('could not find cv-rust entry in Cargo.lock');
let bumped = false;
for (let i = nameIndex + 1; i < Math.min(nameIndex + 4, lockLines.length); i++) {
    if (/^\s*version\s*=\s*"/.test(lockLines[i])) {
        lockLines[i] = lockLines[i].replace(/version\s*=\s*"[^"]+"/, `version = "${next}"`);
        bumped = true;
        break;
    }
}
if (!bumped) fail('could not find cv-rust version in Cargo.lock');
writeFileSync(lockPath, lockLines.join('\n'));

// --- commit, tag, push ---
execFileSync('git', ['add', 'Cargo.toml', 'Cargo.lock'], { cwd: root, stdio: 'inherit' });
execFileSync('git', ['commit', '-m', `chore: release ${tag}`], { cwd: root, stdio: 'inherit' });
execFileSync('git', ['tag', tag], { cwd: root, stdio: 'inherit' });
execFileSync('git', ['push', 'origin', 'main', tag], { cwd: root, stdio: 'inherit' });

console.log(`\nReleased ${tag}: version bump committed, tagged, and pushed.`);
console.log('Next: approve the `release` environment deployment in GitHub Actions when prompted.');


