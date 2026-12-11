// The Svelte kit primitives must produce the same markup as their React
// originals, since both are styled by the same kit CSS.
import { describe, expect, it, vi } from 'vitest';

vi.mock('../../utils/clPhysics', () => ({ playIco: () => {}, wireClButton: () => () => {} }));
import { render } from 'svelte/server';
import { createRawSnippet } from 'svelte';
import Toggle from './Toggle.svelte';
import Button from './Button.svelte';
import Note from './Note.svelte';

const text = (s: string) => createRawSnippet(() => ({ render: () => `<span>${s}</span>` }));

describe('svelte kit primitives', () => {
    it('Toggle renders the .clt switch', () => {
        const { body } = render(Toggle, { props: { checked: true, onchange: () => {}, label: 'Reduce motion' } });
        expect(body).toContain('role="switch"');
        expect(body).toContain('aria-checked="true"');
        expect(body).toMatch(/class="clt on/);
        expect(body).toContain('class="knob"');
        const off = render(Toggle, { props: { checked: false, onchange: () => {}, disabled: true } }).body;
        expect(off).toContain('aria-checked="false"');
        expect(off).toContain('disabled');
    });

    it('Button renders the .clb wrapper with variant classes', () => {
        const { body } = render(Button, { props: { variant: 'ghost', size: 'sm', children: text('Go') } });
        expect(body).toMatch(/class="cl-kit clb clb--ghost clb--sm/);
        expect(body).not.toContain('class="l l2"');
        expect(body).toContain('class="cap"');
        const primary = render(Button, { props: { loading: true, children: text('Go') } }).body;
        expect(primary).toContain('class="l l2"');
        expect(primary).toContain('ldots');
        expect(primary).toContain('aria-busy="true"');
    });

    it('Note renders a role=note with its tone', () => {
        const { body } = render(Note, { props: { tone: 'warn', children: text('Careful') } });
        expect(body).toContain('role="note"');
        expect(body).toContain('data-tone="warn"');
        expect(body).toContain('Careful');
    });
});
