import { describe, expect, it } from 'vitest';
import { Dist, DistMap, Ring, bucketOf, resourceKey } from './stats';
import { Recorder, STALL_MS } from './recorder';
import { buildReport, SCHEMA } from './report';

function fakeEnv() {
    let t = 1000;
    return {
        env: { now: () => t, raf: () => 1, caf: () => {}, perf: null, dom: false },
        advance: (ms: number) => { t += ms; return t; },
    };
}

describe('profiler stats', () => {
    it('Dist keeps exact count/max and recent percentiles', () => {
        const d = new Dist(100);
        for (let i = 1; i <= 1000; i++) d.add(i);
        const s = d.summary();
        expect(s.count).toBe(1000);
        expect(s.max).toBe(1000);
        // percentiles come from the last 100 samples (901..1000)
        expect(s.p50).toBeGreaterThanOrEqual(940);
        expect(s.p95).toBeGreaterThanOrEqual(990);
        d.add(Number.NaN);
        d.add(-1);
        expect(d.summary().count).toBe(1000);
    });

    it('Ring and DistMap stay bounded', () => {
        const r = new Ring<number>(3);
        [1, 2, 3, 4, 5].forEach((n) => r.push(n));
        expect(r.toArray()).toEqual([3, 4, 5]);
        expect(r.dropped).toBe(2);
        const m = new DistMap(2);
        m.add('a', 1); m.add('b', 2); m.add('c', 3); m.add('d', 4);
        expect(m.summaries().map((s) => s.key).sort()).toEqual(['(other)', 'a', 'b']);
    });

    it('buckets frame intervals', () => {
        expect(bucketOf(16.6)).toBe(2);
        expect(bucketOf(5000)).toBe(9);
    });

    it('resource keys carry no identifiers', () => {
        expect(resourceKey('http://127.0.0.1:42917/assets/index-B1x9Zk3Q.js')).toBe('127.0.0.1:42917/assets/index.js');
        expect(resourceKey('https://api.cipherline.chat/v1/channels/123456789/messages?before=99')).toBe('api.cipherline.chat/v1/channels/:id');
        expect(resourceKey('https://media.cipherline.chat/avatars/0f8fad5b-d9cb-469f-a165-70867728950e')).toBe('media.cipherline.chat/avatars/:id');
        expect(resourceKey('https://media.cipherline.chat/a/deadbeefdeadbeefcafe')).toBe('media.cipherline.chat/a/:id');
        expect(resourceKey('data:image/png;base64,AAAA')).toBe('data:');
    });
});

describe('profiler recorder', () => {
    it('counts frames, jank and stalls', () => {
        const { env } = fakeEnv();
        const r = new Recorder(env);
        r.start();
        for (let i = 0; i < 60; i++) r.frame(16.7, i * 16.7, (i + 1) * 16.7);
        r.frame(40, 1000, 1040);           // janky, not a stall
        r.frame(STALL_MS + 70, 1040, 1160); // a stall
        expect(r.frames.count).toBe(62);
        expect(r.jankFrames).toBe(2);
        expect(r.stallDist.count).toBe(1);
        expect(r.stalls.toArray()[0]).toMatchObject({ ms: 120, source: 'frame' });
        expect(Math.round(r.refreshMs)).toBe(17);
    });

    it('records probe timings and skips its own IPC', () => {
        const r = new Recorder(fakeEnv().env);
        r.start();
        r.render('chat_pane', 12);
        r.render('chat_pane', 4);
        r.ipc('secure:get', 3, true);
        r.ipc('secure:get', 5, false);
        r.ipc('relined:perf', 9, true);
        r.ipc('relined:profiler:save', 9, true);
        const live = r.live();
        expect(live.topRenders[0]).toMatchObject({ key: 'chat_pane', count: 2 });
        expect(live.topIpc.map((x) => x.key)).toEqual(['secure:get']);
        expect(r.ipcErrors.get('secure:get')).toBe(1);
    });

    it('builds a JSON-safe report', () => {
        const { env, advance } = fakeEnv();
        const r = new Recorder(env);
        r.start();
        r.frame(16.7, 0, 16.7);
        r.inputDone('key', 80, 0);
        r.mark('chat:open');
        r.mark('not a label!');
        advance(5000);
        const rep = buildReport(r, { appVersion: '0.1.0' });
        expect(rep.schema).toBe(SCHEMA);
        expect(rep.session.durationMs).toBe(5000);
        expect(rep.slowInputs).toHaveLength(1);
        expect(rep.marks.map((m) => m.name)).toEqual(['chat:open']);
        expect(rep.frames.histogram.at(-1)).toEqual({ le: 'inf', count: 0 });
        const round = JSON.parse(JSON.stringify(rep));
        expect(round.environment.appVersion).toBe('0.1.0');
    });

    it('stop() stops counting frames', () => {
        const r = new Recorder(fakeEnv().env);
        r.start();
        r.stop();
        r.onFrame(100);
        expect(r.frames.count).toBe(0);
    });
});
