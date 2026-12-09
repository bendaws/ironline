/**
 * Types for the `ironline` global available to Ironline plugins.
 *
 * Plugins run in an isolated Web Worker: there is no DOM, no `fetch`, no
 * `localStorage`/`indexedDB`, no `WebSocket`, and no access to the app. All
 * interaction goes through this object, and each area is gated by a permission
 * the user approves (listed next to each member).
 *
 * Reference it from a TypeScript plugin with:
 *   /// <reference path="../ironline.d.ts" />
 */

declare namespace Ironline {
    type Permission =
        | 'messages:read'
        | 'messages:transform'
        | 'ui:css'
        | 'ui:settings'
        | 'ui:commands'
        | 'ui:toast'
        | 'notifications'
        | 'storage';

    interface Manifest {
        /** 3–64 chars of a–z, 0–9, '-', '.'; e.g. "com.example.word-filter". */
        id: string;
        name: string;
        /** semver */
        version: string;
        description?: string;
        author?: string;
        /** Script to run, relative to the plugin folder. Default "index.js". */
        main?: string;
        permissions?: Permission[];
        /** Bare host names `ironline.net.fetch` may reach (https only). */
        network?: string[];
        /** Semver range of Ironline versions this plugin supports, e.g. ">=0.1". */
        ironline?: string;
    }

    /** 'dm' = direct/group message, 'channel' = server channel. */
    type Kind = 'dm' | 'channel';

    interface TextMessage {
        readonly text: string;
        readonly kind: Kind;
    }

    type SettingField =
        | { key: string; label: string; type: 'boolean'; default?: boolean; description?: string }
        | { key: string; label: string; type: 'string'; default?: string; description?: string; placeholder?: string }
        | { key: string; label: string; type: 'number'; default?: number; description?: string; min?: number; max?: number }
        | { key: string; label: string; type: 'select'; default?: string; description?: string; options: Array<{ value: string; label: string }> };

    interface Command {
        /** Typed as /name in the message box. */
        name: string;
        description?: string;
        /**
         * Return the text to send in place of the command, or nothing to send
         * nothing. `args` is everything after "/name ".
         */
        run(args: string, ctx: { kind: Kind }): string | void | Promise<string | void>;
    }

    interface FetchResponse {
        status: number;
        contentType: string;
        /** Response body decoded as UTF-8. Responses over 8 MB are rejected. */
        body: string;
    }

    interface Api {
        readonly manifest: Readonly<Manifest>;
        /** Permissions the user actually granted (may be fewer than requested). */
        readonly permissions: readonly Permission[];

        /** Prints to the developer console, prefixed with your plugin id. */
        log(...args: unknown[]): void;

        /** `storage` — private JSON storage, encrypted at rest. Keys may not start with "__". */
        readonly storage: {
            get<T = unknown>(key: string): Promise<T | null>;
            set(key: string, value: unknown): Promise<void>;
            delete(key: string): Promise<void>;
        };

        readonly messages: {
            /** `messages:read` — every decrypted incoming text message. */
            onReceive(cb: (msg: TextMessage) => void): void;
            /** `messages:read` — every outgoing text message, after transforms. */
            onSend(cb: (msg: TextMessage) => void): void;
            /**
             * `messages:transform` — rewrite outgoing text before it is
             * encrypted. Return a string to replace the text, or nothing to
             * leave it. Each plugin gets 500 ms; slower transforms are skipped.
             */
            addTransform(fn: (msg: TextMessage) => string | void | Promise<string | void>): void;
        };

        /** `ui:commands` */
        readonly commands: {
            register(cmd: Command): void;
        };

        readonly ui: {
            /** `ui:css` — inject CSS into the app. Returns an id for removeCss. */
            addCss(css: string): Promise<number>;
            removeCss(id: number): Promise<void>;
            /** `ui:toast` — a small in-app pop-up. */
            toast(text: string, opts?: { kind?: 'info' | 'success' | 'error' }): Promise<void>;
        };

        /** `ui:settings` — a settings panel under Settings → Ironline → Plugins. */
        readonly settings: {
            define(schema: SettingField[]): Promise<void>;
            get<T extends Record<string, unknown> = Record<string, unknown>>(): Promise<T>;
            onChange(cb: (values: Record<string, unknown>) => void): void;
        };

        /** `notifications` — a desktop notification. */
        notify(title: string, body?: string): Promise<void>;

        /** Requires the host to be listed in the manifest's `network`. https only, no redirects. */
        readonly net: {
            fetch(url: string, init?: { method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'; body?: string }): Promise<FetchResponse>;
        };

        /** Runs when the plugin is disabled or reloaded. */
        onUnload(cb: () => void): void;
    }
}

declare const ironline: Ironline.Api;
