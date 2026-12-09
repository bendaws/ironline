# Upstream TypeScript reference (test-only)

These are unmodified copies of Cipherline Desktop's Electron main-process modules
(`apps/desktop/electron/`). **Ironline does not ship them** — the real backend is the
Rust port in `src-tauri/`. They are kept because:

- upstream's renderer tests (`src/**/*.test.ts`) use them as a real crypto/storage
  engine, so those tests keep running unchanged;
- `scripts/compat/` runs them against the Rust port to prove both speak the same
  wire format (`npm run test:compat`);
- `preload.ts` is the input to `scripts/gen-bridge.mjs`.

When syncing a new Cipherline release, refresh this folder from upstream first.
