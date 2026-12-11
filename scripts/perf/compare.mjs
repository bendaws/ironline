#!/usr/bin/env node
/**
 * Side-by-side resource comparison of two desktop apps on macOS (Relined vs
 * Cipherline Desktop), measured from outside the apps so both are judged the
 * same way.
 *
 *   node scripts/perf/compare.mjs run <path/to/App.app> [--label name] [--auto 60]
 *   node scripts/perf/compare.mjs report <run.json> <run.json> [...more runs]
 *
 * `run` launches the app through LaunchServices, samples every process it is
 * responsible for (sampler.c: the app, its helpers, and its WebKit/Chromium
 * processes) every 250 ms, and walks you through the same routine each time.
 * Results go to perf-results/<label>-<time>.json. `--auto <s>` skips the
 * routine: hands-off for <s> seconds from launch (one phase, `auto`), then quits.
 *
 * `report` prints a Markdown comparison. Several runs with the same label are
 * combined by median, so run each app 2–3 times, alternating.
 *
 * Both apps serve their UI from 127.0.0.1:42917, so only one can run at a time;
 * `run` refuses to start while that port is taken.
 */
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '../..');
const INTERVAL_MS = 250;
const IDLE_S = Number(process.env.PERF_IDLE_S) || 45;
const PORT = 42917;

const STEPS = [
    { id: 'startup', manual: 'Wait until the app is fully loaded (signed in, home screen with avatars shown). Press Enter the moment it is.' },
    { id: 'idle', auto: IDLE_S, text: `Hands off for ${IDLE_S} s: leave the app in front and don't touch anything.` },
    { id: 'chat', manual: 'Open your busiest DM or channel and scroll up through history for about 20 s. Press Enter when done.' },
    { id: 'switching', manual: 'Switch between 6–8 servers and channels, pausing a second on each. Press Enter when done.' },
    { id: 'media', manual: 'Open an image full screen and close it, then open and close the emoji picker. Press Enter when done.' },
    { id: 'settings', manual: 'Open Settings, click through 6–8 pages, then close Settings. Press Enter when done.' },
    { id: 'idle_after', auto: IDLE_S, text: `Hands off again for ${IDLE_S} s (memory after use).` },
];

const sh = (cmd, args) => execFileSync(cmd, args, { encoding: 'utf8' }).trim();
const tryRun = (cmd, args) => { try { return sh(cmd, args); } catch { return ''; } };

function sampler() {
    const src = path.join(here, 'sampler.c');
    const bin = path.join(root, 'node_modules/.cache/relined-perf/sampler');
    if (!fs.existsSync(bin) || fs.statSync(bin).mtimeMs < fs.statSync(src).mtimeMs) {
        fs.mkdirSync(path.dirname(bin), { recursive: true });
        sh('cc', ['-O2', src, '-framework', 'CoreGraphics', '-framework', 'CoreFoundation', '-o', bin]);
    }
    return bin;
}

function plist(app, key) {
    return tryRun('plutil', ['-extract', key, 'raw', '-o', '-', path.join(app, 'Contents/Info.plist')]);
}

const category = (p, mainPid) =>
    p.pid === mainPid ? 'main'
    : /WebContent|Renderer/i.test(p.name) ? 'renderer'
    : /GPU/i.test(p.name) ? 'gpu'
    : /Network/i.test(p.name) ? 'network'
    : 'other';
const CATS = ['main', 'renderer', 'gpu', 'network', 'other'];

async function run(appArg, label, autoS = 0) {
    if (process.platform !== 'darwin') throw new Error('macOS only');
    const app = path.resolve(appArg);
    const exe = plist(app, 'CFBundleExecutable');
    if (!exe) throw new Error(`not an app bundle: ${app}`);
    const exePath = path.join(app, 'Contents/MacOS', exe);
    const bundleId = plist(app, 'CFBundleIdentifier');
    const name = plist(app, 'CFBundleName') || exe;
    label ||= name.toLowerCase();

    const holder = tryRun('lsof', ['-nP', `-iTCP:${PORT}`, '-sTCP:LISTEN', '-Fc']).split('\n').find((l) => l.startsWith('c'));
    if (holder) throw new Error(`port ${PORT} is in use by "${holder.slice(1)}". Quit it first (only one of these apps can run at a time).`);
    if (tryRun('pgrep', ['-f', exePath])) throw new Error(`${name} is already running. Quit it first so the launch is measured.`);

    const bin = sampler();
    console.log(`\nMeasuring ${name} (${plist(app, 'CFBundleShortVersionString') || '?'}) — ${STEPS.length} steps, about 4 minutes.\n`);
    const launchedAt = Date.now();
    sh('open', ['-n', app]);
    let pid = 0;
    while (!pid && Date.now() - launchedAt < 20_000) {
        pid = Number(tryRun('pgrep', ['-n', '-f', exePath]).split('\n')[0]) || 0;
        if (!pid) await new Promise((r) => setTimeout(r, 20));
    }
    if (!pid) throw new Error('the app did not start within 20 s');
    const offset = Date.now() - launchedAt; // sampler t=0 is this long after launch

    const samples = [];
    const prev = new Map(); // pid -> {cpu, wk}
    let lastT = null;
    const proc = spawn(bin, [String(pid), String(INTERVAL_MS)], { stdio: ['ignore', 'pipe', 'inherit'] });
    readline.createInterface({ input: proc.stdout }).on('line', (line) => {
        let s;
        try { s = JSON.parse(line); } catch { return; }
        const t = s.t + offset;
        const dt = lastT == null ? null : (t - lastT) / 1000;
        const row = { t, windows: s.windows, procs: s.procs.length, fp: {}, cpu: {}, wk: 0 };
        for (const c of CATS) { row.fp[c] = 0; row.cpu[c] = 0; }
        for (const p of s.procs) {
            const c = category(p, pid);
            row.fp[c] += p.fp;
            const before = prev.get(p.pid);
            if (dt) {
                // A process born since the last sample: all its CPU time is new.
                row.cpu[c] += (p.cpu - (before?.cpu ?? 0)) / 1e9 / dt * 100;
                row.wk += (p.wk - (before?.wk ?? 0)) / dt;
            }
            prev.set(p.pid, { cpu: p.cpu, wk: p.wk });
        }
        for (const c of CATS) { row.fp[c] = Math.round(row.fp[c] / 1048576 * 10) / 10; row.cpu[c] = Math.round(row.cpu[c] * 10) / 10; }
        row.wk = Math.round(row.wk);
        lastT = t;
        if (dt) samples.push(row);
    });
    const exited = new Promise((r) => proc.on('exit', r));

    const marks = [];
    const now = () => Date.now() - launchedAt;
    if (autoS) {
        while (now() < autoS * 1000) await new Promise((r) => setTimeout(r, 100));
        marks.push({ id: 'auto', start: 0, end: now() });
    } else {
        await routine(marks, now);
    }

    console.log('Quitting the app…');
    tryRun('osascript', ['-e', `tell application id "${bundleId}" to quit`]);
    const quit = await Promise.race([exited.then(() => true), new Promise((r) => setTimeout(() => r(false), 10_000))]);
    if (!quit) { try { process.kill(pid, 'SIGTERM'); } catch { /* gone */ } await exited; }
    return finish({ app, name, label, bundleId, launchedAt, marks, samples });
}

/** The guided routine (STEPS): one mark per step. */
async function routine(marks, now) {
    // Enter presses are queued, so one pressed early (e.g. during a countdown)
    // is not lost; it answers the next question.
    const rl = readline.createInterface({ input: process.stdin });
    const lines = [];
    let waiting = null;
    const feed = () => { if (waiting && lines.length) { lines.shift(); const w = waiting; waiting = null; w(); } };
    rl.on('line', (l) => { lines.push(l); feed(); });
    rl.on('close', () => { lines.push('', '', '', '', '', '', ''); feed(); });
    const ask = (q) => new Promise((r) => { process.stdout.write(`${q}\n`); waiting = r; feed(); });
    for (const [i, step] of STEPS.entries()) {
        const start = i === 0 ? 0 : now();
        if (step.manual) {
            await ask(`[${i + 1}/${STEPS.length}] ${step.manual} `);
        } else {
            process.stdout.write(`[${i + 1}/${STEPS.length}] ${step.text} `);
            for (let left = step.auto; left > 0; left--) {
                process.stdout.write(`${left} `);
                await new Promise((r) => setTimeout(r, 1000));
            }
            process.stdout.write('\n');
        }
        marks.push({ id: step.id, start, end: now() });
    }
    rl.close();
}

function finish({ app, name, label, bundleId, launchedAt, marks, samples }) {
    const result = {
        schema: 'relined-compare/1',
        app: {
            name, label, version: plist(app, 'CFBundleShortVersionString'), bundleId, path: app,
            sizeMB: Math.round(Number(tryRun('du', ['-sk', app]).split(/\s/)[0]) / 1024),
        },
        machine: {
            model: tryRun('sysctl', ['-n', 'hw.model']),
            cpu: tryRun('sysctl', ['-n', 'machdep.cpu.brand_string']),
            cores: Number(tryRun('sysctl', ['-n', 'hw.ncpu'])),
            memGB: Math.round(Number(tryRun('sysctl', ['-n', 'hw.memsize'])) / 2 ** 30),
            macOS: tryRun('sw_vers', ['-productVersion']),
        },
        launchedAt: new Date(launchedAt).toISOString(),
        intervalMs: INTERVAL_MS,
        marks,
        summary: summarize(samples, marks),
        samples,
    };
    const dir = path.join(root, 'perf-results');
    fs.mkdirSync(dir, { recursive: true });
    const file = path.join(dir, `${label}-${result.launchedAt.replace(/[:.]/g, '-').slice(0, 19)}.json`);
    fs.writeFileSync(file, JSON.stringify(result, null, 1));
    console.log(`\nSaved ${path.relative(process.cwd(), file)}`);
    printSummary(result);
}

// ── analysis ────────────────────────────────────────────────────────────────

const total = (o) => Object.values(o).reduce((a, b) => a + b, 0);
const mean = (xs) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : 0);
const r1 = (x) => Math.round(x * 10) / 10;

function summarize(samples, marks) {
    const firstWindow = samples.find((s) => s.windows > 0)?.t ?? null;
    // CPU settled: first moment after the window appeared from which the next
    // 3 s average under 10 % of one core.
    let settled = null;
    for (let i = 0; i < samples.length && firstWindow != null; i++) {
        if (samples[i].t < firstWindow) continue;
        const win = samples.filter((s) => s.t >= samples[i].t && s.t < samples[i].t + 3000);
        if (win.length >= 8 && mean(win.map((s) => total(s.cpu))) < 10) { settled = samples[i].t; break; }
    }
    const phases = {};
    for (const m of marks) {
        const ss = samples.filter((s) => s.t >= m.start && s.t <= m.end);
        if (!ss.length) continue;
        const fp = ss.map((s) => total(s.fp));
        const cpu = ss.map((s) => total(s.cpu));
        phases[m.id] = {
            seconds: r1((m.end - m.start) / 1000),
            cpuMean: r1(mean(cpu)),
            cpuPeak: r1(Math.max(...cpu)),
            cpuSeconds: r1(mean(cpu) / 100 * (m.end - m.start) / 1000),
            memPeakMB: Math.round(Math.max(...fp)),
            memMeanMB: Math.round(mean(fp)),
            memEndMB: Math.round(fp[fp.length - 1]),
            wakeupsPerSec: Math.round(mean(ss.map((s) => s.wk))),
            processes: Math.max(...ss.map((s) => s.procs)),
            byProcess: Object.fromEntries(CATS.map((c) => [c, {
                cpuMean: r1(mean(ss.map((s) => s.cpu[c]))),
                memPeakMB: Math.round(Math.max(...ss.map((s) => s.fp[c]))),
            }])),
        };
    }
    return { firstWindowMs: firstWindow, readyMs: marks[0]?.id === 'startup' ? marks[0].end : null, cpuSettledMs: settled, phases };
}

function printSummary(r) {
    const s = r.summary;
    console.log(`\n${r.app.name}: window ${s.firstWindowMs} ms, ready ${s.readyMs} ms (your Enter), CPU settled ${s.cpuSettledMs ?? 'never'} ms`);
    for (const [id, p] of Object.entries(s.phases)) {
        console.log(`  ${id.padEnd(11)} cpu ${String(p.cpuMean).padStart(5)} % (peak ${p.cpuPeak})  mem peak ${p.memPeakMB} MB  end ${p.memEndMB} MB  wakeups ${p.wakeupsPerSec}/s`);
    }
}

// ── report ──────────────────────────────────────────────────────────────────

const median = (xs) => {
    const v = xs.filter((x) => x != null && Number.isFinite(x)).sort((a, b) => a - b);
    if (!v.length) return null;
    return v.length % 2 ? v[v.length >> 1] : (v[v.length / 2 - 1] + v[v.length / 2]) / 2;
};

function report(files) {
    const runs = files.map((f) => JSON.parse(fs.readFileSync(f, 'utf8')));
    const groups = new Map();
    for (const r of runs) groups.set(r.app.label, [...(groups.get(r.app.label) ?? []), r]);
    const labels = [...groups.keys()];
    const metric = (fn) => labels.map((l) => median(groups.get(l).map(fn)));
    const rows = [];
    const add = (name, fn, lowerIsBetter = true, unit = '') => {
        const vals = metric(fn);
        let note = '';
        if (vals.length === 2 && vals[0] && vals[1] != null) {
            const pct = Math.round((vals[1] / vals[0] - 1) * 100);
            const better = lowerIsBetter ? vals[1] < vals[0] : vals[1] > vals[0];
            note = Math.abs(pct) <= 5 ? '≈ same' : `${pct > 0 ? '+' : ''}${pct}% ${better ? '✓ better' : '✗ worse'}`;
        }
        rows.push([name, ...vals.map((v) => (v == null ? '–' : `${r1(v)}${unit}`)), note]);
    };
    add('App size', (r) => r.app.sizeMB, true, ' MB');
    add('First window', (r) => r.summary.firstWindowMs, true, ' ms');
    add('Ready (your Enter)', (r) => r.summary.readyMs, true, ' ms');
    add('CPU settled', (r) => r.summary.cpuSettledMs, true, ' ms');
    const auto = runs.every((r) => r.summary.phases.auto);
    if (auto) {
        add('Memory peak', (r) => r.summary.phases.auto.memPeakMB, true, ' MB');
        add('Memory mean', (r) => r.summary.phases.auto.memMeanMB, true, ' MB');
        add('CPU mean', (r) => r.summary.phases.auto.cpuMean, true, ' %');
        add('Wakeups', (r) => r.summary.phases.auto.wakeupsPerSec, true, '/s');
        add('Processes', (r) => r.summary.phases.auto.processes, true);
    }
    for (const id of auto ? [] : STEPS.map((s) => s.id)) {
        add(`${id}: CPU mean`, (r) => r.summary.phases[id]?.cpuMean, true, ' %');
        add(`${id}: memory peak`, (r) => r.summary.phases[id]?.memPeakMB, true, ' MB');
        if (id.startsWith('idle')) add(`${id}: wakeups`, (r) => r.summary.phases[id]?.wakeupsPerSec, true, '/s');
    }
    if (!auto) {
    add('idle_after: memory, renderer', (r) => r.summary.phases.idle_after?.byProcess.renderer.memPeakMB, true, ' MB');
    add('idle_after: memory, main', (r) => r.summary.phases.idle_after?.byProcess.main.memPeakMB, true, ' MB');
    add('idle_after: memory, GPU', (r) => r.summary.phases.idle_after?.byProcess.gpu.memPeakMB, true, ' MB');
    add('Processes', (r) => Math.max(...Object.values(r.summary.phases).map((p) => p.processes)), true);
    }

    const head = ['Metric', ...labels.map((l) => `${l} (${groups.get(l).length} run${groups.get(l).length > 1 ? 's' : ''})`), labels.length === 2 ? `${labels[1]} vs ${labels[0]}` : ''];
    const out = [
        `| ${head.join(' | ')} |`,
        `|${head.map(() => '---').join('|')}|`,
        ...rows.map((r) => `| ${r.join(' | ')} |`),
        '',
        `Machine: ${runs[0].machine.cpu}, ${runs[0].machine.memGB} GB, macOS ${runs[0].machine.macOS}. Medians across runs. CPU % is of one core. Memory is Activity Monitor's "Memory" (phys_footprint), summed over every process the app owns.`,
    ];
    console.log(out.join('\n'));
}

const [cmd, ...rest] = process.argv.slice(2);
try {
    if (cmd === 'run' && rest[0]) {
        const opt = (k) => { const i = rest.indexOf(k); return i >= 0 ? rest[i + 1] : undefined; };
        await run(rest[0], opt('--label'), Number(opt('--auto')) || 0);
    } else if (cmd === 'report' && rest.length) {
        report(rest);
    } else {
        console.log('usage:\n  node scripts/perf/compare.mjs run <App.app> [--label name]\n  node scripts/perf/compare.mjs report <run.json>...');
        process.exitCode = 2;
    }
} catch (e) {
    console.error(`error: ${e.message}`);
    process.exitCode = 1;
}
