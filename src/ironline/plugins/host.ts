/**
 * Plugin host: starts each enabled plugin in its own locked-down Web Worker
 * and brokers every call it makes, checking the permissions the user granted.
 * Storage, notifications and network are additionally re-checked in Rust.
 */
import runtimeSource from './worker-runtime.js?raw';
import { ipcInvoke } from '../bridge/electron-shim';
import { messageHooks, type Kind } from '../bridge/hooks';
import { getIronlineSettings, onIronlineSettings } from '../settings';
import { showToast } from './toast';

export interface PluginManifest {
    id: string; name: string; version: string; description: string; author: string;
    main: string; permissions: string[]; network: string[]; ironline?: string;
}
export interface PluginInfo {
    manifest: PluginManifest;
    state: { enabled: boolean; granted: string[]; grantedNetwork: string[] };
    dir: string;
    pendingPermissions: string[];
    pendingNetwork: string[];
    error: string | null;
}
export type SettingField =
    | { key: string; label: string; type: 'boolean'; default?: boolean; description?: string }
    | { key: string; label: string; type: 'string'; default?: string; description?: string; placeholder?: string }
    | { key: string; label: string; type: 'number'; default?: number; description?: string; min?: number; max?: number }
    | { key: string; label: string; type: 'select'; default?: string; description?: string; options: Array<{ value: string; label: string }> };

export type RunStatus = 'stopped' | 'starting' | 'running' | 'error';

interface Running {
    id: string;
    worker: Worker;
    url: string;
    permissions: Set<string>;
    subs: Set<'receive' | 'send' | 'transform'>;
    commands: Map<string, string>;
    css: Map<number, HTMLStyleElement>;
    settingsSchema: SettingField[] | null;
    pending: Map<number, { resolve: (v: string | null) => void; timer: number }>;
    seq: number;
}

const TRANSFORM_TIMEOUT_MS = 500;
const running = new Map<string, Running>();
const status = new Map<string, { status: RunStatus; error?: string }>();
let cssSeq = 0;

// ── tiny store for the settings UI (useSyncExternalStore) ─────────────────

let snapshot: { plugins: PluginInfo[]; status: Record<string, { status: RunStatus; error?: string }>; schemas: Record<string, SettingField[]> } =
    { plugins: [], status: {}, schemas: {} };
const listeners = new Set<() => void>();
function publish(plugins?: PluginInfo[]): void {
    const schemas: Record<string, SettingField[]> = {};
    for (const [id, r] of running) if (r.settingsSchema) schemas[id] = r.settingsSchema;
    snapshot = { plugins: plugins ?? snapshot.plugins, status: Object.fromEntries(status), schemas };
    listeners.forEach((l) => l());
}
export const pluginStore = {
    subscribe(l: () => void) { listeners.add(l); return () => { listeners.delete(l); }; },
    get: () => snapshot,
};

function setStatus(id: string, s: RunStatus, error?: string): void {
    status.set(id, error ? { status: s, error } : { status: s });
    publish();
}

// ── broker ────────────────────────────────────────────────────────────────

function need(r: Running, perm: string): void {
    if (!r.permissions.has(perm)) throw new Error(`permission '${perm}' was not granted to ${r.id}`);
}

async function broker(r: Running, method: string, args: unknown[]): Promise<unknown> {
    switch (method) {
        case 'log':
            console.info(`[plugin:${r.id}]`, ...(args as string[]));
            return null;
        case 'storage.get':
            return ipcInvoke('ironline:plugins:storage-get', r.id, args[0]);
        case 'storage.set':
            return ipcInvoke('ironline:plugins:storage-set', r.id, args[0], args[1]);
        case 'subscribe': {
            const what = args[0] as 'receive' | 'send' | 'transform';
            need(r, what === 'transform' ? 'messages:transform' : 'messages:read');
            r.subs.add(what);
            return null;
        }
        case 'commands.register': {
            need(r, 'ui:commands');
            const name = String(args[0]).toLowerCase();
            if (!/^[a-z0-9][a-z0-9_-]{0,31}$/.test(name)) throw new Error('command names are 1–32 chars of a-z, 0-9, _ or -');
            const owner = [...running.values()].find((o) => o !== r && o.commands.has(name));
            if (owner) throw new Error(`/${name} is already registered by ${owner.id}`);
            r.commands.set(name, String(args[1] ?? ''));
            return null;
        }
        case 'ui.addCss': {
            need(r, 'ui:css');
            const el = document.createElement('style');
            el.dataset.ironlinePlugin = r.id;
            el.textContent = String(args[0]);
            document.head.appendChild(el);
            const id = ++cssSeq;
            r.css.set(id, el);
            return id;
        }
        case 'ui.removeCss': {
            need(r, 'ui:css');
            const el = r.css.get(Number(args[0]));
            el?.remove();
            r.css.delete(Number(args[0]));
            return null;
        }
        case 'ui.toast':
            need(r, 'ui:toast');
            showToast(String(args[0]).slice(0, 500), args[1] === 'error' ? 'error' : args[1] === 'success' ? 'success' : 'info', r.id);
            return null;
        case 'settings.define': {
            need(r, 'ui:settings');
            r.settingsSchema = validateSchema(args[0]);
            publish();
            return null;
        }
        case 'settings.get': {
            need(r, 'ui:settings');
            return pluginSettingValues(r.id, r.settingsSchema);
        }
        case 'notify':
            return ipcInvoke('ironline:plugins:notify', r.id, args[0], args[1]);
        case 'net.fetch':
            return ipcInvoke('ironline:plugins:fetch', r.id, args[1] ?? {}, args[0]);
        default:
            throw new Error(`unknown API ${method}`);
    }
}

function validateSchema(raw: unknown): SettingField[] {
    if (!Array.isArray(raw) || raw.length > 50) throw new Error('settings schema must be an array of at most 50 fields');
    return raw.map((f) => {
        if (!f || typeof f !== 'object') throw new Error('bad settings field');
        const o = f as Record<string, unknown>;
        if (typeof o.key !== 'string' || !/^[A-Za-z0-9_.-]{1,64}$/.test(o.key)) throw new Error('settings field needs a key');
        if (typeof o.label !== 'string') throw new Error(`settings field ${o.key} needs a label`);
        if (!['boolean', 'string', 'number', 'select'].includes(o.type as string)) throw new Error(`settings field ${o.key} has a bad type`);
        if (o.type === 'select' && !Array.isArray(o.options)) throw new Error(`select field ${o.key} needs options`);
        return o as unknown as SettingField;
    });
}

export async function pluginSettingValues(id: string, schema: SettingField[] | null): Promise<Record<string, unknown>> {
    const raw = await ipcInvoke<string | null>('ironline:plugins:settings-get', id);
    const saved = raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
    const out: Record<string, unknown> = {};
    for (const f of schema ?? []) out[f.key] = f.key in saved ? saved[f.key] : f.default ?? null;
    return out;
}

export async function setPluginSetting(id: string, key: string, value: unknown): Promise<void> {
    const r = running.get(id);
    const values = await pluginSettingValues(id, r?.settingsSchema ?? null);
    values[key] = value;
    await ipcInvoke('ironline:plugins:settings-set', id, JSON.stringify(values));
    r?.worker.postMessage({ t: 'event', name: 'settings', payload: values });
}

// ── lifecycle ─────────────────────────────────────────────────────────────

function workerSource(manifest: PluginManifest, permissions: string[], code: string): string {
    // The plugin's code is part of the worker script (no eval), wrapped so a
    // throw is reported instead of silently killing the worker.
    return `${runtimeSource}
__ironlineInit(${JSON.stringify(manifest)}, ${JSON.stringify(permissions)});
try {
(function () {
${code}
})();
__ironlineDone();
} catch (e) { __ironlineDone(e); }
//# sourceURL=ironline-plugin://${manifest.id}/${manifest.main}
`;
}

async function startPlugin(id: string): Promise<void> {
    if (running.has(id)) return;
    setStatus(id, 'starting');
    let loaded: { manifest: PluginManifest; code: string; permissions: string[]; network: string[] };
    try {
        loaded = await ipcInvoke('ironline:plugins:load', id);
    } catch (err) {
        setStatus(id, 'error', String((err as Error).message ?? err));
        return;
    }
    const url = URL.createObjectURL(new Blob([workerSource(loaded.manifest, loaded.permissions, loaded.code)], { type: 'text/javascript' }));
    const worker = new Worker(url, { name: `ironline-plugin:${id}` });
    const r: Running = {
        id, worker, url, permissions: new Set(loaded.permissions), subs: new Set(), commands: new Map(),
        css: new Map(), settingsSchema: null, pending: new Map(), seq: 0,
    };
    running.set(id, r);
    worker.onmessage = (ev: MessageEvent) => {
        const m = ev.data as Record<string, unknown>;
        if (!m || typeof m !== 'object') return;
        if (m.t === 'call') {
            broker(r, String(m.method), Array.isArray(m.args) ? m.args : [])
                .then((value) => worker.postMessage({ t: 'result', id: m.id, value: value ?? null }))
                .catch((e) => worker.postMessage({ t: 'result', id: m.id, error: String((e as Error).message ?? e) }));
        } else if (m.t === 'ready') {
            setStatus(id, 'running');
        } else if (m.t === 'error') {
            setStatus(id, 'error', String(m.message));
        } else if (m.t === 'transformed' || m.t === 'commanded') {
            const p = r.pending.get(Number(m.id));
            if (!p) return;
            r.pending.delete(Number(m.id));
            clearTimeout(p.timer);
            if (m.error) console.warn(`[plugin:${id}] ${m.t === 'commanded' ? 'command' : 'transform'} failed: ${m.error}`);
            p.resolve(typeof m.text === 'string' ? m.text : null);
        }
    };
    worker.onerror = (e) => setStatus(id, 'error', e.message || 'worker crashed');
}

export function stopPlugin(id: string): void {
    const r = running.get(id);
    if (!r) return;
    running.delete(id);
    try { r.worker.postMessage({ t: 'event', name: 'unload' }); } catch { /* gone */ }
    setTimeout(() => r.worker.terminate(), 150);
    URL.revokeObjectURL(r.url);
    r.css.forEach((el) => el.remove());
    r.pending.forEach((p) => { clearTimeout(p.timer); p.resolve(null); });
    setStatus(id, 'stopped');
}

function ask(r: Running, msg: Record<string, unknown>): Promise<string | null> {
    return new Promise((resolve) => {
        const id = ++r.seq;
        const timer = window.setTimeout(() => {
            r.pending.delete(id);
            console.warn(`[plugin:${r.id}] took longer than ${TRANSFORM_TIMEOUT_MS} ms — skipped`);
            resolve(null);
        }, TRANSFORM_TIMEOUT_MS);
        r.pending.set(id, { resolve, timer });
        r.worker.postMessage({ ...msg, id });
    });
}

/** Only user chat messages are exposed to plugins — never key shares or control messages. */
function asTextMessage(json: string): Record<string, unknown> | null {
    if (json.length > 64 * 1024 || !json.includes('"text"')) return null;
    try {
        const v = JSON.parse(json);
        return v && typeof v === 'object' && v.type === 'text' && typeof v.text === 'string' ? v : null;
    } catch { return null; }
}

function installHooks(): void {
    messageHooks.transformOutgoing = async (json: string, kind: Kind) => {
        const msg = asTextMessage(json);
        if (!msg || running.size === 0) return json;
        let text = msg.text as string;
        const cmd = /^\/([a-z0-9][a-z0-9_-]{0,31})(?:\s+([\s\S]*))?$/i.exec(text);
        if (cmd) {
            const owner = [...running.values()].find((r) => r.commands.has(cmd[1].toLowerCase()));
            if (owner) {
                const out = await ask(owner, { t: 'command', name: cmd[1].toLowerCase(), args: cmd[2] ?? '', kind });
                if (out !== null) text = out;
            }
        }
        for (const r of running.values()) {
            if (!r.subs.has('transform')) continue;
            const out = await ask(r, { t: 'transform', payload: { text, kind } });
            if (out !== null) text = out.slice(0, 16_000);
        }
        return text === msg.text ? json : JSON.stringify({ ...msg, text });
    };
    messageHooks.observe = (json: string, kind: Kind, direction: 'in' | 'out') => {
        const sub = direction === 'in' ? 'receive' : 'send';
        let msg: Record<string, unknown> | null | undefined;
        for (const r of running.values()) {
            if (!r.subs.has(sub)) continue;
            if (msg === undefined) msg = asTextMessage(json);
            if (!msg) return;
            r.worker.postMessage({ t: 'event', name: sub, payload: { text: msg.text, kind } });
        }
    };
}

export async function refreshPlugins(): Promise<PluginInfo[]> {
    const list = await ipcInvoke<PluginInfo[]>('ironline:plugins:list').catch(() => [] as PluginInfo[]);
    publish(list ?? []);
    return list ?? [];
}

export async function syncPlugins(): Promise<void> {
    const list = await refreshPlugins();
    const safeMode = Boolean((getIronlineSettings().plugins as { safeMode?: boolean } | undefined)?.safeMode);
    const want = new Set(safeMode ? [] : list.filter((p) => p.state.enabled && !p.error).map((p) => p.manifest.id));
    for (const id of [...running.keys()]) if (!want.has(id)) stopPlugin(id);
    for (const id of want) await startPlugin(id);
}

export async function reloadPlugin(id: string): Promise<void> {
    stopPlugin(id);
    await syncPlugins();
}

export function startPluginHost(): void {
    installHooks();
    void syncPlugins();
    onIronlineSettings(() => { void syncPlugins(); });
}
