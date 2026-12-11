<!--
  Profiler overlay: a small always-on-top read-out of what the recorder sees.
  Refreshes twice a second and touches only its own text nodes and one small
  canvas, so watching it does not change the numbers it shows. Solid background
  on purpose: a backdrop blur would add GPU work to every frame it measures.
  Layered at z-index 900: above the app's normal layout, BELOW every dialog,
  menu and full-screen viewer (those use 999 and up), so it can never sit on
  top of their controls — it once covered the image viewer's close button.
-->
<script lang="ts">
    import { t } from '../../i18n';
    import { recorder, exportProfile, revealProfile, resetProfiler } from './runtime';
    import type { LiveSnapshot } from './recorder';

    const CORNERS = ['tr', 'br', 'bl', 'tl'] as const;
    const stored = (() => { try { return localStorage.getItem('relined:profiler-hud') ?? ''; } catch { return ''; } })();
    let corner = $state<(typeof CORNERS)[number]>((CORNERS as readonly string[]).includes(stored.split(':')[0]) ? (stored.split(':')[0] as (typeof CORNERS)[number]) : 'bl');
    let collapsed = $state(stored.endsWith(':c'));
    let snap = $state<LiveSnapshot | null>(null);
    let saved = $state<string | null>(null);
    let busy = $state(false);
    let canvas: HTMLCanvasElement | undefined = $state();

    $effect(() => {
        try { localStorage.setItem('relined:profiler-hud', `${corner}${collapsed ? ':c' : ''}`); } catch { /* private mode */ }
    });

    $effect(() => {
        const tick = () => { snap = recorder()?.live() ?? null; };
        tick();
        const id = setInterval(tick, 500);
        return () => clearInterval(id);
    });

    // FPS sparkline: 60 one-second samples, scaled to the display's refresh rate.
    $effect(() => {
        const s = snap;
        if (!canvas || !s || collapsed) return;
        const ctx = canvas.getContext('2d');
        if (!ctx) return;
        const w = canvas.width, h = canvas.height;
        const top = Math.max(60, ...s.fpsHistory);
        ctx.clearRect(0, 0, w, h);
        ctx.fillStyle = 'rgba(255,255,255,0.06)';
        ctx.fillRect(0, 0, w, h);
        const bw = w / 60;
        s.fpsHistory.forEach((fps, i) => {
            const bh = Math.max(1, (fps / top) * h);
            ctx.fillStyle = fps >= top * 0.9 ? '#4ade80' : fps >= top * 0.5 ? '#facc15' : '#f87171';
            ctx.fillRect((60 - s.fpsHistory.length + i) * bw, h - bh, Math.max(1, bw - 1), bh);
        });
    });

    const mb = (b: number | null | undefined) => (b == null ? '–' : `${Math.round(b / 1048576)} MB`);
    const ms = (v: number) => (v >= 100 ? `${Math.round(v)}` : v.toFixed(1));
    const clock = (v: number) => `${Math.floor(v / 60000)}:${String(Math.floor(v / 1000) % 60).padStart(2, '0')}`;
    const tone = (v: number, ok: number, bad: number) => (v <= ok ? 'ok' : v >= bad ? 'bad' : 'meh');
    const fpsTone = (fps: number) => (fps >= 55 ? 'ok' : fps <= 30 ? 'bad' : 'meh');

    async function save() {
        busy = true;
        try { saved = await exportProfile(); } catch (e) { saved = null; console.warn('[profiler] export failed', e); }
        busy = false;
    }
</script>

<div class="ilp {corner}" class:collapsed role="status" aria-label={t('Profiler')}>
    <div class="hd">
        <b>{t('Profiler')}</b>
        {#if snap}<span class="dim">{clock(snap.elapsedMs)}</span>{/if}
        {#if collapsed && snap}<span class={fpsTone(snap.fps)}>{snap.fps} fps</span>{/if}
        <span class="sp"></span>
        <button title={t('Move')} onclick={() => (corner = CORNERS[(CORNERS.indexOf(corner) + 1) % 4])}>⤢</button>
        <button title={collapsed ? t('Expand') : t('Collapse')} onclick={() => (collapsed = !collapsed)}>{collapsed ? '+' : '–'}</button>
    </div>
    {#if !collapsed}
        {#if !snap}
            <div class="dim">{t('Starting…')}</div>
        {:else}
            <div class="fps">
                <span class="big {fpsTone(snap.fps)}">{snap.fps}</span><span class="dim">fps</span>
                <canvas bind:this={canvas} width="120" height="26"></canvas>
            </div>
            <dl>
                <dt>{t('Frame p95')}</dt><dd class={tone(snap.frameP95, 20, 50)}>{ms(snap.frameP95)} ms</dd>
                <dt>{t('Janky frames')}</dt><dd class={tone(snap.jankPct, 2, 10)}>{snap.jankPct}%</dd>
                <dt>{t('Stalls')}</dt><dd class={tone(snap.worstStall, 100, 400)}>{snap.stalls}{snap.stalls ? ` · ${t('worst {ms} ms', { ms: snap.worstStall })}` : ''}</dd>
                <dt>{t('Input p95')}</dt><dd class={tone(snap.inputP95, 50, 150)}>{snap.inputP95 ? `${ms(snap.inputP95)} ms` : '–'}</dd>
                <dt>{t('Memory')}</dt><dd>{mb(snap.memory?.rss)}{snap.memory?.childrenRss ? ` + ${mb(snap.memory.childrenRss)}` : ''}</dd>
                <dt>{t('CPU')}</dt><dd>{snap.memory?.cpu != null ? `${snap.memory.cpu}%` : '–'}</dd>
                <dt>{t('DOM nodes')}</dt><dd>{snap.memory?.domNodes?.toLocaleString() ?? '–'}</dd>
            </dl>
            {#if snap.topRenders.length}
                <div class="sec">{t('Slowest renders (p95)')}</div>
                {#each snap.topRenders as r (r.key)}
                    <div class="kv"><span>{r.key}</span><span class={tone(r.p95, 8, 32)}>{ms(r.p95)} ms ×{r.count}</span></div>
                {/each}
            {/if}
            {#if snap.topIpc.length}
                <div class="sec">{t('IPC (by total time)')}</div>
                {#each snap.topIpc as r (r.key)}
                    <div class="kv"><span>{r.key}</span><span>{ms(r.p95)} ms ×{r.count}</span></div>
                {/each}
            {/if}
            <div class="act">
                <button onclick={save} disabled={busy}>{busy ? t('Saving…') : t('Export JSON')}</button>
                <button onclick={() => { saved = null; resetProfiler(); }}>{t('Reset')}</button>
            </div>
            {#if saved}
                <div class="saved"><span title={saved}>{t('Saved to Downloads')}</span><button onclick={() => saved && revealProfile(saved)}>{t('Show')}</button></div>
            {/if}
        {/if}
    {/if}
</div>

<style>
    .ilp {
        position: fixed; z-index: 900; width: 232px; padding: 8px 10px;
        background: rgba(12, 14, 20, 0.92); color: #e5e7eb; border: 1px solid rgba(255, 255, 255, 0.12);
        border-radius: 10px; font: 11px/1.45 ui-monospace, SFMono-Regular, Menlo, monospace;
        box-shadow: 0 6px 24px rgba(0, 0, 0, 0.35); pointer-events: auto; user-select: none;
    }
    .ilp.collapsed { width: auto; }
    .tr { top: 44px; right: 12px; } .br { bottom: 12px; right: 12px; } .bl { bottom: 12px; left: 12px; } .tl { top: 44px; left: 12px; }
    .hd { display: flex; align-items: center; gap: 6px; }
    .sp { flex: 1; }
    button { background: rgba(255, 255, 255, 0.08); color: inherit; border: 0; border-radius: 5px; padding: 1px 6px; font: inherit; cursor: pointer; }
    button:hover { background: rgba(255, 255, 255, 0.16); }
    button:disabled { opacity: 0.5; cursor: default; }
    .fps { display: flex; align-items: baseline; gap: 4px; margin: 4px 0 2px; }
    .fps canvas { margin-left: auto; width: 120px; height: 26px; align-self: center; }
    .big { font-size: 20px; font-weight: 700; }
    dl { display: grid; grid-template-columns: auto 1fr; gap: 0 8px; margin: 2px 0; }
    dt { opacity: 0.65; } dd { margin: 0; text-align: right; }
    .sec { margin-top: 6px; opacity: 0.65; border-top: 1px solid rgba(255, 255, 255, 0.08); padding-top: 4px; }
    .kv { display: flex; justify-content: space-between; gap: 8px; }
    .kv span:first-child { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .act { display: flex; gap: 6px; margin-top: 8px; }
    .saved { display: flex; justify-content: space-between; align-items: center; margin-top: 6px; color: #86efac; }
    .dim { opacity: 0.6; }
    .ok { color: #4ade80; } .meh { color: #facc15; } .bad { color: #f87171; }
</style>
