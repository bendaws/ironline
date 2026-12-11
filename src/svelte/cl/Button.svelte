<!-- Svelte port of components/ClButton.tsx (the variants Relined's own screens use): same .clb kit markup and the same press physics (wireClButton). -->
<script lang="ts">
    import type { Snippet } from 'svelte';
    import { wireClButton } from '../../utils/clPhysics';

    interface Props {
        onclick?: (e: MouseEvent) => void;
        variant?: 'primary' | 'ghost' | 'danger' | 'ok';
        size?: 'sm' | 'lg';
        icon?: boolean;
        disabled?: boolean;
        loading?: boolean;
        /** Accessible name and hover hint (the React version's tooltip is not ported yet). */
        label?: string;
        children: Snippet;
    }
    let { onclick, variant = 'primary', size, icon = false, disabled = false, loading = false, label, children }: Props = $props();
    const ghost = $derived(variant === 'ghost');
    const off = $derived(disabled || loading);

    function physics(node: HTMLElement) {
        return wireClButton(node);
    }
</script>

<span
    {@attach physics}
    title={label}
    class={['cl-kit clb', ghost && 'clb--ghost', variant === 'danger' && 'clb--danger', variant === 'ok' && 'clb--ok',
        size === 'sm' && 'clb--sm', size === 'lg' && 'clb--lg', icon && 'clb--icon', disabled && 'dis', loading && 'load']}
>
    {#if !ghost}<i class="l l2"></i><i class="l l1"></i>{/if}
    <button
        type="button"
        class="cap"
        disabled={off}
        aria-disabled={disabled || undefined}
        aria-busy={loading || undefined}
        aria-label={label}
        onclick={off ? undefined : onclick}
    >
        {#if loading}<span class="ldots"><i></i><i></i><i></i></span>{:else}<span>{@render children()}</span>{/if}
        <i class="bloom"></i>
    </button>
</span>
