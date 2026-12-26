// @vitest-environment jsdom
/**
 * Regression tests for crash-recovery restore and the startup handoff.
 * Drives the real useEditorState startup sequence; only Tauri commands,
 * file reads, events and toasts are mocked.
 */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionFile } from '../types';
import type { FileReadResult } from '../utils/fileOperations';

const env = vi.hoisted(() => ({
    commands: new Map<string, unknown>(),
    invoked: [] as string[],
    files: new Map<string, string>(),
    readErrors: new Map<string, string>(),
    readDelays: new Map<string, number>(),
    listeners: new Map<string, () => void>(),
    showWarning: vi.fn(),
    showError: vi.fn(),
}));

vi.mock('@tauri-apps/api/core', () => ({
    invoke: vi.fn(async (command: string) => {
        env.invoked.push(command);
        return env.commands.get(command);
    }),
}));
vi.mock('@tauri-apps/api/event', () => ({
    listen: vi.fn(async (event: string, handler: () => void) => {
        env.listeners.set(event, handler);
        return () => env.listeners.delete(event);
    }),
}));
// Monaco is not needed for startup restore and does not load under jsdom.
vi.mock('../utils/editorModels', () => ({ disposeModelForTab: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ ask: vi.fn(async () => true) }));
vi.mock('../services/ErrorService', () => ({
    errorService: { showWarning: env.showWarning, showError: env.showError, showSuccess: vi.fn() },
}));
vi.mock('../utils/fileWatcher', () => ({
    fileWatcher: { watch: vi.fn(), unwatch: vi.fn(), unwatchAll: vi.fn(), updateVersion: vi.fn(), beginWrite: vi.fn(), endWrite: vi.fn(), unwatchOwner: vi.fn(), isPendingDeletion: vi.fn(() => false) },
}));
vi.mock('../utils/fileOperations', async (importOriginal) => {
    const actual = await importOriginal<typeof import('../utils/fileOperations')>();
    return {
        ...actual,
        readFileContent: vi.fn(async (path: string): Promise<FileReadResult> => {
            const delay = env.readDelays.get(path);
            if (delay === Infinity) return new Promise(() => {});
            if (delay) await new Promise(resolve => setTimeout(resolve, delay));
            const failure = env.readErrors.get(path);
            if (failure) throw new Error(failure);
            const content = env.files.get(path);
            if (content === undefined) throw new Error(`No such file: ${path}`);
            return { content, encoding: 'UTF-8', modified: 1, size: content.length, hash: `hash:${content}`, identity: path } as FileReadResult;
        }),
        saveFileDialog: vi.fn(async () => '/elsewhere/new.txt'),
        writeFileContent: vi.fn(async () => ({ modified: 2, size: 4, hash: 'hash:new' })),
        addRecentFile: vi.fn(async () => {}),
        rebuildNativeMenu: vi.fn(async () => {}),
        saveSession: vi.fn(async () => {}),
    };
});

import { useEditorState } from './useEditorState';
import { markOpenListenersReady } from '../utils/openRequests';
import { addRecentFile, rebuildNativeMenu, saveSession } from '../utils/fileOperations';

// App registers its open-file/open-folder listeners first; there is no App here.
markOpenListenersReady();

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
        matches: false, media: query, onchange: null,
        addEventListener: () => {}, removeEventListener: () => {},
        addListener: () => {}, removeListener: () => {}, dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
}

let state: { current: ReturnType<typeof useEditorState> };

/** Polls outside act so each tick lets React flush pending state updates. */
async function waitUntil(condition: () => boolean, timeoutMs = 3000) {
    const deadline = Date.now() + timeoutMs;
    while (!condition()) {
        if (Date.now() > deadline) throw new Error('waitUntil: condition not met in time');
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
    }
}
let unmount: () => void;

function mount() {
    const ref = { current: undefined as unknown as ReturnType<typeof useEditorState> };
    function Probe() {
        ref.current = useEditorState();
        return null;
    }
    const root = createRoot(document.createElement('div'));
    act(() => root.render(<Probe />));
    state = ref;
    unmount = () => act(() => root.unmount());
}

async function start() {
    mount();
    await waitUntil(() => state.current.isLoading === false);
}

const dirtyEntry = (path: string, content: string, extra: Partial<SessionFile> = {}): SessionFile => ({
    path, cursor_line: 1, cursor_column: 1, is_dirty: true, content, ...extra,
});

beforeEach(() => {
    env.commands.clear();
    env.invoked.length = 0;
    env.files.clear();
    env.readErrors.clear();
    env.readDelays.clear();
    env.listeners.clear();
    env.showWarning.mockClear();
    env.showError.mockClear();
    env.commands.set('settings_file_exists', true);
    env.commands.set('read_settings', {});
    env.commands.set('get_startup_args', []);
    env.commands.set('get_startup_folder', null);
});
afterEach(() => unmount?.());

describe('Recovery when the original file cannot be reopened', () => {
    it('opens the unsaved content in a "Recovered" tab instead of dropping it', async () => {
        env.commands.set('get_last_session', [dirtyEntry('/project/deleted.md', '# unsaved notes')]);
        await start();

        const recovered = state.current.tabs.find(t => t.title === 'Recovered - deleted.md');
        expect(recovered).toBeDefined();
        expect(recovered?.content).toBe('# unsaved notes');
        expect(recovered?.isDirty).toBe(true);
        expect(recovered?.path).toBeNull();
        expect(recovered?.language).toBe('markdown');
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('could not be reopened'));
        // The Recovered notice explains it; no extra red "Failed to open file".
        expect(env.showError).not.toHaveBeenCalled();
    });

    it('still reports a missing file that had no unsaved edits to recover', async () => {
        env.commands.set('get_last_session', [{ path: '/project/gone.txt', cursor_line: 1, cursor_column: 1, is_dirty: false }]);
        await start();

        expect(state.current.tabs.some(t => t.title.startsWith('Recovered'))).toBe(false);
        expect(env.showError).toHaveBeenCalledWith('Failed to open file', expect.anything());
    });
});

describe('Launching with a file after a crash', () => {
    it('still restores the previous session, and the launched file becomes active', async () => {
        env.files.set('/project/a.txt', 'a on disk');
        env.files.set('/project/launched.txt', 'launched');
        env.commands.set('get_startup_args', ['/project/launched.txt']);
        env.commands.set('get_last_session', [
            dirtyEntry('/project/a.txt', 'a with unsaved edits'),
            { path: 'Untitled-1', cursor_line: 1, cursor_column: 1, is_untitled: true, content: 'scratch' },
        ]);
        await start();

        expect(env.invoked).toContain('get_last_session');
        const titles = state.current.tabs.map(t => t.title);
        expect(titles).toEqual(expect.arrayContaining(['a.txt', 'Untitled-1', 'launched.txt']));
        expect(state.current.tabs.find(t => t.title === 'a.txt')?.content).toBe('a with unsaved edits');
        expect(state.current.activeTab?.title).toBe('launched.txt');
    });

    it('a late "Restore" brings back the file entries that were held back', async () => {
        env.files.set('/project/a.txt', 'a on disk');
        // First fetch (prompt unanswered, backend timed out): untitled only.
        env.commands.set('get_last_session', [
            { path: 'Untitled-1', cursor_line: 1, cursor_column: 1, is_untitled: true, content: 'scratch' },
        ]);
        await start();
        expect(state.current.tabs.map(t => t.title)).toEqual(['Untitled-1']);

        // The user answers "Restore" later; the backend now releases everything.
        env.commands.set('get_last_session', [
            dirtyEntry('/project/a.txt', 'a with unsaved edits'),
            { path: 'Untitled-1', cursor_line: 1, cursor_column: 1, is_untitled: true, content: 'scratch' },
        ]);
        const lateRestore = env.listeners.get('session-restore-late');
        expect(lateRestore).toBeDefined();
        act(() => lateRestore!());
        await waitUntil(() => state.current.tabs.length === 2);

        expect(state.current.tabs.filter(t => t.title === 'Untitled-1')).toHaveLength(1);
        expect(state.current.tabs.find(t => t.title === 'a.txt')?.content).toBe('a with unsaved edits');
    });
});

describe('Opening the files of the last quit again', () => {
    const closed = (path: string, extra: Partial<SessionFile> = {}): SessionFile => ({
        path, cursor_line: 1, cursor_column: 1, closed: true, ...extra,
    });

    it('brings the tabs back as they were, in order, whatever is read first', async () => {
        for (const name of ['one', 'two', 'three', 'four']) env.files.set(`/project/${name}.txt`, name);
        env.readDelays.set('/project/one.txt', 90);
        env.readDelays.set('/project/three.txt', 45);
        env.commands.set('get_last_session', [
            closed('/project/one.txt', { is_pinned: true }),
            closed('/project/two.txt', { is_active: true, cursor_line: 12, cursor_column: 3, scroll_top: 40 }),
            closed('/project/three.txt'),
            closed('/project/four.txt'),
        ]);
        await start();

        expect(state.current.tabs.map(t => t.title)).toEqual(['one.txt', 'two.txt', 'three.txt', 'four.txt']);
        expect(state.current.tabs.map(t => !!t.isPinned)).toEqual([true, false, false, false]);
        expect(state.current.activeTab).toMatchObject({ title: 'two.txt', cursorLine: 12, cursorColumn: 3, scrollTop: 40 });
        expect(state.current.tabs.some(t => t.isDirty)).toBe(false);
        expect(env.showWarning).not.toHaveBeenCalled();
    });

    it('shows the last tab when the one that was active did not come back', async () => {
        for (const name of ['one', 'two']) env.files.set(`/project/${name}.txt`, name);
        env.readDelays.set('/project/one.txt', 45);
        env.commands.set('get_last_session', [closed('/project/one.txt'), closed('/project/two.txt')]);
        await start();
        expect(state.current.activeTab?.title).toBe('two.txt');
    });

    it('asks nothing about them and leaves the recent files as they are', async () => {
        const { ask } = await import('@tauri-apps/plugin-dialog');
        vi.mocked(ask).mockClear();
        vi.mocked(addRecentFile).mockClear();
        env.files.set('/project/big.txt', 'x'.repeat(2 * 1024 * 1024));
        env.files.set('/project/mixed.txt', 'a\r\nb\nc');
        env.commands.set('get_last_session', [closed('/project/big.txt'), closed('/project/mixed.txt')]);
        await start();
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });

        expect(state.current.tabs.map(t => t.title)).toEqual(['big.txt', 'mixed.txt']);
        expect(ask).not.toHaveBeenCalled();
        expect(env.showWarning).not.toHaveBeenCalled();
        expect(addRecentFile).not.toHaveBeenCalled();
    });

    it('mentions files that are gone once, and opens the others', async () => {
        env.files.set('/project/here.txt', 'here');
        env.commands.set('get_last_session', [
            closed('/project/gone.txt', { is_active: true }), closed('/project/here.txt'), closed('/project/moved.txt'),
        ]);
        await start();

        expect(state.current.tabs.map(t => t.title)).toEqual(['here.txt']);
        expect(state.current.activeTab?.title).toBe('here.txt');
        expect(env.showError).not.toHaveBeenCalled();
        expect(env.showWarning).toHaveBeenCalledTimes(1);
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('2 file(s) from last time could not be opened ("gone.txt", "moved.txt")'));
    });

    it('gives up on a slow file without losing the others or adding it later', async () => {
        const names = ['1', '2', '3', '4', '5', '6', '7'].map(name => `/project/${name}.txt`);
        for (const name of names) env.files.set(name, name);
        env.files.set('/share/slow.txt', 'slow');
        env.readDelays.set('/share/slow.txt', 300);
        env.commands.set('get_last_session', [closed('/share/slow.txt'), ...names.map(name => closed(name))]);
        // The limit for reading one file, shortened.
        const later = window.setTimeout.bind(window);
        const timers = vi.spyOn(window, 'setTimeout').mockImplementation(((run: () => void, delay?: number) =>
            later(run, delay === 5_000 ? 50 : delay)) as typeof window.setTimeout);
        try {
            await start();
        } finally {
            timers.mockRestore();
        }
        const active = state.current.activeTabId;
        expect(state.current.tabs.map(t => t.path)).toEqual(names);
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('"slow.txt"'));

        await act(async () => { await new Promise(resolve => setTimeout(resolve, 400)); });
        expect(state.current.tabs.map(t => t.path)).toEqual(names);
        expect(state.current.activeTabId).toBe(active);
    });

    it('does not touch files the backend could not reach', async () => {
        env.files.set('/project/here.txt', 'here');
        env.files.set('/share/a.txt', 'would open');
        env.commands.set('get_last_session', [closed('/share/a.txt', { unavailable: true }), closed('/project/here.txt')]);
        await start();
        expect(state.current.tabs.map(t => t.title)).toEqual(['here.txt']);
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('"a.txt"'));
    });

    it('shows a file that is requested during startup, also when it was open before', async () => {
        for (const name of ['one', 'two']) env.files.set(`/project/${name}.txt`, name);
        env.readDelays.set('/project/one.txt', 150);
        env.commands.set('get_last_session', [closed('/project/one.txt', { is_active: true }), closed('/project/two.txt')]);
        mount();
        await waitUntil(() => env.invoked.includes('get_last_session'));
        await act(async () => { await state.current.openRequestedFile('/project/two.txt'); });
        await waitUntil(() => state.current.isLoading === false);
        expect(state.current.tabs.map(t => t.title)).toEqual(['one.txt', 'two.txt']);
        expect(state.current.activeTab?.title).toBe('two.txt');
    });

    it('shows the tab that was active when the launched file cannot be opened', async () => {
        for (const name of ['one', 'two']) env.files.set(`/project/${name}.txt`, name);
        env.commands.set('get_startup_args', ['/project/missing.txt']);
        env.commands.set('get_last_session', [closed('/project/one.txt', { is_active: true }), closed('/project/two.txt')]);
        await start();
        expect(state.current.activeTab?.title).toBe('one.txt');
    });

    it('opens them next to a launched file, which becomes active', async () => {
        for (const name of ['one', 'two', 'launched']) env.files.set(`/project/${name}.txt`, name);
        env.commands.set('get_startup_args', ['/project/launched.txt']);
        env.commands.set('get_last_session', [closed('/project/one.txt', { is_active: true }), closed('/project/two.txt')]);
        await start();
        expect(state.current.tabs.map(t => t.title)).toEqual(['one.txt', 'two.txt', 'launched.txt']);
        expect(state.current.activeTab?.title).toBe('launched.txt');
    });
});

describe('What a quit leaves for the next launch', () => {
    it('is the files that are open, without text, not the untitled documents', async () => {
        env.files.set('/project/a.txt', 'a on disk');
        env.commands.set('get_last_session', [
            { path: 'Untitled-1', cursor_line: 1, cursor_column: 1, is_untitled: true, content: 'scratch' },
            dirtyEntry('/project/a.txt', 'unsaved edits', { cursor_line: 4, is_active: true }),
        ]);
        await start();
        act(() => state.current.togglePinTab(state.current.tabs[1].id));

        expect(state.current.beginClose()).toEqual({ session: [{
            path: '/project/a.txt', cursor_line: 4, cursor_column: 1, scroll_top: 0, scroll_left: 0,
            is_active: true, is_pinned: true,
        }] });
    });

    it('includes a new document that was saved a moment before', async () => {
        env.commands.set('get_last_session', []);
        await start();
        let left: unknown;
        // "Save All & Quit": the tab has its path, but React hasn't rendered it.
        await act(async () => {
            await state.current.saveFile(state.current.tabs[0].id);
            expect(state.current.tabs[0].path).toBeNull();
            left = state.current.beginClose();
        });
        expect(left).toEqual({ session: [expect.objectContaining({ path: '/elsewhere/new.txt', is_active: true })] });
    });

    it('is the stored session while startup is still opening it', async () => {
        env.files.set('/project/a.txt', 'a');
        env.readDelays.set('/project/a.txt', 200);
        const quitNormally = [{ path: '/project/a.txt', cursor_line: 1, cursor_column: 1, closed: true }];
        for (const [stored, expected] of [
            [quitNormally, { session: quitNormally }],
            [[dirtyEntry('/project/a.txt', 'unsaved')], { keepSession: true }],
        ] as const) {
            env.invoked.length = 0;
            env.commands.set('get_last_session', stored);
            mount();
            await waitUntil(() => env.invoked.includes('get_last_session'));
            expect(state.current.beginClose()).toEqual(expected);
            await waitUntil(() => state.current.isLoading === false);
            unmount();
        }
    });

    it('is the stored session while a late "Restore" is still bringing back unsaved text', async () => {
        env.commands.set('get_last_session', []);
        await start();
        for (const name of ['a', 'b']) env.files.set(`/project/${name}.txt`, 'on disk');
        env.readDelays.set('/project/b.txt', 200);
        env.commands.set('get_last_session', [
            dirtyEntry('/project/a.txt', 'unsaved a'), dirtyEntry('/project/b.txt', 'unsaved b'),
        ]);
        act(() => env.listeners.get('session-restore-late')!());
        await waitUntil(() => state.current.tabs.some(t => t.title === 'a.txt'));
        // Its text is not in the tab yet: it looks like a file without changes.
        expect(state.current.tabs.some(t => t.isDirty)).toBe(false);
        expect(state.current.beginClose()).toEqual({ keepSession: true });
        act(() => state.current.cancelClose());

        await waitUntil(() => state.current.tabs.filter(t => t.isDirty).length === 2);
        await waitUntil(() => 'session' in state.current.beginClose());
    });
});

describe('The macOS menu', () => {
    it('gets the recent files at every start, also when no file is opened', async () => {
        vi.mocked(rebuildNativeMenu).mockClear();
        env.commands.set('get_last_session', []);
        await start();
        expect(state.current.tabs.map(t => t.path)).toEqual([null]);
        await waitUntil(() => vi.mocked(rebuildNativeMenu).mock.calls.length > 0);
    });

    it('is made after the launched file is among them', async () => {
        const order: string[] = [];
        vi.mocked(addRecentFile).mockImplementationOnce(async path => { order.push(path); });
        vi.mocked(rebuildNativeMenu).mockImplementationOnce(async () => { order.push('menu'); });
        env.files.set('/project/launched.txt', 'launched');
        env.commands.set('get_startup_args', ['/project/launched.txt']);
        env.commands.set('get_last_session', []);
        await start();
        await waitUntil(() => order.length === 2);
        expect(order).toEqual(['/project/launched.txt', 'menu']);
    });
});

describe('Startup handoff', () => {
    it('hands the launch folder to App and releases --wait for a file that cannot open', async () => {
        env.files.set('/project/ok.txt', 'fine');
        env.commands.set('get_last_session', []);
        env.commands.set('get_startup_args', ['/project/ok.txt', '/project/missing.txt']);
        env.commands.set('get_startup_folder', '/project');
        await start();

        expect(state.current.startupFolder).toBe('/project');
        expect(state.current.tabs.map(t => t.title)).toEqual(['ok.txt']);
        const { invoke } = await import('@tauri-apps/api/core');
        expect(invoke).toHaveBeenCalledWith('signal_tab_closed', { path: '/project/missing.txt' });
        expect(invoke).not.toHaveBeenCalledWith('signal_tab_closed', { path: '/project/ok.txt' });
    });

    it('opens launch files in the order given, even when a later one reads faster', async () => {
        for (const name of ['one', 'two', 'three']) env.files.set(`/project/${name}.txt`, name);
        // The first file is slowest to read, the last fastest.
        env.readDelays.set('/project/one.txt', 90);
        env.readDelays.set('/project/two.txt', 45);
        env.commands.set('get_last_session', []);
        env.commands.set('get_startup_args', ['/project/one.txt', '/project/two.txt', '/project/three.txt']);
        await start();

        expect(state.current.tabs.map(t => t.title)).toEqual(['one.txt', 'two.txt', 'three.txt']);
    });
});

describe('Recovery snapshot after edits', () => {
    it('snapshots about two seconds after an edit, not only every 30 seconds', async () => {
        env.commands.set('get_last_session', []);
        await start();
        vi.mocked(saveSession).mockClear();
        const id = state.current.tabs[0].id;
        act(() => state.current.updateTabContent(id, 'typed'));
        await waitUntil(() => vi.mocked(saveSession).mock.calls.length > 0, 4000);
        const [tabs] = vi.mocked(saveSession).mock.calls[0];
        expect(tabs.find(t => t.id === id)?.content).toBe('typed');
    });
});

describe('Language detection for untitled documents', () => {
    const python = 'import os\n\ndef main():\n    print(os.getcwd())\n';

    it('detects pasted code', async () => {
        env.commands.set('get_last_session', []);
        await start();
        const id = state.current.tabs[0].id;
        act(() => state.current.updateTabContent(id, python));
        expect(state.current.tabs[0].language).toBe('python');
    });

    it('never overrides a language the user chose', async () => {
        env.commands.set('get_last_session', []);
        await start();
        const id = state.current.tabs[0].id;
        act(() => state.current.changeLanguage(id, 'plaintext'));
        act(() => state.current.updateTabContent(id, python));
        expect(state.current.tabs[0].language).toBe('plaintext');
    });
});

describe('Tool results opened in a new tab', () => {
    it('fill the new tab with the result instead of leaving it empty', async () => {
        env.commands.set('get_last_session', []);
        await start();
        let id = '';
        // Created and filled in one call, as Count Unique Lines, Decode JWT
        // and the CSV/TSV/JSON conversions do.
        act(() => { id = state.current.openTabWithContent('{\n  "name": "Zoë"\n}', 'json'); });
        const tab = state.current.tabs.find(t => t.id === id);
        expect(tab?.content).toBe('{\n  "name": "Zoë"\n}');
        expect(tab?.language).toBe('json');
        expect(tab?.isDirty).toBe(true);
        expect(state.current.getTabContent(id)).toBe('{\n  "name": "Zoë"\n}');
        expect(state.current.activeTabId).toBe(id);
    });
});

describe('Restoring a file that grew past the editor limit (LOG-03)', () => {
    it('shows a notice naming the Large File viewer instead of a blocking dialog', async () => {
        const { ask } = await import('@tauri-apps/plugin-dialog');
        vi.mocked(ask).mockClear();
        env.readErrors.set('/project/grown.log', 'File too large (52428800 bytes); the limit is 10485760 bytes');
        env.commands.set('get_last_session', [
            { path: '/project/grown.log', cursor_line: 1, cursor_column: 1, is_dirty: false },
        ]);
        await start();

        expect(ask).not.toHaveBeenCalled();
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('"grown.log" is too large to edit'));
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('Open Large File or Log'));
    });
});

describe('Restoring unsaved edits of a file that grew past the limit', () => {
    it('shows only the Recovered notice, not a second "too large" one', async () => {
        env.readErrors.set('/project/huge.log', 'File too large (52428800 bytes); the limit is 10485760 bytes');
        env.commands.set('get_last_session', [dirtyEntry('/project/huge.log', 'my unsaved notes')]);
        await start();

        expect(state.current.tabs.find(t => t.title === 'Recovered - huge.log')?.content).toBe('my unsaved notes');
        expect(env.showWarning).toHaveBeenCalledTimes(1);
        expect(env.showWarning).toHaveBeenCalledWith(expect.stringContaining('could not be reopened'));
        expect(env.showError).not.toHaveBeenCalled();
    });
});
