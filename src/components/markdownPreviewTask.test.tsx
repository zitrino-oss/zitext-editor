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

import DOMPurify from 'dompurify';
import { marked } from 'marked';
import { HeavyTaskTimeout } from '../utils/heavyTasks';
import { HIDDEN_TAGS, SHOWN_TAGS, toPreviewHtml } from '../utils/previewHtml';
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

describe('MarkdownPreview and the parser in the background task', () => {
    const body = (view: ReturnType<typeof setup>) => view.host.querySelector('.markdown-body')!;

    it('agree on the tags that are shown, unwrapped and removed', async () => {
        const sanitize = vi.spyOn(DOMPurify, 'sanitize');
        const view = setup('one');
        await view.finish(0, '<p>one</p>');
        const options = sanitize.mock.calls[0][1]!;
        sanitize.mockRestore();
        expect([...SHOWN_TAGS].sort()).toEqual([...options.ALLOWED_TAGS as string[]].sort());

        const unwrapped = ['section', 'button', 'select', 'textarea', 'form', 'font', 'nobr', 'object', 'ruby', 'x-y', 'center'];
        // The parser itself ignores these two where text is allowed.
        const removed = [...HIDDEN_TAGS].filter(tag => tag !== 'head' && tag !== 'colgroup');
        for (const tag of [...removed, ...unwrapped]) {
            const html = `a<${tag}>b</${tag === 'plaintext' ? 'x' : tag}>`;
            expect([tag, toPreviewHtml(html)]).toEqual([tag, unwrapped.includes(tag) ? 'ab' : 'a']);
            expect([tag, DOMPurify.sanitize(html, options)]).toEqual([tag, unwrapped.includes(tag) ? 'ab' : 'a']);
        }
    });

    it('show an ordinary document the same as without that parser', async () => {
        const html = marked.parse([
            '# Title', 'Text with **bold**, *italic*, `code <b>`, [a link](a.md "title") and ![an image](a.png).',
            '- one\n- two\n    1. three\n\n        more\n- [x] done', '> quote\n> > nested', '```js\n\nconst a = 1 < 2;\n```', '| a | b |\n|:-|-:|\n| 1 | 2 &amp; 3 |',
            '<details open><summary>More</summary>\n\ntext\n\n</details>', '<p align="center"><img src="a.png" width="20"><br>centred</p>', '<pre>\n\nraw\n</pre>',
            'a<sup>2</sup> <kbd>Ctrl</kbd> <!-- hidden --> <span title="x">y</span>', '<p>left open', '<section><h2>In a section</h2></section>', '***',
        ].join('\n\n'), { async: false });
        const direct = setup('direct');
        await direct.finish(0, html);
        const expected = body(direct).innerHTML;
        expect(expected).toContain('<h2>In a section</h2>');
        direct.unmount();
        const view = setup('parsed');
        await view.finish(1, toPreviewHtml(html));
        expect(body(view).innerHTML).toBe(expected);
    });

    it('build the same elements, however the document was written', async () => {
        const html = toPreviewHtml(`<div><svg><p><title><!--</title><p>${'<b title=x>'.repeat(3)}<button>${'<p>x</p>'.repeat(50)}<br title="-->">`);
        const written = html.match(/<[a-z]/g)!.length;
        expect(written).toBeGreaterThan(150);
        const view = setup('one');
        await view.finish(0, html);
        expect(body(view).querySelectorAll('*').length).toBe(written);
    });
});
