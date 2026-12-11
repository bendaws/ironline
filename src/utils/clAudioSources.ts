/**
 * Lazy loaders for the new audio engine's worklet source and WASM, same reason as speexSources.ts: nothing here may
 * enter the boot chunk (the WASM as base64 is 1.7 MB); the first call that selects the engine pulls it in.
 */

// Relined: see fetchClAudioWasm().
import clAudioWasmUrl from '../audio/engine/cl_audio.wasm?url';

let workletSource: Promise<string> | null = null;
let wasmBytes: Promise<() => ArrayBuffer> | null = null;

// Relined: fetch the real .wasm (3.9 MB) instead of importing it as 5.2 MB of base64 JS that would stay alive in
// the renderer for the rest of the session. The base64 module stays as the fallback (and for Node-based tests).

async function fetchClAudioWasm(): Promise<() => ArrayBuffer> {
    if (import.meta.env.MODE !== 'test') {
        try {
            const res = await fetch(clAudioWasmUrl);
            if (!res.ok) throw new Error(`HTTP ${res.status}`);
            const buf = await res.arrayBuffer();
            return () => buf.slice(0);
        } catch (e) {
            console.warn('[cl-audio] wasm fetch failed, using the inline copy', e);
        }
    }
    return (await import('./clAudioWasm')).clAudioWasmBytes;
}

export function loadClAudioWorkletSource(): Promise<string> {
    if (!workletSource) {
        workletSource = import('./clAudioWorkletSource').then(m => m.CL_AUDIO_WORKLET_SOURCE);
        workletSource.catch(() => { workletSource = null; });
    }
    return workletSource;
}

/** A fresh copy of the engine's WASM bytes each call (the worklet gets its own via processorOptions). */
export async function loadClAudioWasmBytes(): Promise<ArrayBuffer> {
    if (!wasmBytes) {
        wasmBytes = fetchClAudioWasm();
        wasmBytes.catch(() => { wasmBytes = null; });
    }
    return (await wasmBytes)();
}
