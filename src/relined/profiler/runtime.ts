/**
 * Profiler runtime: owns the one Recorder, attaches it to the probes, and shows
 * the overlay. Loaded on demand by install.ts when Settings → Performance →
 * Profiler is turned on, so none of this is in the boot path otherwise.
 */
import { ipcInvoke } from '../bridge/electron-shim';
import { getRelinedSettings } from '../settings';
import { mountIsland, type Island } from '../../svelte/island.svelte';
import { probe } from './probe';
import { Recorder } from './recorder';
import { buildReport, type ProfileReport } from './report';
import Hud from './Hud.svelte';

let rec: Recorder | null = null;
let hud: Island<Record<string, never>> | null = null;
let hudHost: HTMLElement | null = null;
const subs = new Set<() => void>();
const notify = () => subs.forEach((f) => f());

export function recorder(): Recorder | null {
    return rec;
}

export function onProfilerChange(f: () => void): () => void {
    subs.add(f);
    return () => { subs.delete(f); };
}

export function startProfiler(): void {
    if (rec?.running) return;
    rec = new Recorder({ perf: () => ipcInvoke('relined:perf') });
    rec.start();
    probe.sink = rec;
    notify();
}

export function stopProfiler(): void {
    if (!rec) return;
    rec.stop();
    probe.sink = null;
    notify();
}

/** Start a fresh session (drops everything recorded so far). */
export function resetProfiler(): void {
    const wasRunning = rec?.running;
    stopProfiler();
    rec = null;
    if (wasRunning) startProfiler();
    notify();
}

export function setOverlay(show: boolean): void {
    if (show && !hud) {
        hudHost = document.createElement('div');
        hudHost.id = 'relined-profiler-hud';
        document.body.appendChild(hudHost);
        hud = mountIsland(Hud, hudHost, {});
    } else if (!show && hud) {
        hud.destroy();
        hudHost?.remove();
        hud = null;
        hudHost = null;
    }
}

export async function profileReport(): Promise<ProfileReport | null> {
    if (!rec) return null;
    const about = await ipcInvoke<{ version: string; tauri: string; os: string; arch: string }>('relined:about').catch(() => null);
    return buildReport(rec, {
        appVersion: import.meta.env.VITE_APP_VERSION,
        commit: import.meta.env.VITE_BUILD_COMMIT,
        os: about?.os,
        arch: about?.arch,
        tauri: about?.tauri,
        settings: { performance: getRelinedSettings().performance },
    });
}

/** Writes the report to the Downloads folder; resolves to the file's path. */
export async function exportProfile(): Promise<string | null> {
    const report = await profileReport();
    if (!report) return null;
    return ipcInvoke<string>('relined:profiler:save', JSON.stringify(report, null, 1));
}

export function revealProfile(path: string): void {
    void ipcInvoke('relined:profiler:reveal', path);
}

/** One terminal line (devlog) with the live numbers — for VITE_RELINED_PROFILE builds. */
export function logSummary(): void {
    const l = rec?.live();
    if (!l) return;
    const line = {
        t: Math.round(l.elapsedMs / 1000), fps: l.fps, p95: l.frameP95, jank: l.jankPct, stalls: l.stalls, worst: l.worstStall,
        input: l.inputP95, rssMB: l.memory?.rss ? Math.round(l.memory.rss / 1048576) : null, cpu: l.memory?.cpu ?? null, dom: l.memory?.domNodes ?? null,
        renders: l.topRenders.map((r) => `${r.key}:${r.p95}`), ipc: l.topIpc.map((r) => `${r.key}:${r.p95}x${r.count}`),
        hud: Boolean(document.getElementById('relined-profiler-hud')?.firstElementChild),
    };
    void ipcInvoke('relined:devlog', `[profiler] ${JSON.stringify(line)}`).catch(() => {});
}
