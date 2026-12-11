# Writing Relined plugins

A plugin is a folder:

```
my-plugin/
  manifest.json
  index.js        (or whatever "main" names)
```

Install it from **Settings → Relined → Plugins → Install from folder**, or drop the folder into the
plugins folder (**Open plugins folder**) and press **Refresh**. Enabling a plugin shows the user exactly
what it asked for. Nothing runs until they approve.

## manifest.json

```json
{
  "id": "com.example.word-filter",
  "name": "Word filter",
  "version": "1.0.0",
  "description": "Replaces words you choose in messages you send.",
  "author": "You",
  "main": "index.js",
  "relined": ">=0.1.0",
  "permissions": ["messages:transform", "ui:settings"],
  "network": ["api.example.com"]
}
```

| Field | |
|---|---|
| `id` | 3–64 chars: `a-z 0-9 - .` Must be unique. |
| `version` | semver |
| `main` | script inside the folder, default `index.js`, max 4 MB |
| `relined` (or `relined`) | optional semver range; the plugin won't load on other versions |
| `permissions` | see below |
| `network` | bare host names `relined.net.fetch` may call (https only) |

## Permissions

| Permission | Grants |
|---|---|
| `messages:read` | `messages.onReceive` / `onSend`: decrypted text of messages |
| `messages:transform` | `messages.addTransform`: rewrite outgoing text before encryption |
| `ui:commands` | `commands.register`: `/commands` in the message box |
| `ui:css` | `ui.addCss` / `removeCss` |
| `ui:toast` | `ui.toast` |
| `ui:settings` | `settings.define` / `get` / `onChange`: a panel under the plugin's row |
| `notifications` | `notify`: desktop notifications |
| `storage` | `storage.get/set/delete`: private JSON storage, encrypted at rest |
| `network` hosts | `net.fetch` to those hosts only (https, no redirects, 8 MB cap) |

If a plugin calls something it wasn't granted, the call rejects with an error. If an update asks for
more permissions, it stays at its old grant until the user approves the new ones.

## The sandbox

Each plugin runs in its own Web Worker. Before your code runs, Relined removes `fetch`,
`XMLHttpRequest`, `WebSocket`, `importScripts`, `indexedDB`, `caches`, nested workers, `postMessage`
and similar globals. There is no DOM. The only way out is the frozen `relined` object (also reachable as `relined`, its name before the rename), and every call
is permission-checked by the host.

Plugins only ever see **plain-text chat messages** (`{ text, kind }`, where `kind` is `'dm'` or `'channel'`), never
keys, attachments, tokens or other message types.

`messages:read` is still powerful: end-to-end encryption protects messages from the server, not from
code the user runs. Ask for it only if you need it.

## API

Full typed reference: [`plugin-sdk/relined.d.ts`](plugin-sdk/relined.d.ts).

```js
relined.commands.register({
    name: 'shrug',
    description: 'Append ¯\\_(ツ)_/¯',
    run: (args) => `${args} ¯\\_(ツ)_/¯`.trim(),
});

relined.messages.addTransform(({ text }) => text.replace(/\bteh\b/g, 'the'));

relined.settings.define([{ key: 'loud', label: 'Shout', type: 'boolean', default: false }]);
relined.settings.onChange((v) => relined.log('settings now', v));

// No top-level await (the script isn't a module); use an async function.
(async () => {
    const n = (await relined.storage.get('count')) ?? 0;
    await relined.storage.set('count', n + 1);
})();

relined.onUnload(() => { /* clean up */ });
```

Transforms have **500 ms** per plugin. If yours is slower or throws, the message is sent with that
plugin's change skipped.

## Plain JS or TypeScript

The script runs as a classic script, so `import`/`export` statements aren't available. Bundle to an IIFE.
The [template](plugin-sdk/template) does that with esbuild:

```bash
cp -R plugin-sdk/template my-plugin && cd my-plugin
npm install
npm run build      # → dist/index.js (manifest "main" already points there)
```

## Examples

- [`plugin-sdk/examples/shrug`](plugin-sdk/examples/shrug): three `/commands`, `ui:commands` only.
- [`plugin-sdk/examples/word-filter`](plugin-sdk/examples/word-filter): an outgoing transform with a
  settings panel.

## Debugging

Turn on **Settings → Relined → Performance → Developer tools**, restart, then right-click → Inspect.
`relined.log(...)` prints as `[plugin:<id>]`. A crashing plugin shows its error on its row in
Settings. **Safe mode** stops every plugin at once.
