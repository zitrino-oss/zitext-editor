// @vitest-environment jsdom
/** What a build for an app store does differently: it leaves updates to the store. */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import config from '../../src-tauri/tauri.conf.json';
import storeConfig from '../../src-tauri/tauri.appstore.conf.json';
import type { Settings } from '../types';

vi.mock('@tauri-apps/api/app', () => ({ getVersion: () => Promise.resolve('1.0.0') }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const fetchLatest = vi.fn(() => Promise.resolve(new Response('{"version":"9.0.0"}')));
let cleanup: (() => void) | undefined;

beforeEach(() => {
    // The channel is read once, when the module loads.
    vi.resetModules();
    vi.useFakeTimers();
    vi.stubGlobal('fetch', fetchLatest);
});
afterEach(() => {
    cleanup?.();
    cleanup = undefined;
    fetchLatest.mockClear();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.unstubAllEnvs();
});

function render(node: React.ReactNode): HTMLElement {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    act(() => root.render(node));
    cleanup = () => { act(() => root.unmount()); host.remove(); };
    return host;
}

/** The version offered after the app has been open for a while. */
async function offeredUpdate(): Promise<string> {
    const { useUpdateChecker } = await import('../hooks/useUpdateChecker');
    function Probe() {
        return <>{useUpdateChecker(true).update?.version ?? 'none'}</>;
    }
    const host = render(<Probe />);
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    return host.textContent ?? '';
}

async function privacySettings(): Promise<string> {
    const { SettingsModal } = await import('../components/SettingsModal');
    const settings = { checkForUpdates: true } as Settings;
    const host = render(<SettingsModal isOpen onClose={() => {}} settings={settings} onSave={() => {}} />);
    const tab = [...host.querySelectorAll('button')].find(button => button.textContent?.includes('Privacy'));
    act(() => tab!.click());
    return host.textContent ?? '';
}

describe('a download from the website', () => {
    it('checks for updates and lets the user turn that off', async () => {
        expect(await offeredUpdate()).toBe('9.0.0');
        cleanup?.();
        expect(await privacySettings()).toContain('Check for updates');
    });
});

describe('the Mac App Store build', () => {
    beforeEach(() => vi.stubEnv('VITE_ZITEXT_CHANNEL', 'macappstore'));

    it('never checks for updates, whatever the setting says', async () => {
        expect(await offeredUpdate()).toBe('none');
        expect(fetchLatest).not.toHaveBeenCalled();
    });

    it('says who updates it instead of offering the setting', async () => {
        const text = await privacySettings();
        expect(text).not.toContain('Check for updates');
        expect(text).toContain('The Mac App Store keeps ZITEXT up to date.');
        expect(text).toContain('ZITEXT makes no network requests.');
    });

    it('is configured like the normal build, but may not connect to zitext.com', () => {
        expect(storeConfig.build.beforeBuildCommand).toContain('VITE_ZITEXT_CHANNEL=macappstore ');
        expect(config.app.security.csp).toContain(' https://zitext.com;');
        expect(storeConfig.app.security.csp)
            .toBe(config.app.security.csp.replace(' https://zitext.com;', ';'));
    });
});
