/** Relined's own settings (Settings → Relined). Stored encrypted in Rust. */
import { ipcInvoke, ipcRenderer } from './bridge/electron-shim';

export interface RelinedSettings {
    closeToTray: boolean;
    notifications: { enabled: boolean };
    performance: { backgroundThrottling: boolean; reduceMotion: boolean; lazyMedia: boolean; spellcheck: boolean };
    plugins: { safeMode: boolean };
    developer: { devtools: boolean; profiler: boolean; profilerOverlay: boolean };
    [k: string]: unknown;
}

let current = (window.__RELINED_BOOT__?.settings ?? {}) as RelinedSettings;
const subs = new Set<(s: RelinedSettings) => void>();

ipcRenderer.on('relined:settings-changed', (_e, s) => {
    current = s as RelinedSettings;
    subs.forEach((f) => f(current));
});

export function getRelinedSettings(): RelinedSettings {
    return current;
}

export function onRelinedSettings(f: (s: RelinedSettings) => void): () => void {
    subs.add(f);
    return () => { subs.delete(f); };
}

/** Deep-partial patch; unknown keys are ignored by the backend. */
export async function updateRelinedSettings(patch: Record<string, unknown>): Promise<RelinedSettings> {
    current = await ipcInvoke<RelinedSettings>('relined:settings:set', patch);
    subs.forEach((f) => f(current));
    return current;
}

export const relinedSettingsStore = {
    subscribe: (l: () => void) => onRelinedSettings(() => l()),
    get: () => current,
};
