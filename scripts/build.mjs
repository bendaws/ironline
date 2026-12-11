#!/usr/bin/env node
// `npm run build`: build the app with `tauri build`, then move the installers into build/bundle.
//
// Everything a build makes lives under build/:
//   build/web               the Vite frontend (vite.config.ts build.outDir, tauri.conf.json frontendDist)
//   build/target            Cargo's target dir for src-tauri (src-tauri/.cargo/config.toml)
//   build/cl-rules-target   Cargo's target dir for the cl-rules wasm (scripts/build-rules-wasm.sh)
//   build/bundle            the finished installers (.app, .dmg, .msi, .deb, ...), moved here by this script
//
// Extra arguments go to `tauri build`, e.g. `npm run build -- --target aarch64-apple-darwin`.
// A build for another target triple lands in build/bundle/<triple>/.
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, renameSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const target = join(root, 'build', 'target');
const out = join(root, 'build', 'bundle');

const tauri = spawnSync('npx', ['tauri', 'build', ...process.argv.slice(2)], {
  cwd: root,
  stdio: 'inherit',
  shell: process.platform === 'win32',
});
if (tauri.status !== 0) process.exit(tauri.status ?? 1);

// Bundles are at build/target/{release,debug}/bundle, or build/target/<triple>/{release,debug}/bundle.
const found = [];
const look = (dir, sub) => {
  for (const profile of ['release', 'debug']) {
    const bundle = join(dir, profile, 'bundle');
    if (existsSync(bundle)) found.push({ bundle, dest: sub ? join(out, sub) : out });
  }
};
if (existsSync(target)) {
  look(target, '');
  for (const entry of readdirSync(target, { withFileTypes: true })) {
    if (entry.isDirectory() && entry.name.includes('-')) look(join(target, entry.name), entry.name);
  }
}

if (found.length === 0) {
  console.error('build: no bundle found under build/target');
  process.exit(1);
}

for (const { bundle, dest } of found) {
  mkdirSync(dest, { recursive: true });
  for (const format of readdirSync(bundle)) {
    const to = join(dest, format);
    rmSync(to, { recursive: true, force: true });
    renameSync(join(bundle, format), to);
    console.log(`build: ${format} -> ${to.slice(root.length + 1)}`);
  }
  rmSync(bundle, { recursive: true, force: true });
}
