/* Ironline plugin runtime — runs first inside every plugin's Web Worker.
 *
 * 1. Strips every ambient capability a worker has (network, storage,
 *    nested workers, dynamic script loading) so the plugin can only act
 *    through the `ironline` object below.
 * 2. Defines `ironline`, whose calls are RPCs to the host broker
 *    (src/ironline/plugins/host.ts), which checks permissions.
 *
 * Plain JS on purpose: it is loaded as text (`?raw`) and must not depend on
 * bundler helpers.
 */
'use strict';
(function () {
    var post = self.postMessage.bind(self);
    var on = self.addEventListener.bind(self);

    var BLOCKED = [
        'fetch', 'XMLHttpRequest', 'WebSocket', 'EventSource', 'WebTransport', 'importScripts',
        'Worker', 'SharedWorker', 'indexedDB', 'caches', 'BroadcastChannel', 'RTCPeerConnection',
        'RTCDataChannel', 'Request', 'Response', 'navigator', 'serviceWorker', 'FileReaderSync',
        'cookieStore', 'storageFoundation',
    ];
    for (var i = 0; i < BLOCKED.length; i++) {
        var k = BLOCKED[i];
        for (var o = self; o; o = Object.getPrototypeOf(o)) {
            try { delete o[k]; } catch (e) { /* non-configurable */ }
        }
        try { Object.defineProperty(self, k, { value: undefined, writable: false, configurable: false }); } catch (e) { /* ignore */ }
    }
    // Only this runtime may talk to the broker: remove postMessage everywhere it
    // can be reached (own property AND the prototype chain, or
    // Object.getPrototypeOf(self).postMessage.call(self, …) would still work).
    for (var po = self; po; po = Object.getPrototypeOf(po)) {
        try { delete po.postMessage; } catch (e) { /* ignore */ }
    }
    try { Object.defineProperty(self, 'postMessage', { value: undefined, writable: false, configurable: false }); } catch (e) { /* ignore */ }

    var seq = 0;
    var pending = new Map();
    var handlers = { receive: [], send: [], transform: [], commands: new Map(), settings: [], unload: [] };

    function call(method, args) {
        return new Promise(function (resolve, reject) {
            var id = ++seq;
            pending.set(id, { resolve: resolve, reject: reject });
            post({ t: 'call', id: id, method: method, args: args || [] });
        });
    }

    function freezeDeep(v) {
        if (v && typeof v === 'object') { Object.freeze(v); Object.keys(v).forEach(function (k) { freezeDeep(v[k]); }); }
        return v;
    }

    var ironline = {
        manifest: null,
        permissions: [],
        log: function () { call('log', Array.prototype.slice.call(arguments).map(String)); },
        storage: {
            get: function (key) { return call('storage.get', [String(key)]).then(function (v) { return v == null ? null : JSON.parse(v); }); },
            set: function (key, value) { return call('storage.set', [String(key), JSON.stringify(value)]); },
            delete: function (key) { return call('storage.set', [String(key), null]); },
        },
        messages: {
            /** cb({ text, kind }) for every decrypted incoming text message. */
            onReceive: function (cb) { handlers.receive.push(cb); call('subscribe', ['receive']); },
            /** cb({ text, kind }) for every outgoing text message (after transforms). */
            onSend: function (cb) { handlers.send.push(cb); call('subscribe', ['send']); },
            /** fn({ text, kind }) → new text (string) or undefined to leave it. */
            addTransform: function (fn) { handlers.transform.push(fn); call('subscribe', ['transform']); },
        },
        commands: {
            /** /name args → run(args, ctx) returns the text to send instead. */
            register: function (cmd) {
                if (!cmd || typeof cmd.name !== 'string' || typeof cmd.run !== 'function') throw new TypeError('command needs { name, run }');
                handlers.commands.set(cmd.name.toLowerCase(), cmd);
                call('commands.register', [cmd.name, String(cmd.description || '')]);
            },
        },
        ui: {
            addCss: function (css) { return call('ui.addCss', [String(css)]); },
            removeCss: function (id) { return call('ui.removeCss', [id]); },
            toast: function (text, opts) { return call('ui.toast', [String(text), (opts && opts.kind) || 'info']); },
        },
        settings: {
            /** Declare a settings panel: [{ key, label, type: 'boolean'|'string'|'number'|'select', default, options? }] */
            define: function (schema) { return call('settings.define', [schema]); },
            get: function () { return call('settings.get', []); },
            onChange: function (cb) { handlers.settings.push(cb); },
        },
        notify: function (title, body) { return call('notify', [String(title), String(body || '')]); },
        net: {
            fetch: function (url, init) { return call('net.fetch', [String(url), init || {}]); },
        },
        onUnload: function (cb) { handlers.unload.push(cb); },
    };

    // Called by the host-generated worker script before the plugin's code runs
    // (no eval: the plugin code is part of the worker script itself).
    self.__ironlineInit = function (manifest, permissions) {
        ironline.manifest = freezeDeep(manifest);
        ironline.permissions = freezeDeep(permissions.slice());
        Object.freeze(ironline.messages); Object.freeze(ironline.storage); Object.freeze(ironline.ui);
        Object.freeze(ironline.commands); Object.freeze(ironline.settings); Object.freeze(ironline.net);
        Object.freeze(ironline);
        Object.defineProperty(self, 'ironline', { value: ironline, writable: false, configurable: false });
        delete self.__ironlineInit;
    };
    self.__ironlineDone = function (err) {
        post(err ? { t: 'error', message: String(err && err.stack || err) } : { t: 'ready' });
        delete self.__ironlineDone;
    };

    function runAll(list, arg) {
        for (var i = 0; i < list.length; i++) { try { list[i](arg); } catch (e) { ironline.log('handler error: ' + (e && e.stack || e)); } }
    }

    on('message', function (ev) {
        var m = ev.data;
        if (!m || typeof m !== 'object') return;
        if (m.t === 'result') {
            var p = pending.get(m.id);
            if (!p) return;
            pending.delete(m.id);
            if (m.error) p.reject(new Error(m.error)); else p.resolve(m.value);
        } else if (m.t === 'event') {
            if (m.name === 'receive') runAll(handlers.receive, freezeDeep(m.payload));
            else if (m.name === 'send') runAll(handlers.send, freezeDeep(m.payload));
            else if (m.name === 'settings') runAll(handlers.settings, freezeDeep(m.payload));
            else if (m.name === 'unload') runAll(handlers.unload);
        } else if (m.t === 'transform') {
            Promise.resolve().then(async function () {
                var text = m.payload.text;
                for (var i = 0; i < handlers.transform.length; i++) {
                    var r = await handlers.transform[i]({ text: text, kind: m.payload.kind });
                    if (typeof r === 'string') text = r;
                }
                return text;
            }).then(function (text) { post({ t: 'transformed', id: m.id, text: text }); },
                function (e) { post({ t: 'transformed', id: m.id, error: String(e) }); });
        } else if (m.t === 'command') {
            var cmd = handlers.commands.get(m.name);
            Promise.resolve().then(function () { return cmd ? cmd.run(m.args, { kind: m.kind }) : undefined; })
                .then(function (text) { post({ t: 'commanded', id: m.id, text: typeof text === 'string' ? text : null }); },
                    function (e) { post({ t: 'commanded', id: m.id, error: String(e) }); });
        }
    });
})();
