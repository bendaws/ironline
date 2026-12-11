#!/usr/bin/env node
// Regenerate src-tauri/icons (from build-assets/relined-icon.svg).
//   build-assets/relined-icon.png        transparent background → Windows, Linux, window/tray icon
//   build-assets/relined-icon-macos.png  macOS rounded-square plate → icon.icns only
//
// macOS 26+ only shows an app icon as drawn when it fills the whole canvas: the
// system cuts its own rounded shape. An icon with a transparent margin and its
// own corners gets shrunk onto a plain grey tile. So the plate is cropped to its
// edges and its corners filled with the plate colour before making icon.icns.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { PNG } from 'pngjs';

const main = 'build-assets/relined-icon.png';
const mac = 'build-assets/relined-icon-macos.png';
if (!fs.existsSync(main)) throw new Error(`missing ${main}`);

const tauriIcon = (src, out) => execFileSync('npx', ['tauri', 'icon', src, '-o', out], { stdio: 'inherit' });

/** Crop the opaque plate to its bounds and paint it edge to edge in its own colour. */
function fullBleed(src, out) {
    const img = PNG.sync.read(fs.readFileSync(src));
    const { width: w, height: h, data } = img;
    const alpha = (x, y) => data[(y * w + x) * 4 + 3];
    const midY = h >> 1, midX = w >> 1;
    const solid = (a) => a > 250;
    let l = 0; while (l < w && !solid(alpha(l, midY))) l++;
    let r = w - 1; while (r > l && !solid(alpha(r, midY))) r--;
    let t = 0; while (t < h && !solid(alpha(midX, t))) t++;
    let b = h - 1; while (b > t && !solid(alpha(midX, b))) b--;
    const size = Math.min(r - l, b - t) + 1;
    if (size < 512) throw new Error(`${src}: could not find the icon plate`);
    // Plate colour: a little inside the left edge, where nothing is drawn on it.
    const pi = (midY * w + l + Math.round(size * 0.025)) * 4;
    const plate = [data[pi], data[pi + 1], data[pi + 2]];
    const outImg = new PNG({ width: size, height: size });
    for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) {
            const s = ((t + y) * w + (l + x)) * 4, d = (y * size + x) * 4, a = data[s + 3] / 255;
            for (let c = 0; c < 3; c++) outImg.data[d + c] = Math.round(data[s + c] * a + plate[c] * (1 - a));
            outImg.data[d + 3] = 255;
        }
    }
    fs.writeFileSync(out, PNG.sync.write(outImg));
}

tauriIcon(main, 'src-tauri/icons');
if (fs.existsSync(mac)) {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'relined-icns-'));
    const bleed = path.join(tmp, 'macos-full-bleed.png');
    fullBleed(mac, bleed);
    tauriIcon(bleed, path.join(tmp, 'out'));
    fs.copyFileSync(path.join(tmp, 'out', 'icon.icns'), 'src-tauri/icons/icon.icns');
    fs.rmSync(tmp, { recursive: true, force: true });
}
for (const d of ['src-tauri/icons/android', 'src-tauri/icons/ios']) fs.rmSync(d, { recursive: true, force: true });
console.log('icons regenerated');
