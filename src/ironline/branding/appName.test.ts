import { describe, it, expect } from 'vitest';
import { isAppNameMessage, renameApp } from './appName';
import { t } from '../../i18n';

describe('Ironline app-name rename', () => {
    it('renames messages about this app', () => {
        for (const s of ['Restart Cipherline', 'Cipherline v{version}', 'Work even when Cipherline is in the background', 'Lock Cipherline']) {
            expect(isAppNameMessage(s)).toBe(true);
        }
        expect(t('Restart Cipherline to apply.')).toBe('Restart Ironline to apply.');
    });
    it('keeps messages about the Cipherline service', () => {
        for (const s of ['Upgrade to Cipherline Pro', 'Couldn’t reach Cipherline.', 'Welcome to Cipherline', 'Templates aren’t switched on for this server’s version of Cipherline yet. You can still export and import a setup file.', 'Not an official Cipherline app']) {
            expect(isAppNameMessage(s)).toBe(false);
        }
        expect(t('Upgrade to Cipherline Pro')).toBe('Upgrade to Cipherline Pro');
    });
    it('never rewrites cipherline.chat links', () => {
        expect(renameApp('download from Cipherline.chat or quit Cipherline')).toBe('download from Cipherline.chat or quit Ironline');
    });
});
