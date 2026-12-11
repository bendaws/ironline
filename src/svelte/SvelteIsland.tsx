/**
 * Renders a Svelte component inside the React tree — the bridge for moving the
 * UI to Svelte one screen at a time (docs/svelte-migration.md). The host is a
 * `display: contents` element, so the Svelte markup lays out as if it were a
 * direct child of the React parent.
 *
 * Props are pushed on every React render; only the ones that changed (Object.is)
 * reach the component, and Svelte re-renders just the markup that reads them.
 * Pass callbacks as stable references where you can, or each React render will
 * hand the component a "new" one (harmless, just extra work).
 */
import { useLayoutEffect, useRef } from 'react';
import type { Component } from 'svelte';
import { mountIsland, type Island } from './island.svelte';

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function SvelteIsland<P extends Record<string, any>>({ component, props }: { component: Component<P>; props: P }) {
    const host = useRef<HTMLDivElement>(null);
    const island = useRef<Island<P> | null>(null);

    useLayoutEffect(() => {
        island.current = mountIsland(component, host.current!, props);
        return () => {
            island.current?.destroy();
            island.current = null;
        };
        // Remounts only when the component itself changes; prop changes go through update().
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [component]);

    useLayoutEffect(() => {
        island.current?.update(props);
    });

    return <div ref={host} style={{ display: 'contents' }} />;
}

export default SvelteIsland;
