// @vitest-environment jsdom
/**
 * A tab keeps its editor model while it shows the Markdown preview or is in the
 * background. When the tab's text changes in that time (Reload, Revert), the
 * model must catch up before the editor is used again: it used to show the old
 * text, and the next edit and save put that old text back over the newer file.
 *
 * Runs the real EditorPanel, editor wrapper and Monaco.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.hoisted(() => {
    // Browser features Monaco probes that jsdom does not implement.
    const target = globalThis as unknown as Record<string, unknown>;
    (document as unknown as { queryCommandSupported: () => boolean }).queryCommandSupported = () => false;
    window.matchMedia ??= ((query: string) => ({
        matches: false, media: query, onchange: null,
        addEventListener: () => {}, removeEventListener: () => {},
        addListener: () => {}, removeListener: () => {}, dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
    target.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} };
    HTMLCanvasElement.prototype.getContext = (() => new Proxy({}, {
        get: (_target, key) => {
            if (key === 'measureText') return () => ({ width: 7 });
            if (/Ratio$/.test(String(key))) return 1;
            if (key === 'getImageData' || key === 'createImageData') return () => ({ data: new Uint8ClampedArray(4) });
            return () => {};
        },
        set: () => true,
    })) as unknown as typeof HTMLCanvasElement.prototype.getContext;
    Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { write: async () => {}, writeText: async () => {}, readText: async () => '' },
    });
    target.ClipboardItem ??= class {
        constructor(items: Record<string, unknown>) {
            for (const value of Object.values(items)) Promise.resolve(value).catch(() => {});
        }
    };
});

vi.mock('../monaco-config', async () => ({ default: await import('monaco-editor') }));
vi.mock('./LazyMarkdownPreview', () => ({ LazyMarkdownPreview: () => <p>preview</p> }));

import { loader } from '@monaco-editor/react';
import * as monaco from 'monaco-editor';
import { EditorPanel } from './EditorPanel';
import { SplitView } from './SplitView';
import { modelUriForTab, syncKeptModel } from '../utils/editorModels';
import type { Settings, Tab } from '../types';

loader.config({ monaco });
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const roots: Root[] = [];
afterEach(() => {
    for (const root of roots.splice(0)) act(() => root.unmount());
    monaco.editor.getModels().forEach(model => model.dispose());
    document.body.innerHTML = '';
});

/** One pane that shows a tab in the editor or, for null, as a preview. */
function pane() {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = createRoot(host);
    roots.push(root);
    const onChange = vi.fn();
    let view: monaco.editor.IStandaloneCodeEditor | null = null;
    const show = async (content: string | null, { tabId = 't1', readOnly = false } = {}) => {
        await act(async () => {
            root.render(content === null ? <p>preview</p> : (
                <EditorPanel
                    modelPath={modelUriForTab(tabId)} content={content} language="plaintext" editorTheme="vs"
                    fontSize={14} fontFamily="monospace" wordWrap={false} showMinimap={false}
                    isReadOnly={readOnly} enableColumnSelection={false} tabSize={4} insertSpaces
                    cursorLine={1} cursorColumn={1} scrollTop={0} scrollLeft={0}
                    onChange={onChange} onCursorChange={() => {}}
                    onEditorReady={ready => { view = ready; }}
                />
            ));
        });
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 30)); });
    };
    return {
        show,
        onChange,
        model: () => view!.getModel()!,
        type: (text: string) => act(() => {
            view!.executeEdits('test', [{ range: new monaco.Range(1, 1, 1, 1), text }]);
        }),
    };
}

describe('returning to the editor from the Markdown preview', () => {
    it('shows text reloaded during the preview, and typing keeps it', async () => {
        const { show, onChange, model, type } = pane();
        await show('# old');
        await show(null);
        await show('# new from disk\nmore');

        expect(model().getValue()).toBe('# new from disk\nmore');
        expect(onChange).not.toHaveBeenCalled(); // a reload is not an edit
        type('X');
        expect(onChange).toHaveBeenLastCalledWith('X# new from disk\nmore');
    });

    it('drops edits that were reverted during the preview', async () => {
        const { show, onChange, model, type } = pane();
        await show('saved');
        type('unsaved ');
        await show('unsaved saved');
        await show(null);
        onChange.mockClear();
        await show('saved');

        expect(model().getValue()).toBe('saved');
        expect(onChange).not.toHaveBeenCalled();
    });

    it('updates a read-only document too', async () => {
        const { show, model } = pane();
        await show('old', { readOnly: true });
        await show(null);
        await show('new', { readOnly: true });
        expect(model().getValue()).toBe('new');
    });

    it('leaves an unchanged document and its undo history alone', async () => {
        const { show, model, type } = pane();
        // Mixed line endings: Monaco keeps one style, which is not a change.
        await show('one\r\ntwo\nthree\r\n');
        type('X');
        const edited = model().getValue();
        await show(edited);
        const version = model().getVersionId();
        await show(null);
        await show(edited);
        expect(model().getVersionId()).toBe(version);
        await act(async () => { await model().undo(); });
        expect(model().getValue()).toBe('one\r\ntwo\r\nthree\r\n');
    });

    it('does not rewrite a freshly opened document with mixed line endings', async () => {
        const { show, model } = pane();
        await show('one\r\ntwo\nthree\r\n');
        expect(model().getVersionId()).toBe(1);
        expect(model().canUndo()).toBe(false);
    });

    it('never takes back text typed in another pane showing the same tab', async () => {
        const first = pane();
        const second = pane();
        await first.show('text');
        first.type('new ');
        // The second pane mounts with the text from before that edit.
        await second.show('text');
        expect(first.model().getValue()).toBe('new text');
    });
});

describe('returning to a tab whose text changed in the background', () => {
    it('shows the new text even when the tab left behind has the same text', async () => {
        const { show, onChange, model, type } = pane();
        await show('b, old', { tabId: 'b' });
        await show('same', { tabId: 'a' });
        onChange.mockClear();
        await show('same', { tabId: 'b' });

        expect(model().uri.toString()).toBe(modelUriForTab('b'));
        expect(model().getValue()).toBe('same');
        expect(onChange).not.toHaveBeenCalled(); // catching up is not an edit
        type('X');
        expect(onChange).toHaveBeenLastCalledWith('Xsame');
    });

    it('updates a read-only document too', async () => {
        const { show, onChange, model } = pane();
        await show('b, old', { tabId: 'b', readOnly: true });
        await show('same', { tabId: 'a' });
        await show('same', { tabId: 'b', readOnly: true });
        expect(model().getValue()).toBe('same');
        expect(onChange).not.toHaveBeenCalled();
    });

    it('keeps the undo history of a tab that did not change', async () => {
        const { show, model, type } = pane();
        await show('b', { tabId: 'b' });
        type('X');
        const version = model().getVersionId();
        await show('Xb', { tabId: 'a' });
        await show('Xb', { tabId: 'b' });
        expect(model().getVersionId()).toBe(version);
        await act(async () => { await model().undo(); });
        expect(model().getValue()).toBe('b');
    });

    it('never takes back text typed in another pane showing that tab', async () => {
        const first = pane();
        const second = pane();
        await first.show('text', { tabId: 'b' });
        await second.show('text', { tabId: 'a' });
        first.type('new ');
        // The second pane switches with the text from before that edit.
        await second.show('text', { tabId: 'b' });
        expect(first.model().getValue()).toBe('new text');
    });
});

describe('one tab in both panes of the split view', () => {
    const settings = {
        editorTheme: 'vs', fontSize: 14, fontFamily: 'monospace', wordWrap: false, showMinimap: false,
        enableColumnSelection: false, tabSize: 4, insertSpaces: true, keybindings: {},
    } as unknown as Settings;

    it('shows text reloaded during the preview in both, and typing keeps it', async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const root = createRoot(host);
        roots.push(root);
        const views: Record<string, monaco.editor.IStandaloneCodeEditor | null> = {};
        const onLeftChange = vi.fn();
        const onRightChange = vi.fn();
        const show = async (content: string, isPreview: boolean) => {
            const tab = {
                id: 't1', path: '/notes.md', title: 'notes.md', content, isPreview, language: 'markdown',
                cursorLine: 1, cursorColumn: 1, scrollTop: 0, scrollLeft: 0, isReadOnly: false,
            } as Tab;
            await act(async () => {
                root.render(
                    <SplitView
                        leftTab={tab} rightTab={tab} settings={settings}
                        onLeftChange={onLeftChange} onRightChange={onRightChange}
                        onLeftCursorChange={() => {}} onRightCursorChange={() => {}}
                        onLeftScrollChange={() => {}} onRightScrollChange={() => {}}
                        onLeftEditorReady={ready => { views.left = ready; }}
                        onRightEditorReady={ready => { views.right = ready; }}
                    />
                );
            });
            await act(async () => { await new Promise(resolve => setTimeout(resolve, 30)); });
        };

        await show('# old', false);
        await show('# old', true);
        await show('# new from disk', true);
        await show('# new from disk', false);

        expect(views.left!.getValue()).toBe('# new from disk');
        expect(views.right!.getValue()).toBe('# new from disk');
        expect(onLeftChange).not.toHaveBeenCalled(); // a reload is not an edit
        expect(onRightChange).not.toHaveBeenCalled();
        act(() => { views.left!.executeEdits('test', [{ range: new monaco.Range(1, 1, 1, 1), text: 'X' }]); });
        expect(onLeftChange).toHaveBeenLastCalledWith('X# new from disk');
        expect(onRightChange).toHaveBeenLastCalledWith('X# new from disk');
    });
});

describe('syncKeptModel', () => {
    it('updates an unattached model as one undoable step', async () => {
        const model = monaco.editor.createModel('old');
        syncKeptModel(model, 'new');
        expect(model.getValue()).toBe('new');
        await model.undo();
        expect(model.getValue()).toBe('old');
    });

    it('ignores a disposed model', () => {
        const model = monaco.editor.createModel('old');
        model.dispose();
        expect(() => syncKeptModel(model, 'new')).not.toThrow();
    });
});
