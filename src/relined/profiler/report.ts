/**
 * The profiler's JSON export (Settings → Performance → Profiler → Export JSON):
 * one self-describing document meant to be handed to a developer. Schema
 * changes bump SCHEMA. Contains timings, counts and static labels only.
 */
import { FRAME_BUCKETS } from './stats';
import type { Recorder } from './recorder';

export const SCHEMA = 'relined-profile/1';

export interface ReportMeta {
    appVersion?: string;
    commit?: string;
    os?: string;
    arch?: string;
    tauri?: string;
    settings?: unknown;
}

function navTiming() {
    if (typeof performance === 'undefined' || !performance.getEntriesByType) return null;
    const nav = performance.getEntriesByType('navigation')[0] as PerformanceNavigationTiming | undefined;
    const paints = Object.fromEntries(performance.getEntriesByType('paint').map((p) => [p.name, Math.round(p.startTime)]));
    return {
        domInteractive: nav ? Math.round(nav.domInteractive) : null,
        domContentLoaded: nav ? Math.round(nav.domContentLoadedEventEnd) : null,
        load: nav ? Math.round(nav.loadEventEnd) : null,
        firstPaint: paints['first-paint'] ?? null,
        firstContentfulPaint: paints['first-contentful-paint'] ?? null,
        // Static marks the app sets during boot (performance.mark), relative to navigation start.
        marks: performance.getEntriesByType('mark').filter((m) => /^[a-z][\w.:-]{0,63}$/i.test(m.name)).slice(0, 100)
            .map((m) => ({ name: m.name, t: Math.round(m.startTime) })),
    };
}

export function buildReport(rec: Recorder, meta: ReportMeta = {}) {
    const frames = rec.frames.summary();
    const elapsed = rec.elapsed();
    const histogram = FRAME_BUCKETS.map((le, i) => ({ le: Number.isFinite(le) ? le : 'inf', count: rec.frameHist[i] }));
    const mem = rec.memory.toArray();
    const peak = (k: 'rss' | 'childrenRss' | 'heapUsed' | 'domNodes') => mem.reduce<number | null>((m, s) => (s[k] != null && (m == null || (s[k] as number) > m) ? (s[k] as number) : m), null);
    const resourceSummaries = rec.resources.summaries().map((r) => ({ ...r, bytes: rec.resourceBytes.get(r.key) ?? 0 }));

    return {
        schema: SCHEMA,
        generatedAt: new Date().toISOString(),
        session: {
            startedAt: new Date(rec.startedWall).toISOString(),
            durationMs: elapsed,
            visibleMs: Math.round(rec.visibleMs),
            running: rec.running,
        },
        environment: {
            ...meta,
            userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : null,
            devicePixelRatio: typeof window !== 'undefined' ? window.devicePixelRatio : null,
            viewport: typeof window !== 'undefined' ? { w: window.innerWidth, h: window.innerHeight } : null,
            hardwareConcurrency: typeof navigator !== 'undefined' ? navigator.hardwareConcurrency : null,
            refreshMs: Math.round(rec.refreshMs * 100) / 100,
        },
        summary: {
            fpsMean: rec.visibleMs ? Math.round((frames.count * 1000) / rec.visibleMs) : 0,
            frameMs: frames,
            jankFrames: rec.jankFrames,
            jankPct: frames.count ? Math.round((rec.jankFrames / frames.count) * 1000) / 10 : 0,
            stalls: rec.stallDist.summary(),
            input: rec.input.summaries(),
            peakRss: peak('rss'),
            peakWebviewRss: peak('childrenRss'),
            peakHeapUsed: peak('heapUsed'),
            peakDomNodes: peak('domNodes'),
        },
        frames: { histogram, perSecond: rec.seconds.toArray(), droppedSeconds: rec.seconds.dropped },
        stalls: rec.stalls.toArray(),
        slowInputs: rec.worstInputs.toArray(),
        renders: rec.renders.summaries(),
        ipc: rec.ipcDist.summaries().map((s) => ({ ...s, errors: rec.ipcErrors.get(s.key) ?? 0 })),
        resources: resourceSummaries,
        memory: mem,
        marks: rec.marks.toArray(),
        boot: navTiming(),
    };
}

export type ProfileReport = ReturnType<typeof buildReport>;
