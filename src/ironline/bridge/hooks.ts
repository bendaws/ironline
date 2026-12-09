/**
 * Seams where Ironline (and its plugins) see message content. The bridge
 * wraps the E2EE methods of `window.electronAPI` once, at expose time; the
 * plugin host swaps in real implementations later. Plaintext never leaves the
 * renderer through these hooks unless a plugin holds `messages:read`.
 */
export type Kind = 'dm' | 'channel';

export const messageHooks: {
    /** Rewrite outgoing message JSON before it is encrypted. */
    transformOutgoing: (contentJson: string, kind: Kind) => Promise<string>;
    /** Observe decrypted message JSON (incoming and outgoing). */
    observe: (contentJson: string, kind: Kind, direction: 'in' | 'out') => void;
} = {
    transformOutgoing: async (json) => json,
    observe: () => {},
};

type AnyFn = (...args: unknown[]) => Promise<unknown>;

function safeObserve(json: unknown, kind: Kind, direction: 'in' | 'out'): void {
    if (typeof json !== 'string') return;
    try { messageHooks.observe(json, kind, direction); } catch (err) { console.error('[Ironline] message observer threw', err); }
}

/** Wrap the E2EE entry points of the exposed API. */
export function decorateApi(name: string, api: unknown): unknown {
    if (name !== 'electronAPI' || !api || typeof api !== 'object') return api;
    const a = { ...(api as Record<string, unknown>) };
    const wrapEncrypt = (key: string, kind: Kind) => {
        const orig = a[key] as AnyFn | undefined;
        if (typeof orig !== 'function') return;
        a[key] = async (contentJson: unknown, ...rest: unknown[]) => {
            let json = contentJson;
            if (typeof json === 'string') {
                try { json = await messageHooks.transformOutgoing(json, kind); } catch (err) { console.error('[Ironline] outgoing transform failed; sending unmodified', err); json = contentJson; }
                safeObserve(json, kind, 'out');
            }
            return orig(json, ...rest);
        };
    };
    wrapEncrypt('encryptMessage', 'dm');
    wrapEncrypt('encryptMessageV2', 'dm');
    wrapEncrypt('encryptChannelMessage', 'channel');
    const dm = a.decryptMessage as AnyFn | undefined;
    if (typeof dm === 'function') {
        a.decryptMessage = async (...args: unknown[]) => {
            const r = await dm(...args) as { contentJson?: string } | null;
            safeObserve(r?.contentJson, 'dm', 'in');
            return r;
        };
    }
    const ch = a.decryptChannelMessage as AnyFn | undefined;
    if (typeof ch === 'function') {
        a.decryptChannelMessage = async (...args: unknown[]) => {
            const r = await ch(...args);
            safeObserve(r, 'channel', 'in');
            return r;
        };
    }
    return a;
}
