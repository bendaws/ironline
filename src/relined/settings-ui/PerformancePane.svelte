<!--
  Settings → Performance. The first settings pane written in Svelte (see
  docs/svelte-migration.md); mounted from SettingsScreen through SvelteIsland.
  Same kit markup as the React panes around it (.sd-card / .sd-row).
-->
<script lang="ts">
    import Sparkles from '@lucide/svelte/icons/sparkles';
    import ImageIcon from '@lucide/svelte/icons/image';
    import Gauge from '@lucide/svelte/icons/gauge';
    import SpellCheck from '@lucide/svelte/icons/spell-check';
    import Code2 from '@lucide/svelte/icons/code-xml';
    import Activity from '@lucide/svelte/icons/activity';
    import PanelTop from '@lucide/svelte/icons/panel-top';
    import FileJson from '@lucide/svelte/icons/file-braces';
    import { t } from '../../i18n';
    import { external } from '../../svelte/external.svelte';
    import Row from '../../svelte/cl/Row.svelte';
    import Toggle from '../../svelte/cl/Toggle.svelte';
    import Button from '../../svelte/cl/Button.svelte';
    import Note from '../../svelte/cl/Note.svelte';
    import { relinedSettingsStore, updateRelinedSettings, type RelinedSettings } from '../settings';
    import { loadProfilerRuntime } from '../profiler/install';
    import type { LiveSnapshot } from '../profiler/recorder';

    const settings = external(relinedSettingsStore.subscribe, relinedSettingsStore.get);
    const perf = $derived<RelinedSettings['performance']>(settings.current.performance ?? { backgroundThrottling: true, reduceMotion: false, lazyMedia: true, spellcheck: true });
    const dev = $derived(settings.current.developer ?? { devtools: false, profiler: false, profilerOverlay: true });
    const setPerf = (patch: Partial<RelinedSettings['performance']>) => updateRelinedSettings({ performance: patch });
    const setDev = (patch: Partial<RelinedSettings['developer']>) => updateRelinedSettings({ developer: patch });

    // Live summary while the profiler runs (the runtime is loaded only when it is on).
    let live = $state<LiveSnapshot | null>(null);
    let saved = $state<string | null>(null);
    let error = $state<string | null>(null);
    let busy = $state(false);

    $effect(() => {
        if (!dev.profiler) { live = null; return; }
        let alive = true;
        let id: ReturnType<typeof setInterval> | undefined;
        void loadProfilerRuntime().then((r) => {
            if (!alive) return;
            const tick = () => { live = r.recorder()?.live() ?? null; };
            tick();
            id = setInterval(tick, 1000);
        });
        return () => { alive = false; if (id) clearInterval(id); };
    });

    async function exportJson() {
        busy = true;
        error = null;
        try {
            const r = await loadProfilerRuntime();
            saved = await r.exportProfile();
            if (!saved) error = t('Turn the profiler on and use the app for a while first.');
        } catch (e) {
            error = (e as Error).message;
        }
        busy = false;
    }

    async function reveal() {
        if (saved) (await loadProfilerRuntime()).revealProfile(saved);
    }

    async function reset() {
        saved = null;
        (await loadProfilerRuntime()).resetProfiler();
    }

    const clock = (v: number) => `${Math.floor(v / 60000)}:${String(Math.floor(v / 1000) % 60).padStart(2, '0')}`;
</script>

<div class="sd-card">
    <h3>{t('Rendering')}</h3>
    <p class="sd-sub">{t('Relined is already lighter than the Electron app; these go further.')}</p>
    <Row first title={t('Reduce motion')} desc="Turn off decorative animations and transitions. Saves CPU and battery on every screen.">
        {#snippet icon()}<Sparkles size={16} />{/snippet}
        <Toggle checked={perf.reduceMotion} onchange={(v) => setPerf({ reduceMotion: v })} label={t('Reduce motion')} />
    </Row>
    <Row title={t('Lazy-load media')} desc="Images and avatars off-screen load and decode only when you scroll to them.">
        {#snippet icon()}<ImageIcon size={16} />{/snippet}
        <Toggle checked={perf.lazyMedia} onchange={(v) => setPerf({ lazyMedia: v })} label={t('Lazy-load media')} />
    </Row>
    <Row title={t('Throttle in background')} desc="Slow timers and rendering while the window is hidden. Turn off only if calls or notifications lag in the background. Takes effect after restart.">
        {#snippet icon()}<Gauge size={16} />{/snippet}
        <Toggle checked={perf.backgroundThrottling} onchange={(v) => setPerf({ backgroundThrottling: v })} label={t('Throttle in background')} />
    </Row>
    <Row title={t('Spellcheck')} desc="Underline misspellings as you type.">
        {#snippet icon()}<SpellCheck size={16} />{/snippet}
        <Toggle checked={perf.spellcheck} onchange={(v) => setPerf({ spellcheck: v })} label={t('Spellcheck')} />
    </Row>
</div>

<div class="sd-card" data-testid="profiler-card">
    <h3>{t('Profiler')}</h3>
    <p class="sd-sub">{t('Measures how smoothly Relined runs: frame rate, freezes, input delay, render and IPC timings, memory and CPU. Nothing you write or read is recorded.')}</p>
    <Row first title={t('Profiler')} desc="Record performance data while you use the app. Recording itself costs well under 1% CPU.">
        {#snippet icon()}<Activity size={16} />{/snippet}
        <Toggle checked={Boolean(dev.profiler)} onchange={(v) => setDev({ profiler: v })} label={t('Profiler')} />
    </Row>
    <Row title={t('Show overlay')} desc="A small live read-out in the corner of the window while the profiler records.">
        {#snippet icon()}<PanelTop size={16} />{/snippet}
        <Toggle checked={dev.profilerOverlay !== false} disabled={!dev.profiler} onchange={(v) => setDev({ profilerOverlay: v })} label={t('Show overlay')} />
    </Row>
    <Row title={t('Export JSON')} desc={live
        ? t('Recording for {time}: {fps} fps, {stalls} stalls, frame p95 {p95} ms.', { time: clock(live.elapsedMs), fps: live.fps, stalls: live.stalls, p95: live.frameP95 })
        : t('Saves everything recorded this session to your Downloads folder as a JSON file.')}>
        {#snippet icon()}<FileJson size={16} />{/snippet}
        <Button variant="ghost" size="sm" disabled={!dev.profiler} onclick={reset}>{t('Reset')}</Button>
        <Button size="sm" disabled={!dev.profiler} loading={busy} onclick={exportJson}>{t('Export JSON')}</Button>
    </Row>
    {#if saved}
        <Note>{t('Saved to {path}', { path: saved })} <button class="underline" onclick={reveal}>{t('Show in folder')}</button></Note>
    {/if}
    {#if error}<Note tone="warn">{error}</Note>{/if}
</div>

<div class="sd-card">
    <h3>{t('Developer')}</h3>
    <p class="sd-sub">{t('For plugin authors.')}</p>
    <Row first title={t('Developer tools')} desc="Allow opening the web inspector (right-click → Inspect). Takes effect after restart.">
        {#snippet icon()}<Code2 size={16} />{/snippet}
        <Toggle checked={Boolean(dev.devtools)} onchange={(v) => setDev({ devtools: v })} label={t('Developer tools')} />
    </Row>
</div>
