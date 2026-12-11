/**
 * The Electron renderer APIs that upstream's preload uses, re-implemented on
 * Tauri. Upstream `electron/preload.ts` runs unchanged on top of this (see
 * scripts/gen-bridge.mjs), so the UI keeps the exact `window.electronAPI`
 * contract while every call lands in the Rust dispatcher (src-tauri/src/ipc.rs).
 *
 * Performance notes
 *  - Binary arguments go as a raw request body instead of a JSON number array
 *    (Electron's structured clone was cheap; Tauri's JSON is not).
 *  - Event listeners share one Tauri subscription per channel.
 */
import { invoke } from '@tauri-apps/api/core';
import { probe } from '../profiler/probe';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { decorateApi } from './hooks';

declare global {
    interface Window {
        __RELINED_BOOT__?: {
            platform: 'mac' | 'windows' | 'linux';
            macOSMajor: number | null;
            theme: unknown;
            settings: Record<string, unknown>;
            version: string;
        };
    }
}

const boot = window.__RELINED_BOOT__;
const isTauri = typeof (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ !== 'undefined';

// ── process ────────────────────────────────────────────────────────────────

const nodePlatform = boot?.platform === 'mac' ? 'darwin' : boot?.platform === 'windows' ? 'win32' : 'linux';
export const process = {
    platform: nodePlatform,
    env: {} as Record<string, string | undefined>,
    getSystemVersion: () => (boot?.macOSMajor ? `${boot.macOSMajor}.0.0` : '0.0.0'),
};

// ── Results for channels Relined has not ported (yet) ─────────────────────
// The UI calls some of these during boot; a safe "feature absent" value keeps
// it on its existing fallback path instead of surfacing an error.
const UNPORTED_DEFAULTS: Record<string, unknown> = {
    'audio:is-capture-supported': false,
    'audio:list-apps': [],
    'audio:output-facts': null,
    'audio-engine:available': { available: false, reason: 'unsupported' },
    'native-share:available': false,
    'desktop-capturer-get-sources': [],
    'display:get-refresh-rates': [],
    'game:get-current': null,
    'game:get-processes': [],
    'game:get-current-art': null,
    'media:now-playing': null,
    'media:music-playing': false,
    'updater:get-state': { phase: 'idle' },
    'updater:get-channel': 'stable',
    'staging-lock:status': { locked: false },
    'gdrive:auth-status': { connected: false },
    'discord-import:status': { phase: 'idle' },
    'diag:get-pending-crashes': [],
    'diag:get-suppressed-unclean': [],
    'perf:get-log': [],
    'perf:get-process-cpu': null,
    'hold-key:check': { ok: false },
    'hold-key:diagnostics': null,
    'screen-capture:get-access-status': 'granted',
    'near:nearProbe': { available: false },
    'near:nearGetState': null,
    'storage-location:get': null,
    'linux:nvidia-vaapi-status': null,
    'linux:video-encode-driver-status': null,
};

const warned = new Set<string>();
function unported(channel: string): unknown {
    if (!warned.has(channel)) {
        warned.add(channel);
        console.info(`[Relined] '${channel}' is not available in this build; using the "feature absent" path.`);
    }
    return Object.prototype.hasOwnProperty.call(UNPORTED_DEFAULTS, channel) ? structuredClone(UNPORTED_DEFAULTS[channel]) : null;
}

/** Channels whose Electron handler returned an ArrayBuffer (the rest returned Buffer → Uint8Array). */
const ARRAYBUFFER_RESULTS = new Set(['fs:read-file', 'backup:read-range']);

function isBinary(v: unknown): v is Uint8Array | ArrayBuffer {
    return v instanceof Uint8Array || v instanceof ArrayBuffer;
}

function toBytes(v: Uint8Array | ArrayBuffer): Uint8Array {
    return v instanceof Uint8Array ? v : new Uint8Array(v);
}

function remoteError(channel: string, err: unknown): Error {
    const msg = typeof err === 'string' ? err : err instanceof Error ? err.message : String(err);
    // Same shape as Electron's rejection, so upstream's `message.includes('[E2EE:…]')` checks still work.
    return new Error(`Error invoking remote method '${channel}': Error: ${msg}`);
}

async function rawInvoke(channel: string, args: unknown[], bytes: Uint8Array, binIndex: number): Promise<unknown> {
    const placeholder = args.slice();
    placeholder[binIndex] = null;
    return invoke('ipc_invoke', bytes, {
        headers: {
            'x-relined-channel': channel,
            'x-relined-args': encodeURIComponent(JSON.stringify(placeholder)),
            'x-relined-bin-index': String(binIndex),
        },
    });
}

// securekv:* carry many small buffers per call; pack them into one frame.
async function secureKvOpen(records: Array<{ k: string; o: string | null; b: Uint8Array }>) {
    const total = records.reduce((n, r) => n + r.b.byteLength, 0);
    const blob = new Uint8Array(total);
    let off = 0;
    const meta = records.map((r) => {
        blob.set(r.b, off);
        off += r.b.byteLength;
        return { k: r.k, o: r.o, len: r.b.byteLength };
    });
    return rawInvoke('securekv:open', [meta, null], blob, 1);
}

async function secureKvSeal(records: Array<{ k: string; o: string | null; v: string }>) {
    const res = await invoke<unknown>('ipc_invoke', { channel: 'securekv:seal', args: [records] });
    if (Array.isArray(res)) return res; // locked: [{k, b: null}]
    const buf = new Uint8Array(res as ArrayBuffer);
    const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
    const dec = new TextDecoder();
    const out: Array<{ k: string; b: Uint8Array }> = [];
    let p = 0;
    while (p < buf.byteLength) {
        const kl = view.getUint32(p, true); p += 4;
        const k = dec.decode(buf.subarray(p, p + kl)); p += kl;
        const bl = view.getUint32(p, true); p += 4;
        out.push({ k, b: buf.slice(p, p + bl) }); p += bl;
    }
    return out;
}

/** Invoke a channel. Exported for Relined's own UI code. */
export async function ipcInvoke<T = unknown>(channel: string, ...args: unknown[]): Promise<T> {
    if (!isTauri) return unported(channel) as T;
    // Profiler (Settings → Performance): round-trip time per channel, only while it is on.
    const sink = probe.sink;
    if (!sink) return invokeChannel<T>(channel, args);
    const t0 = performance.now();
    try {
        const res = await invokeChannel<T>(channel, args);
        sink.ipc(channel, performance.now() - t0, true);
        return res;
    } catch (e) {
        sink.ipc(channel, performance.now() - t0, false);
        throw e;
    }
}

async function invokeChannel<T>(channel: string, args: unknown[]): Promise<T> {
    try {
        let res: unknown;
        if (channel === 'securekv:open') res = await secureKvOpen(args[0] as never);
        else if (channel === 'securekv:seal') res = await secureKvSeal(args[0] as never);
        else {
            const binIndex = args.findIndex(isBinary);
            res = binIndex >= 0
                ? await rawInvoke(channel, args, toBytes(args[binIndex] as Uint8Array), binIndex)
                : await invoke('ipc_invoke', { channel, args: args.map((a) => (a === undefined ? null : a)) });
        }
        if (res instanceof ArrayBuffer) return (ARRAYBUFFER_RESULTS.has(channel) ? res : new Uint8Array(res)) as T;
        return res as T;
    } catch (err) {
        if (err === 'RELINED_UNPORTED') return unported(channel) as T;
        throw remoteError(channel, err);
    }
}

// ── ipcRenderer ────────────────────────────────────────────────────────────

type Listener = (event: { sender: null; ports: MessagePort[] }, ...args: unknown[]) => void;
const listeners = new Map<string, Set<Listener>>();
const subscriptions = new Map<string, Promise<UnlistenFn>>();

function subscribe(channel: string): void {
    if (subscriptions.has(channel) || !isTauri) return;
    subscriptions.set(channel, listen<unknown>(channel, (e) => {
        const args = Array.isArray(e.payload) ? e.payload : [e.payload];
        for (const l of [...(listeners.get(channel) ?? [])]) {
            try { l({ sender: null, ports: [] }, ...args); } catch (err) { console.error(`[ipc] listener for ${channel} threw`, err); }
        }
    }));
}

function unsubscribeIfIdle(channel: string): void {
    if ((listeners.get(channel)?.size ?? 0) > 0) return;
    listeners.delete(channel);
    const sub = subscriptions.get(channel);
    subscriptions.delete(channel);
    sub?.then((un) => un()).catch(() => {});
}

/** Deliver an event to renderer listeners from JS (used by Relined itself). */
export function emitLocal(channel: string, ...args: unknown[]): void {
    for (const l of [...(listeners.get(channel) ?? [])]) l({ sender: null, ports: [] }, ...args);
}

export const ipcRenderer = {
    invoke: ipcInvoke,
    send(channel: string, ...args: unknown[]): void {
        if (!isTauri) return;
        invoke('ipc_send', { channel, args: args.map((a) => (a === undefined ? null : a)) }).catch(() => {});
    },
    sendSync(channel: string): unknown {
        if (channel === 'theme:get-sync') return boot?.theme ?? null;
        console.warn(`[Relined] sendSync('${channel}') is not supported`);
        return null;
    },
    on(channel: string, listener: Listener) {
        let set = listeners.get(channel);
        if (!set) listeners.set(channel, (set = new Set()));
        set.add(listener);
        subscribe(channel);
        return ipcRenderer;
    },
    once(channel: string, listener: Listener) {
        const wrapped: Listener = (e, ...a) => { ipcRenderer.removeListener(channel, wrapped); listener(e, ...a); };
        return ipcRenderer.on(channel, wrapped);
    },
    removeListener(channel: string, listener: Listener) {
        listeners.get(channel)?.delete(listener);
        unsubscribeIfIdle(channel);
        return ipcRenderer;
    },
    off(channel: string, listener: Listener) {
        return ipcRenderer.removeListener(channel, listener);
    },
    removeAllListeners(channel: string) {
        listeners.get(channel)?.clear();
        unsubscribeIfIdle(channel);
        return ipcRenderer;
    },
};

// ── contextBridge / webUtils / sharedTexture ───────────────────────────────

export const contextBridge = {
    exposeInMainWorld(name: string, api: unknown): void {
        Object.defineProperty(window, name, { value: Object.freeze(decorateApi(name, api)), configurable: false, enumerable: true, writable: false });
    },
};

/** Webviews never expose a File's disk path; the UI falls back to streaming it. */
export const webUtils = { getPathForFile: (_file: File): string => '' };

/** No shared-texture HDR frames in a webview. */
export const sharedTexture: undefined = undefined;
