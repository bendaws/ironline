/**
 * Relined: load a component's code the first time it renders, instead of with the entry chunk.
 *
 *   const SettingsScreen = lazyNamed(() => import('./settings/SettingsScreen'), 'SettingsScreen');
 *
 * keeps the component's prop types, and is a drop-in for `import { SettingsScreen } from ...` at the
 * render site: each one gets its own `<Suspense fallback={null}>`, so it renders nothing for the few
 * milliseconds its chunk takes to load (from the local server / WebView cache) and never suspends a
 * parent. Only worth it for components rendered behind a condition (a modal, a screen, a call): one
 * that is always mounted loads at once anyway.
 *
 * `prefetchLazy()` warms the registered components marked `{ prefetch: true }` once the app is idle,
 * so the commonly opened ones show instantly on first open too.
 */
import { createElement, lazy, Suspense, type ComponentType } from 'react';

const prefetchers: Array<() => Promise<unknown>> = [];

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function lazyNamed<M extends Record<K, ComponentType<any>>, K extends keyof M & string>(
    load: () => Promise<M>,
    name: K,
    opts: { prefetch?: boolean } = {},
): M[K] {
    let promise: Promise<M> | null = null;
    const once = () => {
        if (!promise) {
            promise = load();
            // A failed chunk load must not be cached forever: the next render retries.
            promise.catch(() => { promise = null; });
        }
        return promise;
    };
    const Lazy = lazy(() => once().then(m => ({ default: m[name] })));
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const Wrapped = (props: any) => createElement(Suspense, { fallback: null }, createElement(Lazy, props));
    Wrapped.displayName = `Lazy(${name})`;
    if (opts.prefetch) prefetchers.push(once);
    return Wrapped as unknown as M[K];
}

/** Load every `{ prefetch: true }` component's chunk, one after another. Best-effort, never throws. */
export async function prefetchLazy(): Promise<void> {
    for (const p of prefetchers) {
        try { await p(); } catch { /* retried on first real render */ }
    }
}
