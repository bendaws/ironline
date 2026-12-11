<!-- Svelte port of components/cl/ClNote.tsx. -->
<script lang="ts">
    import type { Snippet } from 'svelte';
    let { tone = 'info', children }: { tone?: 'info' | 'warn'; children: Snippet } = $props();
    const TONE = {
        info: { box: 'border-white/[0.06] bg-white/[0.02]', icon: 'text-cl-lume/80' },
        warn: { box: 'border-cl-glow/25 bg-cl-glow/[0.06]', icon: 'text-cl-glow' },
    } as const;
</script>

<div role="note" data-tone={tone} class="flex max-w-full w-fit items-start gap-2 rounded-lg border px-3 py-2 {TONE[tone].box}">
    <svg class="mt-px h-4 w-4 shrink-0 {TONE[tone].icon}" viewBox="0 0 24 24" fill="none" stroke="currentColor"
        stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        {#if tone === 'warn'}
            <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z" />
            <path d="M12 9v4" /><path d="M12 17h.01" />
        {:else}
            <circle cx="12" cy="12" r="10" /><path d="M12 16v-4" /><path d="M12 8h.01" />
        {/if}
    </svg>
    <div class="m-0 min-w-0 flex-1 text-[12px] leading-[1.45] text-cl-muted [text-wrap:pretty]">{@render children()}</div>
</div>
