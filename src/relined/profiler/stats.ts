/** Bounded-memory statistics for the profiler: every structure here has a fixed cap. */

export interface DistSummary { count: number; mean: number; p50: number; p95: number; p99: number; max: number; total: number }

const r1 = (v: number) => Math.round(v * 10) / 10;

/**
 * A distribution of durations (ms). Count, total and max are exact over the
 * whole session; percentiles come from the most recent `cap` samples, which is
 * what "how does it feel right now" needs and keeps memory flat.
 */
export class Dist {
    count = 0;
    total = 0;
    max = 0;
    private ring: Float64Array;
    private at = 0;
    private filled = 0;

    constructor(cap = 512) {
        this.ring = new Float64Array(cap);
    }

    add(ms: number): void {
        if (!Number.isFinite(ms) || ms < 0) return;
        this.count++;
        this.total += ms;
        if (ms > this.max) this.max = ms;
        this.ring[this.at] = ms;
        this.at = (this.at + 1) % this.ring.length;
        if (this.filled < this.ring.length) this.filled++;
    }

    summary(): DistSummary {
        const n = this.filled;
        if (!n) return { count: 0, mean: 0, p50: 0, p95: 0, p99: 0, max: 0, total: 0 };
        const s = Array.from(this.ring.subarray(0, n)).sort((a, b) => a - b);
        const q = (p: number) => s[Math.min(n - 1, Math.floor(p * n))];
        return { count: this.count, mean: r1(this.total / this.count), p50: r1(q(0.5)), p95: r1(q(0.95)), p99: r1(q(0.99)), max: r1(this.max), total: Math.round(this.total) };
    }
}

/** Fixed-size FIFO; `push` past the cap drops the oldest entry. */
export class Ring<T> {
    private items: T[] = [];
    dropped = 0;
    private cap: number;
    constructor(cap: number) { this.cap = cap; }
    push(v: T): void {
        this.items.push(v);
        if (this.items.length > this.cap) {
            this.items.shift();
            this.dropped++;
        }
    }
    toArray(): T[] { return this.items.slice(); }
    get length(): number { return this.items.length; }
    last(): T | undefined { return this.items[this.items.length - 1]; }
}

/** Keyed distributions with a cap on distinct keys (the rest go to "(other)"). */
export class DistMap {
    private map = new Map<string, Dist>();
    private maxKeys: number;
    private cap: number;
    constructor(maxKeys = 200, cap = 256) { this.maxKeys = maxKeys; this.cap = cap; }
    add(key: string, ms: number): void {
        let d = this.map.get(key);
        if (!d) {
            if (this.map.size >= this.maxKeys) key = '(other)';
            d = this.map.get(key);
            if (!d) { d = new Dist(this.cap); this.map.set(key, d); }
        }
        d.add(ms);
    }
    /** Summaries, heaviest total first. */
    summaries(): Array<DistSummary & { key: string }> {
        return [...this.map].map(([key, d]) => ({ key, ...d.summary() })).sort((a, b) => b.total - a.total);
    }
    get size(): number { return this.map.size; }
}

/** Frame-interval histogram; bucket upper bounds in ms. */
export const FRAME_BUCKETS = [8.5, 12, 17.5, 25, 34, 50, 100, 250, 1000, Infinity] as const;
export function bucketOf(ms: number): number {
    for (let i = 0; i < FRAME_BUCKETS.length; i++) if (ms <= FRAME_BUCKETS[i]) return i;
    return FRAME_BUCKETS.length - 1;
}

/**
 * Turn a resource URL into a key that says what kind of request it was without
 * carrying identifiers: hashed asset names lose the hash, and path segments
 * that look like ids (numbers, uuids, long hex/base64) become ":id". Query and
 * fragment are dropped. At most three path segments are kept.
 */
export function resourceKey(url: string): string {
    let u: URL;
    try { u = new URL(url, 'http://127.0.0.1/'); } catch { return '(invalid)'; }
    if (u.protocol === 'data:' || u.protocol === 'blob:') return u.protocol;
    const segs = u.pathname.split('/').filter(Boolean).slice(0, 3).map((s) => {
        if (/^\d+$/.test(s) || /^[0-9a-f]{8}-[0-9a-f]{4}-/i.test(s) || /^[0-9a-f]{12,}$/i.test(s) || (s.length >= 20 && /^[A-Za-z0-9_-]+$/.test(s) && /\d/.test(s))) return ':id';
        return s.replace(/-[A-Za-z0-9_]{8,}(\.[a-z0-9]+)$/i, '$1');
    });
    return `${u.host}/${segs.join('/')}`;
}
