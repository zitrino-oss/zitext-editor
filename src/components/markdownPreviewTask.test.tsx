// @vitest-environment jsdom
/**
 * The preview is parsed off the UI thread: slow or oversized documents show a
 * message, and a superseded parse is stopped and can't replace a newer one.
 * The background task is faked; sanitizing is real.
 */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

interface Task { text: string; timeoutMs: number; signal: AbortSignal; resolve: (html: string) => void; reject: (error: Error) => void }
const fake = vi.hoisted(() => ({ tasks: [] as Task[] }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../services/ErrorService', () => ({ errorService: { showError: vi.fn() } }));
vi.mock('../utils/heavyTasks', () => ({
    HeavyTaskTimeout: class HeavyTaskTimeout extends Error {},
    runHeavyTaskOffThread: (task: { text: string }, timeoutMs: number, signal: AbortSignal) =>
        new Promise<string>((resolve, reject) => {
            fake.tasks.push({ text: task.text, timeoutMs, signal, resolve, reject });
        }),
}));

import { HeavyTaskTimeout } from '../utils/heavyTasks';
import { MarkdownPreview } from './MarkdownPreview';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let cleanup: (() => void) | undefined;
afterEach(() => { cleanup?.(); cleanup = undefined; fake.tasks.length = 0; });

const wait = (ms = 0) => act(async () => { await new Promise(resolve => setTimeout(resolve, ms)); });

function setup(content: string, path = '/a.md') {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = createRoot(host);
    const render = (next: string, nextPath = path) =>
        act(() => root.render(<MarkdownPreview content={next} documentPath={nextPath} />));
    render(content);
    let mounted = true;
    const unmount = () => { if (mounted) { mounted = false; act(() => root.unmount()); host.remove(); } };
    cleanup = unmount;
    const text = () => host.querySelector('.markdown-body')?.textContent ?? '';
    const problem = () => host.querySelector('.markdown-preview-problem')?.textContent ?? null;
    const finish = async (index: number, html: string) => { fake.tasks[index].resolve(html); await wait(); };
    return { host, render, unmount, text, problem, finish };
}

describe('MarkdownPreview parsing', () => {
    it('hands the parse to the background task with a time limit and sanitizes its result', async () => {
        const view = setup('# One');
        expect(fake.tasks.map(task => [task.text, task.timeoutMs])).toEqual([['# One', 3000]]);
        await view.finish(0, '<h1 onclick="x()">One</h1><script>x()</script>');
        expect(view.host.querySelector('.markdown-body')?.innerHTML).toBe('<h1>One</h1>');
    });

    it('stops a superseded parse and never lets it replace a newer one', async () => {
        const view = setup('one');
        view.render('two');
        expect(fake.tasks[0].signal.aborted).toBe(true);
        await wait(200);
        await view.finish(1, '<p>two</p>');
        await view.finish(0, '<p>one</p>');
        expect(view.text()).toBe('two');
    });

    it('replaces old content with a message when the parse takes too long, then recovers', async () => {
        const view = setup('one');
        await view.finish(0, '<p>one</p>');
        view.render('slow');
        await wait(200);
        fake.tasks[1].reject(new HeavyTaskTimeout());
        await wait();
        expect(view.text()).toBe('');
        expect(view.problem()).toBe('This document takes too long to preview.');

        view.render('fine');
        await wait(200);
        await view.finish(2, '<p>fine</p>');
        expect(view.problem()).toBeNull();
        expect(view.text()).toBe('fine');
    });

    it('says when a document is too complex', async () => {
        const view = setup('huge');
        const message = 'This document is too large or too deeply nested to preview.';
        fake.tasks[0].reject(new Error(message));
        await wait();
        expect(view.problem()).toBe(message);
    });

    it('does not blame the document for an unexpected failure', async () => {
        const view = setup('one');
        fake.tasks[0].reject(new Error('Background task failed'));
        await wait();
        expect(view.problem()).toBe('This document could not be previewed.');
    });

    it('does not show one document\'s preview for another while it is being made', async () => {
        const view = setup('one');
        await view.finish(0, '<p>one</p>');
        view.render('two', '/b.md');
        expect(view.text()).toBe('');
    });

    it('stops the parse when the preview closes', () => {
        const view = setup('one');
        view.unmount();
        expect(fake.tasks[0].signal.aborted).toBe(true);
    });
});
