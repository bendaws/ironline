/**
 * Settings → Ironline (General / Plugins / Performance).
 *
 * Built only from upstream's settings primitives (.sd-card / .sd-row /
 * ClToggle / ClButton / ClNote) so it is visually indistinguishable from the
 * Cipherline panes around it.
 */
import React, { useCallback, useEffect, useState, useSyncExternalStore } from 'react';
import { Bell, FolderOpen, HardDriveDownload, KeyRound, LayoutPanelLeft, MonitorSmartphone, Puzzle, RefreshCw, ShieldAlert, Sparkles, Image as ImageIcon, SpellCheck, Trash2, Gauge, Code2 } from 'lucide-react';
import { ClButton, ClInput, ClNote, ClSelect, ClToggle } from '../../components/cl';
import { ipcInvoke } from '../bridge/electron-shim';
import { ironlineSettingsStore, updateIronlineSettings } from '../settings';
import {
    pluginStore, refreshPlugins, reloadPlugin, setPluginSetting, pluginSettingValues,
    type PluginInfo, type SettingField,
} from '../plugins/host';
import { IronlineMark } from '../branding/IronlineMark';
import { t, tx } from '../../i18n';

const PERMISSION_TEXT: Record<string, string> = {
    get 'messages:read'() { return t('Read your decrypted messages (incoming and outgoing text)'); },
    get 'messages:transform'() { return t('Rewrite messages you send before they are encrypted'); },
    get 'ui:css'() { return t('Change how the app looks (custom CSS)'); },
    get 'ui:settings'() { return t('Add its own settings panel here'); },
    get 'ui:commands'() { return t('Add /commands to the message box'); },
    get 'ui:toast'() { return t('Show small in-app pop-ups'); },
    get 'notifications'() { return t('Show desktop notifications'); },
    get 'storage'() { return t('Keep its own private data on this device'); },
};
const SENSITIVE = new Set(['messages:read', 'messages:transform']);

function useSettings() {
    return useSyncExternalStore(ironlineSettingsStore.subscribe, ironlineSettingsStore.get);
}

const Row: React.FC<{ icon: React.ReactNode; title: string; desc?: React.ReactNode; first?: boolean; labels?: string[]; children?: React.ReactNode }> =
    ({ icon, title, desc, first, labels, children }) => (
        <div className="sd-row" style={first ? { borderTop: 'none' } : undefined} data-labels={labels?.join('|') || title}>
            <span className="sd-tile">{icon}</span>
            <div className="sd-rl">
                <b>{title}</b>
                {desc && <span>{desc}</span>}
            </div>
            {children && <div className="sd-rc">{children}</div>}
        </div>
    );

const ToggleRow: React.FC<{ icon: React.ReactNode; title: string; desc?: React.ReactNode; first?: boolean; checked: boolean; onChange: (v: boolean) => void }> =
    ({ checked, onChange, ...row }) => (
        <Row {...row}><ClToggle checked={checked} onChange={onChange} aria-label={row.title} /></Row>
    );

// ── General ────────────────────────────────────────────────────────────────

interface About { version: string; tauri: string; os: string; arch: string; userData: string; keyProtection: { level: string; backend: string; reason: string | null } }

export const IronlineGeneralPane: React.FC = () => {
    const s = useSettings();
    const [about, setAbout] = useState<About | null>(null);
    useEffect(() => { ipcInvoke<About>('ironline:about').then(setAbout).catch(() => {}); }, []);
    const weakKeys = Boolean(about && about.keyProtection.level !== 'os_keystore');
    const unsignedMac = about?.keyProtection.reason === 'unsigned_build';

    return (
        <>
            <div className="sd-card">
                <h3>{t('Behaviour')}</h3>
                <p className="sd-sub">{t('How Ironline sits on your desktop.')}</p>
                <ToggleRow first icon={<LayoutPanelLeft size={16} />} title={t('Close to tray')}
                    desc="Closing the window keeps Ironline running in the tray so messages still arrive."
                    checked={s.closeToTray !== false} onChange={(v) => updateIronlineSettings({ closeToTray: v })} />
                <ToggleRow icon={<Bell size={16} />} title={t('Desktop notifications')}
                    desc="Let Ironline show OS notifications. Per-conversation rules still apply."
                    checked={s.notifications?.enabled !== false} onChange={(v) => updateIronlineSettings({ notifications: { enabled: v } })} />
            </div>

            <div className="sd-card">
                <h3>{t('Key protection')}</h3>
                <p className="sd-sub">{t('Where this device keeps the key that unlocks your encrypted history.')}</p>
                <Row first icon={<KeyRound size={16} />} title={t('Key protection')}
                    desc={about ? (unsignedMac
                        ? t('This build isn’t signed with a developer certificate, so macOS would ask for your login password every time it opened. The key is kept in a file only your user account can read instead.')
                        : weakKeys
                        ? t('Your OS keystore was not reachable, so the key is in a file only your user account can read.')
                        : t('Stored in your operating system’s keystore ({backend}).', { backend: about.keyProtection.backend })) : t('Checking…')} />
                {weakKeys && <ClNote tone="warn">{unsignedMac
                    ? t('Any program running as you could read that file. A build signed with a Developer ID keeps the key in the Keychain without asking each time.')
                    : t('Any program running as you could read that file. On Linux, installing a Secret Service provider (GNOME Keyring or KWallet) fixes this on the next start.')}</ClNote>}
            </div>

            <div className="sd-card">
                <h3>{t('About Ironline')}</h3>
                <p className="sd-sub">{t('A community client for Cipherline, built on Tauri and Rust.')}</p>
                <Row first icon={<IronlineMark size={16} />} title={t('Ironline {count}', { count: about?.version ?? '' })}
                    labels={['About Ironline']}
                    desc={about ? `Tauri ${about.tauri} · ${about.os} ${about.arch}` : undefined} />
                <Row icon={<MonitorSmartphone size={16} />} title={t('Not an official Cipherline app')}
                    desc="Ironline is an independent fork of the Apache-2.0 Cipherline Desktop client. Message encryption is unchanged and compatible with the official apps." />
                <Row icon={<HardDriveDownload size={16} />} title={t('Data folder')} desc={about?.userData}>
                    <ClButton variant="ghost" size="sm" onClick={() => ipcInvoke('ironline:plugins:open-dir')}>{t('Open plugins folder')}</ClButton>
                </Row>
            </div>
        </>
    );
};

// ── Plugins ────────────────────────────────────────────────────────────────

const PermissionReview: React.FC<{ p: PluginInfo; onCancel: () => void; onApprove: (perms: string[], hosts: string[]) => void }> = ({ p, onCancel, onApprove }) => {
    const sensitive = p.manifest.permissions.some((x) => SENSITIVE.has(x));
    return (
        <div className="sd-card" style={{ marginTop: 12 }}>
            <h3>{t('Allow {manifestName}?', { manifestName: p.manifest.name })}</h3>
            <p className="sd-sub">{(p.manifest.author ? t('{manifestName} {version} by {author} asks to:', { manifestName: p.manifest.name, version: p.manifest.version, author: p.manifest.author }) : t('{manifestName} {version} asks to:', { manifestName: p.manifest.name, version: p.manifest.version }))}</p>
            <ul style={{ margin: '0 0 12px', paddingLeft: 18, lineHeight: 1.7, fontSize: 13 }}>
                {p.manifest.permissions.length === 0 && p.manifest.network.length === 0 && <li>{t('Nothing — it runs with no access.')}</li>}
                {p.manifest.permissions.map((x) => <li key={x}>{PERMISSION_TEXT[x] ?? x}</li>)}
                {p.manifest.network.map((h) => <li key={h}>{tx('Connect to <b>{h}</b>', { h }, { b: (chunks) => <b>{chunks}</b> })}</li>)}
            </ul>
            {sensitive && (
                <ClNote tone="warn">
                    {(p.manifest.network.length > 0 ? t('This plugin can see message text after it is decrypted. End-to-end encryption protects you from the server, not from code you run. It can also reach the internet, so it could send that text elsewhere. Only enable plugins you trust.') : t('This plugin can see message text after it is decrypted. End-to-end encryption protects you from the server, not from code you run. Only enable plugins you trust.'))}</ClNote>
            )}
            <div style={{ display: 'flex', gap: 8, marginTop: 14 }}>
                <ClButton onClick={() => onApprove(p.manifest.permissions, p.manifest.network)}>{t('Allow and enable')}</ClButton>
                <ClButton variant="ghost" onClick={onCancel}>{t('Cancel')}</ClButton>
            </div>
        </div>
    );
};

const PluginSettings: React.FC<{ id: string; schema: SettingField[] }> = ({ id, schema }) => {
    const [values, setValues] = useState<Record<string, unknown>>({});
    useEffect(() => { pluginSettingValues(id, schema).then(setValues).catch(() => {}); }, [id, schema]);
    const set = (k: string, v: unknown) => { setValues((o) => ({ ...o, [k]: v })); void setPluginSetting(id, k, v); };
    return (
        <div style={{ margin: '4px 0 8px 50px' }}>
            {schema.map((f) => (
                <div key={f.key} className="sd-row">
                    <div className="sd-rl"><b>{f.label}</b>{f.description && <span>{f.description}</span>}</div>
                    <div className="sd-rc" style={{ minWidth: f.type === 'boolean' ? undefined : 200 }}>
                        {f.type === 'boolean' && <ClToggle checked={Boolean(values[f.key])} onChange={(v) => set(f.key, v)} aria-label={f.label} />}
                        {f.type === 'string' && <ClInput value={String(values[f.key] ?? '')} placeholder={f.placeholder} onChange={(e: React.ChangeEvent<HTMLInputElement>) => set(f.key, e.target.value)} />}
                        {f.type === 'number' && <ClInput type="number" value={String(values[f.key] ?? '')} min={f.min} max={f.max} onChange={(e: React.ChangeEvent<HTMLInputElement>) => set(f.key, Number(e.target.value))} />}
                        {f.type === 'select' && <ClSelect value={String(values[f.key] ?? '')} options={f.options} onChange={(v: string) => set(f.key, v)} />}
                    </div>
                </div>
            ))}
        </div>
    );
};

export const IronlinePluginsPane: React.FC = () => {
    const s = useSettings();
    const snap = useSyncExternalStore(pluginStore.subscribe, pluginStore.get);
    const [reviewing, setReviewing] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [open, setOpen] = useState<string | null>(null);

    useEffect(() => { void refreshPlugins(); }, []);

    const enable = useCallback(async (p: PluginInfo, on: boolean, grant?: { permissions: string[]; network: string[] }) => {
        setError(null);
        try {
            await ipcInvoke('ironline:plugins:set-enabled', p.manifest.id, on, grant ?? null);
            await reloadPlugin(p.manifest.id);
        } catch (e) { setError((e as Error).message); }
    }, []);

    const install = async () => {
        setError(null);
        try {
            const m = await ipcInvoke<{ id: string } | null>('ironline:plugins:install');
            const list = await refreshPlugins();
            const added = m && list.find((x) => x.manifest.id === m.id);
            if (added && !added.state.enabled) setReviewing(added.manifest.id);
        } catch (e) { setError((e as Error).message.replace(/^Error invoking remote method '[^']+': Error: /, '')); }
    };

    const uninstall = async (p: PluginInfo) => {
        await ipcInvoke('ironline:plugins:set-enabled', p.manifest.id, false, null).catch(() => {});
        await reloadPlugin(p.manifest.id);
        await ipcInvoke('ironline:plugins:uninstall', p.manifest.id);
        await refreshPlugins();
    };

    return (
        <>
            <div className="sd-card">
                <h3>{t('Installed plugins')}</h3>
                <p className="sd-sub">{t('Plugins run isolated from the app and from each other. They can only do what you allow.')}</p>
                {snap.plugins.length === 0 && (
                    <Row first icon={<Puzzle size={16} />} title={t('No plugins yet')}
                        desc="Install a plugin folder (it needs a manifest.json), or drop one into the plugins folder and press Refresh." />
                )}
                {snap.plugins.map((p, i) => {
                    const st = snap.status[p.manifest.id];
                    const statusText = p.error ? p.error
                        : st?.status === 'error' ? t('Crashed: {count}', { count: st.error ?? 'unknown error' })
                        : st?.status === 'running' ? t('Running') : p.state.enabled ? (s.plugins?.safeMode ? t('Paused by safe mode') : t('Starting…')) : t('Off');
                    const schema = snap.schemas[p.manifest.id];
                    return (
                        <React.Fragment key={p.manifest.id}>
                            <Row first={i === 0} icon={<Puzzle size={16} />}
                                title={`${p.manifest.name} ${p.manifest.version}`}
                                desc={<>{p.manifest.description}{p.manifest.description ? ' · ' : ''}<i>{statusText}</i></>}>
                                {schema && p.state.enabled && <ClButton variant="ghost" size="sm" onClick={() => setOpen(open === p.manifest.id ? null : p.manifest.id)}>{t('Settings')}</ClButton>}
                                <ClButton variant="ghost" size="sm" icon onClick={() => uninstall(p)} tooltip={t('Uninstall')}><Trash2 size={14} /></ClButton>
                                <ClToggle
                                    checked={p.state.enabled}
                                    disabled={Boolean(p.error)}
                                    aria-label={t('Enable {manifestName}', { manifestName: p.manifest.name })}
                                    onChange={(v) => {
                                        if (v && (p.pendingPermissions.length > 0 || p.pendingNetwork.length > 0)) setReviewing(p.manifest.id);
                                        else void enable(p, v);
                                    }}
                                />
                            </Row>
                            {open === p.manifest.id && schema && <PluginSettings id={p.manifest.id} schema={schema} />}
                            {reviewing === p.manifest.id && (
                                <PermissionReview p={p} onCancel={() => setReviewing(null)}
                                    onApprove={(perms, hosts) => { setReviewing(null); void enable(p, true, { permissions: perms, network: hosts }); }} />
                            )}
                        </React.Fragment>
                    );
                })}
                {error && <ClNote tone="warn">{error}</ClNote>}
                <div style={{ display: 'flex', gap: 8, marginTop: 14, flexWrap: 'wrap' }}>
                    <ClButton onClick={install}><FolderOpen size={14} /> {' '}{t('Install from folder')}</ClButton>
                    <ClButton variant="ghost" onClick={() => ipcInvoke('ironline:plugins:open-dir')}>{t('Open plugins folder')}</ClButton>
                    <ClButton variant="ghost" onClick={() => refreshPlugins()}><RefreshCw size={14} /> {' '}{t('Refresh')}</ClButton>
                </div>
            </div>

            <div className="sd-card">
                <h3>{t('Troubleshooting')}</h3>
                <p className="sd-sub">{t('If something breaks after installing a plugin.')}</p>
                <ToggleRow first icon={<ShieldAlert size={16} />} title={t('Safe mode')}
                    desc="Stop every plugin without changing which ones are enabled."
                    checked={Boolean(s.plugins?.safeMode)} onChange={(v) => updateIronlineSettings({ plugins: { safeMode: v } })} />
                <Row icon={<Code2 size={16} />} title={t('Writing plugins')} desc="See PLUGINS.md in the Ironline repository for the API, permissions and a TypeScript starter." />
            </div>
        </>
    );
};

// ── Performance ────────────────────────────────────────────────────────────

export const IronlinePerformancePane: React.FC = () => {
    const s = useSettings();
    const perf = s.performance ?? { backgroundThrottling: true, reduceMotion: false, lazyMedia: true, spellcheck: true };
    const set = (patch: Partial<typeof perf>) => updateIronlineSettings({ performance: patch });
    return (
        <>
        <div className="sd-card">
            <h3>{t('Rendering')}</h3>
            <p className="sd-sub">{t('Ironline is already lighter than the Electron app; these go further.')}</p>
            <ToggleRow first icon={<Sparkles size={16} />} title={t('Reduce motion')}
                desc="Turn off decorative animations and transitions. Saves CPU and battery on every screen."
                checked={perf.reduceMotion} onChange={(v) => set({ reduceMotion: v })} />
            <ToggleRow icon={<ImageIcon size={16} />} title={t('Lazy-load media')}
                desc="Images and avatars off-screen load and decode only when you scroll to them."
                checked={perf.lazyMedia} onChange={(v) => set({ lazyMedia: v })} />
            <ToggleRow icon={<Gauge size={16} />} title={t('Throttle in background')}
                desc="Slow timers and rendering while the window is hidden. Turn off only if calls or notifications lag in the background. Takes effect after restart."
                checked={perf.backgroundThrottling} onChange={(v) => set({ backgroundThrottling: v })} />
            <ToggleRow icon={<SpellCheck size={16} />} title={t('Spellcheck')}
                desc="Underline misspellings as you type."
                checked={perf.spellcheck} onChange={(v) => set({ spellcheck: v })} />
        </div>
        <div className="sd-card">
            <h3>{t('Developer')}</h3>
            <p className="sd-sub">{t('For plugin authors.')}</p>
            <ToggleRow first icon={<Code2 size={16} />} title={t('Developer tools')}
                desc="Allow opening the web inspector (right-click → Inspect). Takes effect after restart."
                checked={Boolean(s.developer?.devtools)} onChange={(v) => updateIronlineSettings({ developer: { devtools: v } })} />
        </div>
        </>
    );
};
