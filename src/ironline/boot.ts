/**
 * Ironline renderer boot: applies Ironline settings that live in CSS/DOM and
 * starts the plugin host once the page is up.
 */
import './ironline.css';
import { getIronlineSettings, onIronlineSettings, type IronlineSettings } from './settings';
import { startPluginHost } from './plugins/host';
import { ipcRenderer } from './bridge/electron-shim';

// Dev builds: mirror renderer errors into the terminal running `npm run dev`
// (the webview's own console is only visible with the inspector open).
if (import.meta.env.DEV || import.meta.env.VITE_IRONLINE_DEVLOG === '1') {
    const devlog = (msg: string) => ipcRenderer.send('ironline:devlog', msg.slice(0, 2000));
    window.addEventListener('error', (e) => devlog(`error: ${e.message} @ ${e.filename}:${e.lineno}`));
    window.addEventListener('unhandledrejection', (e) => devlog(`unhandled rejection: ${String((e.reason as Error)?.stack ?? e.reason)}`));
    const origError = console.error.bind(console);
    console.error = (...a: unknown[]) => { devlog(`console.error: ${a.map((x) => (x instanceof Error ? x.stack ?? x.message : typeof x === 'string' ? x : JSON.stringify(x))).join(' ')}`); origError(...a); };
    setTimeout(() => devlog(`boot: title="${document.title}" electronAPI=${typeof (window as unknown as { electronAPI?: unknown }).electronAPI} root children=${document.getElementById('root')?.childElementCount ?? 'n/a'} text="${(document.body.innerText || '').replace(/\s+/g, ' ').slice(0, 300)}"`), 6000);
}

function apply(s: IronlineSettings): void {
    const el = document.documentElement;
    el.toggleAttribute('data-ironline-reduce-motion', Boolean(s.performance?.reduceMotion));
    el.toggleAttribute('data-ironline-lazy-media', s.performance?.lazyMedia !== false);
    document.body?.setAttribute('spellcheck', s.performance?.spellcheck === false ? 'false' : 'true');
}

apply(getIronlineSettings());
onIronlineSettings(apply);

// Images below the fold decode lazily (Chromium/WebKit honour the attribute
// on dynamically inserted <img>, which upstream never sets).
const lazyObserver = new MutationObserver((records) => {
    if (!document.documentElement.hasAttribute('data-ironline-lazy-media')) return;
    for (const r of records) {
        r.addedNodes.forEach((n) => {
            if (!(n instanceof HTMLElement)) return;
            const imgs = n.tagName === 'IMG' ? [n as HTMLImageElement] : n.querySelectorAll?.('img') ?? [];
            imgs.forEach((img) => {
                if (!img.hasAttribute('loading')) img.loading = 'lazy';
                if (!img.hasAttribute('decoding')) img.decoding = 'async';
            });
        });
    }
});

function start(): void {
    lazyObserver.observe(document.body, { childList: true, subtree: true });
    apply(getIronlineSettings());
    // Plugins start after first paint so they never delay boot.
    const idle = (window as unknown as { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => void }).requestIdleCallback;
    if (idle) idle(startPluginHost, { timeout: 2000 }); else setTimeout(startPluginHost, 500);
}

if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
else start();
