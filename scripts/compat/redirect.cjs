// Preload for the interop check: the upstream engine in electron/ requires
// './storage' (Electron's encrypted store). Point it at a JSON-file stub.
const Module = require('node:module');
const path = require('node:path');
const stub = path.join(__dirname, 'storage-stub.ts');
const orig = Module._resolveFilename;
Module._resolveFilename = function (request, parent, ...rest) {
    if (request === './storage' && parent && /[\\/]electron[\\/][^\\/]+\.ts$/.test(parent.filename)) return stub;
    return orig.call(this, request, parent, ...rest);
};
