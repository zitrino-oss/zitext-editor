/**
 * The store this build is made for, or null for the downloads on zitext.com
 * and GitHub. Set when the app is built (see src-tauri/tauri.appstore.conf.json).
 *
 * A store updates its apps itself, so a store build never asks zitext.com for
 * a newer version. Its Content Security Policy doesn't allow it either.
 */
export const APP_STORE: string | null =
    import.meta.env.VITE_ZITEXT_CHANNEL === 'macappstore' ? 'Mac App Store' : null;
