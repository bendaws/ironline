// Svelte 5 (runes). Relined is moving its UI from React to Svelte one piece at
// a time; see docs/svelte-migration.md. TypeScript in <script lang="ts"> goes
// through Vite's esbuild via vitePreprocess.
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';

export default {
    preprocess: vitePreprocess(),
    compilerOptions: {
        runes: true,
    },
};
