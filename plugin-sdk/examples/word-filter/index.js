// Rewrites outgoing messages before they are encrypted, with a settings panel.
// Shows: messages.addTransform, settings.define/get/onChange, ui.toast.

let rules = [];

function parse(list) {
    // "darn=dang, heck" → [{ re: /\bdarn\b/gi, to: 'dang' }, { re: /\bheck\b/gi, to: '****' }]
    return String(list || '')
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
        .map((entry) => {
            const [word, to] = entry.split('=').map((s) => s.trim());
            const escaped = word.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
            return { re: new RegExp(`\\b${escaped}\\b`, 'gi'), to: to ?? '*'.repeat(word.length) };
        });
}

function apply(values) {
    rules = values.enabled === false ? [] : parse(values.words);
}

ironline.settings.define([
    { key: 'enabled', label: 'Filter outgoing messages', type: 'boolean', default: true },
    {
        key: 'words', label: 'Words', type: 'string', default: 'darn=dang',
        description: 'Comma-separated. Use word=replacement, or just word to mask it with *.',
        placeholder: 'darn=dang, heck',
    },
]).then(() => ironline.settings.get()).then(apply);

ironline.settings.onChange((values) => {
    apply(values);
    ironline.ui.toast('Word filter updated', { kind: 'success' });
});

ironline.messages.addTransform(({ text }) => {
    let out = text;
    for (const { re, to } of rules) out = out.replace(re, to);
    return out === text ? undefined : out;
});
