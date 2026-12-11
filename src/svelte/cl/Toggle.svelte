<!-- Svelte port of components/cl/ClToggle.tsx: the same kit markup (.clt + .tsh/.trk/.knob), so the kit CSS styles it unchanged. -->
<script lang="ts">
    import { playIco } from '../../utils/clPhysics';
    import { bumpStreak, firesAt, type Streak } from '../../utils/eggStreak';

    interface Props {
        checked: boolean;
        onchange: (v: boolean) => void;
        disabled?: boolean;
        class?: string;
        label?: string;
        describedby?: string;
    }
    let { checked, onchange, disabled = false, class: cls = '', label, describedby }: Props = $props();

    /** Flips within this window keep the streak alive (catalog: 6 in 3s). */
    const JIG_WINDOW_MS = 3000;
    const JIG_AT = 6;
    let knob: HTMLSpanElement | undefined = $state();
    let streak: Streak | undefined;
    let jigged = false;

    function click() {
        if (disabled) return;
        const next = !checked;
        onchange(next);
        // Knob jig only when the flip lands ON (see ClToggle.tsx for why).
        streak = bumpStreak(streak, Date.now(), JIG_WINDOW_MS);
        if (next && firesAt(streak, JIG_AT) && !jigged) {
            jigged = true;
            playIco(knob ?? null, 'jig');
        }
    }
</script>

<span class="cl-kit" style="display: contents">
    <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-label={label}
        aria-describedby={describedby}
        {disabled}
        onclick={click}
        class={['clt', checked && 'on', cls]}
        style={disabled ? 'opacity: 0.4; cursor: not-allowed' : undefined}
    >
        <span class="tsh"></span>
        <span class="trk"></span>
        <span class="knob" bind:this={knob}></span>
    </button>
</span>
