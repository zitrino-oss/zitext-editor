// @vitest-environment jsdom
/**
 * Slow regular expressions are refused instead of freezing the window.
 * The background check is mocked; the bar and the text model
 * are real.
 */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.hoisted(() => {
    // Monaco's browser feature probes that jsdom does not implement.
    (document as unknown as { queryCommandSupported: () => boolean }).queryCommandSupported = () => false;
    if (!window.matchMedia) {
        window.matchMedia = ((query: string) => ({
            matches: false, media: query, onchange: null,
            addEventListener: () => {}, removeEventListener: () => {},
            addListener: () => {}, removeListener: () => {}, dispatchEvent: () => false,
        })) as unknown as typeof window.matchMedia;
    }
    Element.prototype.scrollIntoView ??= function scrollIntoView() {};
    // Monaco's clipboard service listens for clicks and writes via this API.
    Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { write: async () => {}, writeText: async () => {}, readText: async () => '' },
    });
    // Like the browser's, it takes ownership of the promises it is given (Monaco
    // cancels them later; unobserved they would surface as unhandled rejections).
    (globalThis as { ClipboardItem?: unknown }).ClipboardItem ??= class ClipboardItem {
        constructor(items: Record<string, unknown>) {
            for (const value of Object.values(items)) Promise.resolve(value).catch(() => {});
        }
    };
});

const guard = vi.hoisted(() => ({
    verdict: 'slow' as 'ok' | 'slow',
    /** Decides by text instead, when set. */
    judge: null as ((text: string) => 'ok' | 'slow') | null,
    /** Checks wait for this promise. */
    hold: null as Promise<void> | null,
    checks: 0,
    runs: [] as string[][],
    byLine: [] as unknown[],
}));
vi.mock('../utils/heavyTasks', () => ({
    regexGuardAvailable: () => true,
    checkRegexSpeed: async (pattern: string, flags: string, text: string, options?: { byLine?: boolean }) => {
        guard.checks++;
        guard.runs.push([pattern, flags, text]);
        guard.byLine.push(options?.byLine);
        await guard.hold;
        return guard.judge ? guard.judge(text) : guard.verdict;
    },
}));

import * as monaco from 'monaco-editor';
import type { editor } from 'monaco-editor';
import { FindReplaceBar } from './FindReplaceBar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** Minimal editor view over a real model: selection, edits, undo stops. */
function makeEditor(model: editor.ITextModel) {
    let selection = new monaco.Selection(1, 1, 1, 1);
    return {
        getModel: () => model,
        getSelection: () => selection,
        setSelection: (range: monaco.IRange) => {
            selection = new monaco.Selection(range.startLineNumber, range.startColumn, range.endLineNumber, range.endColumn);
        },
        revealRangeInCenter: () => {},
        focus: () => {},
        pushUndoStop: () => { model.pushStackElement(); return true; },
        executeEdits: (_source: string, edits: { range: monaco.IRange; text: string }[]) => {
            model.pushEditOperations([], edits.map(e => ({ range: e.range, text: e.text })), () => null);
            return true;
        },
        onDidChangeModelContent: (listener: () => void) => model.onDidChangeContent(listener),
        onDidChangeModel: () => ({ dispose() {} }),
    } as unknown as editor.IStandaloneCodeEditor;
}

let cleanup: (() => void) | undefined;
afterEach(() => {
    cleanup?.();
    cleanup = undefined;
    guard.judge = null;
    guard.hold = null;
});

function renderBar(text: string) {
    const model = monaco.editor.createModel(text);
    const ed = makeEditor(model);
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = createRoot(host);
    act(() => root.render(
        <FindReplaceBar isOpen showReplace onClose={() => {}} getEditor={() => ed} />,
    ));
    cleanup = () => { act(() => root.unmount()); host.remove(); model.dispose(); };
    const inputs = host.querySelectorAll<HTMLInputElement>('input.fr-input');
    return { host, model, ed, find: inputs[0], replace: inputs[1] };
}

function type(input: HTMLInputElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    act(() => {
        setter.call(input, value);
        input.dispatchEvent(new Event('input', { bubbles: true }));
    });
}
function clickButton(host: Element, title: string) {
    act(() => (host.querySelector(`button[title="${title}"]`) as HTMLButtonElement).click());
}
const count = (host: Element) => host.querySelector('.fr-count')?.textContent;

const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });

describe('Regular expressions in Find', () => {
    it('a pattern too slow for the document is not run, and the bar says so', async () => {
        guard.verdict = 'slow';
        const { host, model, find, replace } = renderBar('aaaaaaaaaaaaaaaaaaaaaaaaaaaab');
        clickButton(host, 'Regex');
        type(find, '(a+)+$');
        await settle();
        expect(count(host)).toBe('Too slow');
        type(replace, 'x');
        clickButton(host, 'Replace All');
        expect(model.getValue()).toBe('aaaaaaaaaaaaaaaaaaaaaaaaaaaab');
    });

    it('a pattern that finishes is searched once checked, and checked only once', async () => {
        guard.verdict = 'ok';
        guard.checks = 0;
        const { host, find } = renderBar('one two one');
        clickButton(host, 'Regex');
        type(find, 'o\\w+');
        await settle();
        expect(count(host)).toBe('1 of 2');
        clickButton(host, 'Match Case');
        clickButton(host, 'Match Case');
        await settle();
        expect(guard.checks).toBe(2); // one per pattern + case setting
    });
});

describe('Regular expressions in Find while the document changes', () => {
    /** Keeps checks from finishing until the returned function is called. */
    function holdChecks() {
        let release = () => {};
        guard.hold = new Promise<void>(resolve => { release = resolve; });
        return async () => {
            guard.hold = null;
            release();
            await settle();
        };
    }
    const typeInDocument = (model: editor.ITextModel, column: number, text: string) => act(() => {
        model.pushEditOperations([], [{ range: new monaco.Range(1, column, 1, column), text }], () => null);
    });
    /** Longer than the bar waits before it searches changed text. */
    const refreshed = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 60)); });

    it('checks the text again after an edit, before it is searched', async () => {
        guard.judge = text => (text.includes('!') ? 'slow' : 'ok');
        const { host, model, find } = renderBar('aaaaaaaaaaaaaaaaaaaaaaaaaaaab');
        clickButton(host, 'Regex');
        type(find, '(a+)+b');
        await settle();
        expect(count(host)).toBe('1 of 1');

        const search = vi.spyOn(model, 'findMatches');
        act(() => model.setValue('aaaaaaaaaaaaaaaaaaaaaaaaaaaa!'));
        await refreshed();
        expect(count(host)).toBe('Too slow');
        expect(search).not.toHaveBeenCalled();
    });

    it('searches again once an edit makes the text harmless', async () => {
        guard.judge = text => (text.includes('!') ? 'slow' : 'ok');
        const { host, model, find } = renderBar('aaaa!');
        clickButton(host, 'Regex');
        type(find, '(a+)+b');
        await settle();
        expect(count(host)).toBe('Too slow');
        act(() => model.setValue('aaaab'));
        await refreshed();
        expect(count(host)).toBe('1 of 1');
    });

    it('keeps the count and the cursor while typed text is checked', async () => {
        guard.verdict = 'ok';
        const { host, model, ed, find } = renderBar('a1 a2 a3');
        clickButton(host, 'Regex');
        type(find, 'a\\d');
        await settle();
        expect(count(host)).toBe('1 of 3');

        const release = holdChecks();
        ed.setSelection(new monaco.Range(1, 9, 1, 9));
        typeInDocument(model, 9, ' a4');
        await refreshed();
        expect(count(host)).toBe('1 of 3');
        await release();
        expect(count(host)).toBe('1 of 4');
        expect(ed.getSelection()!.startColumn).toBe(9);
    });

    it('does not select a match under someone who types during the check', async () => {
        guard.verdict = 'ok';
        const release = holdChecks();
        const { host, model, ed, find } = renderBar('a1 a2');
        clickButton(host, 'Regex');
        type(find, 'a\\d');
        ed.setSelection(new monaco.Range(1, 6, 1, 6));
        typeInDocument(model, 6, 'x');
        await refreshed();
        await release();
        expect(count(host)).toBe('1 of 2');
        expect(ed.getSelection()!.isEmpty()).toBe(true);
    });

    it('replaces one match per press, also when the presses come quickly', async () => {
        guard.verdict = 'ok';
        const { host, model, find, replace } = renderBar('a1 a2 a3 a4');
        clickButton(host, 'Regex');
        type(find, '[ab](\\d)');
        type(replace, 'b$1$1');
        await settle();
        clickButton(host, 'Replace');
        await settle();
        // The replacement matches as well; the search goes on after it.
        expect(model.getValue()).toBe('b11 a2 a3 a4');
        expect(count(host)).toBe('2 of 4');

        clickButton(host, 'Replace');
        clickButton(host, 'Replace');
        await settle();
        expect(model.getValue()).toBe('b11 b22 b33 a4');
        expect(count(host)).toBe('4 of 4');
    });

    it('applies Replace All pressed during a check once it is done', async () => {
        guard.verdict = 'ok';
        const { host, model, find, replace } = renderBar('a1 a2');
        const release = holdChecks();
        clickButton(host, 'Regex');
        type(find, 'a');
        type(replace, 'b');
        clickButton(host, 'Replace All');
        expect(model.getValue()).toBe('a1 a2');
        await release();
        expect(model.getValue()).toBe('b1 b2');
    });

    it('drops a waiting replacement when the text is edited or the pattern is slow', async () => {
        guard.verdict = 'ok';
        const { host, model, find, replace } = renderBar('a1 a2');
        let release = holdChecks();
        clickButton(host, 'Regex');
        type(find, 'a');
        type(replace, 'b');
        clickButton(host, 'Replace All');
        typeInDocument(model, 6, ' a3');
        await release();
        await refreshed();
        expect(model.getValue()).toBe('a1 a2 a3');
        expect(count(host)).toBe('1 of 3');

        release = holdChecks();
        guard.verdict = 'slow';
        type(find, 'a+');
        clickButton(host, 'Replace All');
        await release();
        expect(model.getValue()).toBe('a1 a2 a3');
        expect(count(host)).toBe('Too slow');
    });
});

describe('The speed check runs what the search runs', () => {
    function renderPreviewBar(text: string) {
        const body = document.createElement('div');
        body.textContent = text;
        const host = document.createElement('div');
        document.body.append(body, host);
        const root = createRoot(host);
        const view = (previewActive: boolean) => (
            <FindReplaceBar isOpen showReplace={false} onClose={() => {}} getEditor={() => null}
                getPreviewElement={() => body} previewActive={previewActive} />
        );
        act(() => root.render(view(true)));
        cleanup = () => { act(() => root.unmount()); host.remove(); body.remove(); };
        const find = host.querySelector<HTMLInputElement>('input.fr-input')!;
        return { host, body, find, rerender: (active: boolean) => act(() => root.render(view(active))) };
    }

    it('checks the wrapped Whole Word pattern in the preview before running it', async () => {
        guard.verdict = 'slow';
        guard.runs = [];
        const { host, body, find } = renderPreviewBar('one two one');
        clickButton(host, 'Regex');
        clickButton(host, 'Whole Word');
        type(find, 'o\\w+');
        await settle();
        expect(guard.runs[guard.runs.length - 1]).toEqual(['\\b(?:o\\w+)\\b', 'gi', 'one two one']);
        expect(count(host)).toBe('Too slow');
        expect(body.querySelector('mark')).toBeNull();
    });

    it('checks again when the preview shows different text', async () => {
        guard.verdict = 'ok';
        const { host, body, find, rerender } = renderPreviewBar('one two one');
        clickButton(host, 'Regex');
        type(find, 'o\\w+');
        await settle();
        expect(count(host)).toBe('1 of 2');

        guard.verdict = 'slow';
        body.textContent = 'another document: one';
        rerender(false);
        rerender(true);
        await settle();
        expect(count(host)).toBe('Too slow');
        expect(body.querySelector('mark')).toBeNull();
    });

    it('checks editor searches with Monaco\'s flags and line endings', async () => {
        guard.verdict = 'ok';
        guard.runs = [];
        const { host, find } = renderBar('one\r\ntwo');
        clickButton(host, 'Regex');
        type(find, '\\p{L}+');
        await settle();
        expect(guard.runs).toEqual([['\\p{L}+', 'giu', 'one\ntwo']]);
    });

    it('checks line by line, or the whole text for a pattern that can match a line break', async () => {
        guard.verdict = 'ok';
        guard.byLine = [];
        const { host, find } = renderBar('one\ntwo');
        clickButton(host, 'Regex');
        type(find, 'o');
        type(find, 'e\\nt');
        await settle();
        expect(guard.byLine).toEqual([true, false]);
        expect(guard.runs[guard.runs.length - 1][1]).toBe('gimu');
        expect(count(host)).toBe('1 of 1');
    });
});
