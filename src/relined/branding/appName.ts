/**
 * Relined renames the *app*, not the *service*.
 *
 * Upstream's UI says "Cipherline" for two different things: this desktop app
 * ("Restart Cipherline", "while Cipherline is in the background") and the
 * Cipherline network ("your Cipherline account", "this server's version of
 * Cipherline", "Cipherline Pro"). Only the first kind becomes "Relined".
 *
 * It is applied once per message in the i18n compiler (src/i18n/core.ts), keyed
 * on the English source, and rewrites the *translated* text too — the brand is
 * never translated, so every language follows without touching the catalogs.
 */
export const APP_NAME = 'Relined';

// Messages about this program: lifecycle, focus, OS integration, its version.
const APP_CONTEXT = new RegExp([
    String.raw`\b(re)?start(s|ed|ing)? (of )?Cipherline`, String.raw`\bA restart of Cipherline`,
    String.raw`\bquit(ting)? (and reopen )?Cipherline`, String.raw`\breopen(s|ing)? (Cipherline|on its own)`,
    String.raw`\b(re)?launch(es|ed)? Cipherline`, String.raw`\bclose (it|Cipherline) and open it again`,
    String.raw`Cipherline (closes|restarts|restarted|reopens|didn\u2019t close|is in the (foreground|background)|isn't focused|is focused|was open|runs through|keeps (retrying|failing))`,
    String.raw`(while|when|until|even when|only fire when|only work while|work while) Cipherline`,
    String.raw`Cipherline (is|in) (the )?(foreground|background|tray|menu bar|focused|allowed)`,
    String.raw`keeps Cipherline running`, String.raw`Cipherline (appears blank|needs Screen Recording|couldn't find a screen|couldn\u2019t (verify|find))`,
    String.raw`(this|your) version of Cipherline`, String.raw`Cipherline v\{version\}`, String.raw`Cipherline \{APP_VERSION\}`,
    String.raw`Update Cipherline`, String.raw`part of Cipherline \(`, String.raw`Cipherline Desktop`,
    String.raw`(for|from|to|on|under|Enable|Look for) Cipherline (under|in|new|as|when|but|only|so)`,
    String.raw`Screen Recording is (switched on|turned off) for Cipherline`, String.raw`Cipherline is sharing`,
    String.raw`giving Cipherline`, String.raw`hands? (your screen|that permission) to Cipherline`, String.raw`from Cipherline while`,
    String.raw`not Cipherline's`, String.raw`accepted Cipherline's request`, String.raw`whether Cipherline can`,
    String.raw`Cipherline uses its own picker`, String.raw`instead of Cipherline\.`,
    String.raw`\block Cipherline`, String.raw`Cipherline is (locked|ready|\{n\} today)`, String.raw`Cipherline (closed|isn't responding|stopped responding|hit a snag|switched to)`,
    String.raw`Make Cipherline easier`, String.raw`How Cipherline looks`, String.raw`Cipherline checks on its own`,
    String.raw`Cipherline (can save there|can't use your backup folder|can\u2019t use this backup folder|can\u2019t read part of what\u2019s stored|can\u2019t save anything new|could not watch keys|couldn\u2019t open your wallet|cannot intercept|will keep finding)`,
    String.raw`a process Cipherline cannot`, String.raw`Unlock Cipherline`, String.raw`allow Cipherline in System Settings`,
    String.raw`Cipherline's data on this computer`, String.raw`(let|whether) Cipherline (watch|may read)`, String.raw`Cipherline\u2019s (hardware|priority boost)`,
    String.raw`gives Cipherline more`, String.raw`format Cipherline can't play`, String.raw`leaving Cipherline`, String.raw`keystroke in Cipherline`, String.raw`Keep using Cipherline`, String.raw`Continue to Cipherline`,
    String.raw`Open Cipherline$`, String.raw`Cipherline will (open|automatically)`, String.raw`This device couldn\u2019t sign`,
    String.raw`Cipherline could not update the list`, String.raw`Cipherline only writes to folders`,
    String.raw`Cipherline is up to date`, String.raw`About Cipherline`, String.raw`Set up Cipherline`,
].join('|'), 'i');

// …unless it is plainly about the network, its servers, accounts or other people's apps.
const SERVICE_CONTEXT = /server(\u2019|')s version of Cipherline|Cipherline account|Cipherline Pro|Cipherline Backups|older version of Cipherline|reinstalled Cipherline|on your phone|other devices|On the phone|Discord to Cipherline|Cipherline\u2019s limits|Cipherline keeps strangers|server update|is \{n\} today|they need to open|Sign in to Cipherline when asked|Cipherline desktop app/;

const cache = new Map<string, boolean>();

/** True when the English message refers to this app rather than the Cipherline service. */
export function isAppNameMessage(source: string): boolean {
    let v = cache.get(source);
    if (v === undefined) {
        v = source.includes('Cipherline') && APP_CONTEXT.test(source) && !SERVICE_CONTEXT.test(source);
        cache.set(source, v);
    }
    return v;
}

/** "Cipherline" → "Relined" as a word; leaves cipherline.chat links alone. */
export const renameApp = (s: string): string => s.replace(/\bCipherline\b(?!\.chat)/g, APP_NAME);
