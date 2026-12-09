/** Ironline's own settings (Settings → Ironline). Stored encrypted in Rust. */
import { ipcInvoke, ipcRenderer } from './bridge/electron-shim';

export interface IronlineSettings {
    closeToTray: boolean;
    notifications: { enabled: boolean };
    performance: { backgroundThrottling: boolean; reduceMotion: boolean; lazyMedia: boolean; spellcheck: boolean };
    plugins: { safeMode: boolean };
    developer: { devtools: boolean };
    [k: string]: unknown;
}

let current = (window.__IRONLINE_BOOT__?.settings ?? {}) as IronlineSettings;
const subs = new Set<(s: IronlineSettings) => void>();

ipcRenderer.on('ironline:settings-changed', (_e, s) => {
    current = s as IronlineSettings;
    subs.forEach((f) => f(current));
});

export function getIronlineSettings(): IronlineSettings {
    return current;
}

export function onIronlineSettings(f: (s: IronlineSettings) => void): () => void {
    subs.add(f);
    return () => { subs.delete(f); };
}

/** Deep-partial patch; unknown keys are ignored by the backend. */
export async function updateIronlineSettings(patch: Record<string, unknown>): Promise<IronlineSettings> {
    current = await ipcInvoke<IronlineSettings>('ironline:settings:set', patch);
    subs.forEach((f) => f(current));
    return current;
}

export const ironlineSettingsStore = {
    subscribe: (l: () => void) => onIronlineSettings(() => l()),
    get: () => current,
};
