<!-- A settings row (.sd-row): icon tile, title + description, trailing controls. Same markup as the React Row in RelinedPanes.tsx. -->
<script lang="ts">
    import type { Snippet } from 'svelte';
    interface Props { title: string; desc?: string; first?: boolean; labels?: string[]; icon: Snippet; children?: Snippet }
    let { title, desc, first = false, labels, icon, children }: Props = $props();
</script>

<div class="sd-row" style={first ? 'border-top: none' : undefined} data-labels={labels?.join('|') || title}>
    <span class="sd-tile">{@render icon()}</span>
    <div class="sd-rl">
        <b>{title}</b>
        {#if desc}<span>{desc}</span>{/if}
    </div>
    {#if children}<div class="sd-rc">{@render children()}</div>{/if}
</div>
