/**
 * Mounting a Svelte component somewhere the app does not own the DOM yet — inside
 * a React tree (SvelteIsland.tsx) or straight onto document.body (the profiler
 * overlay). Props live in one `$state` object, so `update()` re-renders only the
 * parts of the component that read the changed props.
 */
import { mount, unmount, type Component } from 'svelte';

export interface Island<P> {
    update(props: Partial<P>): void;
    destroy(): void;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function mountIsland<P extends Record<string, any>>(component: Component<P>, target: Element, props: P): Island<P> {
    const state = $state(props);
    let instance: Record<string, unknown> | null = mount(component, { target, props: state });
    return {
        update(next) {
            for (const k in next) {
                if (!Object.is(state[k], next[k])) (state as Record<string, unknown>)[k] = next[k];
            }
        },
        destroy() {
            if (instance) void unmount(instance);
            instance = null;
        },
    };
}
