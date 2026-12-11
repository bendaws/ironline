import { beforeEach, describe, expect, it, vi } from 'vitest';

const calls: string[] = [];
let listener: ((s: unknown) => void) | null = null;
let settings: Record<string, unknown> = { developer: { profiler: true, profilerOverlay: false } };

vi.mock('../settings', () => ({
    getRelinedSettings: () => settings,
    onRelinedSettings: (f: (s: unknown) => void) => { listener = f; return () => {}; },
}));
vi.mock('./runtime', () => ({
    startProfiler: () => calls.push('start'),
    stopProfiler: () => calls.push('stop'),
    setOverlay: (v: boolean) => calls.push(`overlay:${v}`),
    logSummary: () => {},
}));

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('installProfiler', () => {
    beforeEach(() => { calls.length = 0; });

    it('starts the recorder when the setting is on and does not stop it again', async () => {
        const { installProfiler } = await import('./install');
        installProfiler();
        await flush();
        expect(calls).toEqual(['start', 'overlay:false']);

        calls.length = 0;
        settings = { developer: { profiler: false } };
        listener?.(settings);
        await flush();
        expect(calls).toEqual(['stop', 'overlay:false']);
    });
});
