/**
 * Read a framework-neutral store (the `{ subscribe, get }` shape the app's
 * useSyncExternalStore hooks use) from a Svelte component:
 *
 *     const settings = external(relinedSettingsStore.subscribe, relinedSettingsStore.get);
 *     {settings.current.closeToTray}
 *
 * Subscribes only while something is reading `.current` inside an effect or
 * the template, and unsubscribes when the last reader goes away.
 */
import { createSubscriber } from 'svelte/reactivity';

export function external<T>(subscribe: (onChange: () => void) => () => void, get: () => T): { readonly current: T } {
    const track = createSubscriber((update) => subscribe(update));
    return {
        get current() {
            track();
            return get();
        },
    };
}
