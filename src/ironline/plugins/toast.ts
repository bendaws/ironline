/** Minimal toast stack for plugin messages (Ironline-owned DOM, not upstream's). */
let root: HTMLDivElement | null = null;

export function showToast(text: string, kind: 'info' | 'success' | 'error', source?: string): void {
    if (!root) {
        root = document.createElement('div');
        root.className = 'ironline-toasts';
        root.setAttribute('role', 'status');
        root.setAttribute('aria-live', 'polite');
        document.body.appendChild(root);
    }
    const el = document.createElement('div');
    el.className = `ironline-toast ironline-toast--${kind}`;
    if (source) {
        const s = document.createElement('span');
        s.className = 'ironline-toast__src';
        s.textContent = source;
        el.appendChild(s);
    }
    el.appendChild(document.createTextNode(text));
    root.appendChild(el);
    while (root.childElementCount > 4) root.firstElementChild?.remove();
    setTimeout(() => { el.classList.add('is-leaving'); setTimeout(() => el.remove(), 200); }, 4500);
}
