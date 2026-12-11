/**
 * Turns the profiler on and off with its settings (Settings → Performance →
 * Profiler). Imported at boot; costs one settings subscription until the
 * profiler is enabled, then loads runtime.ts.
 */
import { getRelinedSettings, onRelinedSettings, type RelinedSettings } from '../settings';

type Runtime = typeof import('./runtime');
let runtime: Promise<Runtime> | null = null;
const load = () => (runtime ??= import('./runtime'));

/**
 * Build flag: `VITE_RELINED_PROFILE=1` records from the first frame whatever
 * the setting says, and (with the devlog on, see README) prints a one-line
 * summary to the terminal every 10 s.
 */
const FORCED = import.meta.env.VITE_RELINED_PROFILE === '1';
let forcedLog: ReturnType<typeof setInterval> | null = null;

function apply(s: RelinedSettings): void {
    const on = FORCED || Boolean(s.developer?.profiler);
    const overlay = on && s.developer?.profilerOverlay !== false;
    if (!on && !runtime) return;
    void load().then((r) => {
        if (on) r.startProfiler();
        else r.stopProfiler();
        if (FORCED && !forcedLog) forcedLog = setInterval(() => r.logSummary(), 10_000);
        r.setOverlay(overlay);
    });
}

export function installProfiler(): void {
    apply(getRelinedSettings());
    onRelinedSettings(apply);
}

export { load as loadProfilerRuntime };
