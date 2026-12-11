/**
 * The profiler's recorder (Settings → Performance → Profiler). Loaded only when
 * the profiler is on. What it measures, all in this renderer:
 *
 *  - frames: every requestAnimationFrame interval while the window is visible —
 *    FPS, a histogram, and jank (a frame that took longer than 1.5× the
 *    display's refresh interval);
 *  - stalls: frame gaps of STALL_MS or more, i.e. the main thread was blocked
 *    and nothing could paint, labelled with the activity phases running at the
 *    time (utils/freezeLog.ts) — WebKit has no Long Tasks API, so frame gaps
 *    are the portable signal; where the API exists its entries are kept too;
 *  - input latency: from the input event's timestamp until the frame after its
 *    handlers ran has been produced (Event Timing entries where supported);
 *  - render timings: React subtrees instrumented with useRenderTiming (probe.ts);
 *  - IPC: round-trip time per bridge channel;
 *  - resources: fetch/script/image timings, keyed without identifiers;
 *  - memory/CPU: this process and its webview children from Rust every
 *    SAMPLE_MS, the DOM size and (where the engine exposes it) the JS heap.
 *
 * PRIVACY: nothing here records message text, names or ids. Labels are static
 * code identifiers and resource keys are scrubbed (stats.ts resourceKey).
 */
import { activityDuring } from '../../utils/freezeLog';
import { Dist, DistMap, FRAME_BUCKETS, Ring, bucketOf, resourceKey, type DistSummary } from './stats';
import type { ProbeSink } from './probe';

export const STALL_MS = 50;
export const SAMPLE_MS = 2000;

export interface Stall { t: number; ms: number; source: 'frame' | 'longtask'; activity: string }
export interface InputSample { t: number; ms: number; kind: string; activity: string }
export interface SecondSample { t: number; fps: number; worst: number; jank: number }
export interface MemorySample {
    t: number;
    rss: number | null;
    cpu: number | null;
    childrenRss: number | null;
    childrenCpu: number | null;
    domNodes: number;
    heapUsed: number | null;
}
export interface Mark { t: number; name: string }

export interface LiveSnapshot {
    running: boolean;
    elapsedMs: number;
    fps: number;
    frameP95: number;
    jankPct: number;
    stalls: number;
    worstStall: number;
    inputP95: number;
    topRenders: Array<DistSummary & { key: string }>;
    topIpc: Array<DistSummary & { key: string }>;
    memory: MemorySample | null;
    fpsHistory: number[];
}

type Env = {
    now: () => number;
    raf: (cb: (t: number) => void) => number;
    caf: (id: number) => void;
    perf: (() => Promise<unknown>) | null;
    /** Attach DOM listeners and PerformanceObservers (off in unit tests). */
    dom: boolean;
};

const defaultEnv = (): Env => ({
    now: () => performance.now(),
    raf: (cb) => requestAnimationFrame(cb),
    caf: (id) => cancelAnimationFrame(id),
    perf: null,
    dom: typeof window !== 'undefined' && typeof window.removeEventListener === 'function',
});

const hidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';
const supports = (type: string) =>
    typeof PerformanceObserver !== 'undefined' && (PerformanceObserver.supportedEntryTypes ?? []).includes(type);

export class Recorder implements ProbeSink {
    readonly env: Env;
    running = false;
    startedAt = 0;
    startedWall = 0;
    private stoppedAt = 0;

    // frames
    readonly frames = new Dist(2048);
    readonly frameHist = new Array<number>(FRAME_BUCKETS.length).fill(0);
    jankFrames = 0;
    private lastFrame = 0;
    private rafId = 0;
    refreshMs = 1000 / 60;
    private refreshProbe: number[] = [];
    // per-second
    readonly seconds = new Ring<SecondSample>(1800);
    private secStart = 0;
    private secFrames = 0;
    private secWorst = 0;
    private secJank = 0;
    visibleMs = 0;

    // stalls / input
    readonly stalls = new Ring<Stall>(500);
    readonly stallDist = new Dist(512);
    readonly input = new DistMap(8, 512);
    readonly worstInputs = new Ring<InputSample>(200);
    private pendingInput = new Set<string>();

    // probes
    readonly renders = new DistMap(200, 512);
    readonly ipcDist = new DistMap(300, 256);
    readonly ipcErrors = new Map<string, number>();
    readonly resources = new DistMap(300, 128);
    readonly resourceBytes = new Map<string, number>();

    // memory
    readonly memory = new Ring<MemorySample>(1800);
    private sampleTimer: ReturnType<typeof setInterval> | null = null;
    private sampling = false;

    readonly marks = new Ring<Mark>(500);
    private cleanups: Array<() => void> = [];

    constructor(env: Partial<Env> = {}) {
        this.env = { ...defaultEnv(), ...env };
    }

    /** Session-relative time, ms. */
    rel(t = this.env.now()): number {
        return Math.round((t - this.startedAt) * 10) / 10;
    }

    start(): void {
        if (this.running) return;
        this.running = true;
        this.startedAt = this.env.now();
        this.startedWall = Date.now();
        this.secStart = this.startedAt;
        this.lastFrame = 0;
        this.rafId = this.env.raf(this.onFrame);
        if (this.env.dom) this.listen();
        if (this.env.perf) {
            void this.sample();
            this.sampleTimer = setInterval(() => void this.sample(), SAMPLE_MS);
        }
    }

    stop(): void {
        if (!this.running) return;
        this.running = false;
        this.stoppedAt = this.env.now();
        this.env.caf(this.rafId);
        if (this.sampleTimer) clearInterval(this.sampleTimer);
        this.sampleTimer = null;
        for (const c of this.cleanups.splice(0)) c();
    }

    elapsed(): number {
        return Math.round((this.running ? this.env.now() : this.stoppedAt) - this.startedAt);
    }

    mark(name: string): void {
        if (/^[a-z][a-z0-9_.:-]{0,63}$/i.test(name)) this.marks.push({ t: this.rel(), name });
    }

    // ── frames ────────────────────────────────────────────────────────────

    /** One animation frame (exported through the class for tests). */
    readonly onFrame = (ts: number): void => {
        if (!this.running) return;
        this.rafId = this.env.raf(this.onFrame);
        if (hidden()) {
            // Hidden windows get no frames (or throttled ones); the gap is not a stall.
            this.lastFrame = 0;
            return;
        }
        if (this.lastFrame) this.frame(ts - this.lastFrame, this.lastFrame, ts);
        this.lastFrame = ts;
        this.rollSecond(ts);
    };

    frame(interval: number, from: number, to: number): void {
        this.frames.add(interval);
        this.frameHist[bucketOf(interval)]++;
        this.visibleMs += interval;
        this.secFrames++;
        if (interval > this.secWorst) this.secWorst = interval;
        // The display's refresh interval: the median of the first frames, kept
        // up to date in case the window moves to another screen.
        if (this.refreshProbe.length < 120) {
            this.refreshProbe.push(interval);
            if (this.refreshProbe.length >= 30) {
                const s = this.refreshProbe.slice().sort((a, b) => a - b);
                this.refreshMs = s[s.length >> 1];
            }
        }
        if (interval > this.refreshMs * 1.5) {
            this.jankFrames++;
            this.secJank++;
        }
        if (interval >= STALL_MS) this.stall(interval, from, to, 'frame');
    }

    private rollSecond(ts: number): void {
        if (ts - this.secStart < 1000) return;
        const span = ts - this.secStart;
        this.seconds.push({ t: this.rel(ts), fps: Math.round((this.secFrames * 1000) / span), worst: Math.round(this.secWorst), jank: this.secJank });
        this.secStart = ts;
        this.secFrames = 0;
        this.secWorst = 0;
        this.secJank = 0;
    }

    stall(ms: number, from: number, to: number, source: Stall['source']): void {
        this.stallDist.add(ms);
        this.stalls.push({ t: this.rel(from), ms: Math.round(ms), source, activity: activityDuring(from, to) });
    }

    // ── input ─────────────────────────────────────────────────────────────

    private listen(): void {
        const opts = { capture: true, passive: true } as const;
        if (supports('event')) {
            const po = new PerformanceObserver((list) => {
                for (const e of list.getEntries() as PerformanceEventTiming[]) {
                    if (e.startTime < this.startedAt) continue;
                    const kind = /key/.test(e.name) ? 'key' : /pointer|click|mouse/.test(e.name) ? 'pointer' : e.name;
                    this.inputDone(kind, e.duration, e.startTime);
                }
            });
            po.observe({ type: 'event', buffered: false, durationThreshold: 16 } as PerformanceObserverInit);
            this.cleanups.push(() => po.disconnect());
        } else {
            const on = (kind: string) => (e: Event) => this.inputStart(kind, e.timeStamp);
            const pointer = on('pointer');
            const key = on('key');
            window.addEventListener('pointerdown', pointer, opts);
            window.addEventListener('keydown', key, opts);
            this.cleanups.push(() => {
                window.removeEventListener('pointerdown', pointer, opts);
                window.removeEventListener('keydown', key, opts);
            });
        }
        if (supports('longtask')) {
            const po = new PerformanceObserver((list) => {
                for (const e of list.getEntries()) this.stall(e.duration, e.startTime, e.startTime + e.duration, 'longtask');
            });
            po.observe({ type: 'longtask', buffered: false });
            this.cleanups.push(() => po.disconnect());
        }
        if (supports('resource')) {
            const po = new PerformanceObserver((list) => this.resourceEntries(list.getEntries() as PerformanceResourceTiming[]));
            po.observe({ type: 'resource', buffered: true });
            this.cleanups.push(() => po.disconnect());
        }
    }

    /**
     * Fallback input latency: from the event's timestamp until the frame after
     * its handlers has been rendered (a task posted from that frame's rAF runs
     * once the frame's style, layout and paint work is done). One measurement
     * in flight per kind, so typing fast does not queue work.
     */
    inputStart(kind: string, eventTs: number): void {
        if (this.pendingInput.has(kind)) return;
        const now = this.env.now();
        const start = eventTs > 0 && eventTs <= now && now - eventTs < 10_000 ? eventTs : now;
        this.pendingInput.add(kind);
        this.env.raf(() => {
            const ch = new MessageChannel();
            ch.port1.onmessage = () => {
                this.pendingInput.delete(kind);
                this.inputDone(kind, this.env.now() - start, start);
            };
            ch.port2.postMessage(0);
        });
    }

    inputDone(kind: string, ms: number, start: number): void {
        this.input.add(kind, ms);
        if (ms >= 50) this.worstInputs.push({ t: this.rel(start), ms: Math.round(ms), kind, activity: activityDuring(start, start + ms) });
    }

    // ── probes (ProbeSink) ────────────────────────────────────────────────

    render(scope: string, ms: number): void {
        this.renders.add(scope, ms);
    }

    ipc(channel: string, ms: number, ok: boolean): void {
        // The profiler's own sampling is not app traffic.
        if (channel === 'relined:perf' || channel.startsWith('relined:profiler:')) return;
        this.ipcDist.add(channel, ms);
        if (!ok) this.ipcErrors.set(channel, (this.ipcErrors.get(channel) ?? 0) + 1);
    }

    resourceEntries(entries: PerformanceResourceTiming[]): void {
        for (const e of entries) {
            const key = `${e.initiatorType}:${resourceKey(e.name)}`;
            this.resources.add(key, e.duration);
            const bytes = e.encodedBodySize || e.transferSize || 0;
            if (bytes) this.resourceBytes.set(key, (this.resourceBytes.get(key) ?? 0) + bytes);
        }
    }

    // ── memory ────────────────────────────────────────────────────────────

    async sample(): Promise<void> {
        if (this.sampling || !this.env.perf) return;
        this.sampling = true;
        try {
            const snap = (await this.env.perf().catch(() => null)) as { process?: { rss?: number; cpu?: number; children?: Array<{ rss: number; cpu: number }> } | null } | null;
            const p = snap?.process ?? null;
            const kids = p?.children ?? null;
            const heap = (performance as unknown as { memory?: { usedJSHeapSize: number } }).memory?.usedJSHeapSize ?? null;
            this.memory.push({
                t: this.rel(),
                rss: p?.rss ?? null,
                cpu: p?.cpu ?? null,
                childrenRss: kids && kids.length ? kids.reduce((s, k) => s + k.rss, 0) : null,
                childrenCpu: kids && kids.length ? Math.round(kids.reduce((s, k) => s + k.cpu, 0) * 10) / 10 : null,
                domNodes: typeof document !== 'undefined' ? document.getElementsByTagName('*').length : 0,
                heapUsed: heap,
            });
        } finally {
            this.sampling = false;
        }
    }

    // ── read-outs ─────────────────────────────────────────────────────────

    live(): LiveSnapshot {
        const f = this.frames.summary();
        const sec = this.seconds.toArray();
        const inputs = this.input.summaries();
        return {
            running: this.running,
            elapsedMs: this.elapsed(),
            fps: sec.length ? sec[sec.length - 1].fps : 0,
            frameP95: f.p95,
            jankPct: f.count ? Math.round((this.jankFrames / f.count) * 1000) / 10 : 0,
            stalls: this.stallDist.count,
            worstStall: Math.round(this.stallDist.max),
            inputP95: inputs.length ? Math.max(...inputs.map((i) => i.p95)) : 0,
            topRenders: this.renders.summaries().slice(0, 4),
            topIpc: this.ipcDist.summaries().slice(0, 4),
            memory: this.memory.last() ?? null,
            fpsHistory: sec.slice(-60).map((s) => s.fps),
        };
    }
}
