/**
 * The always-loaded half of the profiler: the switches the rest of the app
 * calls into. Everything is a no-op until the profiler runtime (runtime.ts,
 * loaded only when Settings → Performance → Profiler is on) attaches a sink,
 * so the cost when it is off is one property read per call site.
 *
 * Scope names and IPC channels are static code identifiers — never data.
 */
import { useLayoutEffect } from 'react';

export interface ProbeSink {
    render(scope: string, ms: number): void;
    ipc(channel: string, ms: number, ok: boolean): void;
}

export const probe: { sink: ProbeSink | null } = { sink: null };

const now = () => performance.now();

/**
 * Times a React component's render plus the commit of its subtree: the clock
 * starts when its render function runs and stops in its layout effect, which
 * React runs after every child's layout effects. Place it first in the body.
 */
export function useRenderTiming(scope: string): void {
    const t0 = probe.sink ? now() : 0;
    useLayoutEffect(() => {
        if (t0 && probe.sink) probe.sink.render(scope, now() - t0);
    });
}

/** Time any synchronous or async piece of work under a static scope name. */
export function timed<T>(scope: string, fn: () => T): T {
    const sink = probe.sink;
    if (!sink) return fn();
    const t0 = now();
    const r = fn();
    if (r && typeof (r as unknown as Promise<unknown>).then === 'function') {
        (r as unknown as Promise<unknown>).then(() => sink.render(scope, now() - t0), () => sink.render(scope, now() - t0));
    } else {
        sink.render(scope, now() - t0);
    }
    return r;
}
