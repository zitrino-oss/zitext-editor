/** Background tasks and stale results. */
import { describe, expect, it, vi } from 'vitest';
import { runHeavyTask } from './heavyTaskRunner';
import { applyDataTransformAsync } from './dataTransform';

describe('runHeavyTask', () => {
    it('runs the data tools and counts regex matches (including empty ones)', () => {
        expect(runHeavyTask({ kind: 'formatJson', text: '{"a":1}', indent: 4 })).toBe('{\n    "a": 1\n}');
        expect(runHeavyTask({ kind: 'minifyJson', text: '{ "a" : 1 }' })).toBe('{"a":1}');
        expect(runHeavyTask({ kind: 'regexRun', pattern: 'o', flags: 'g', text: 'foo boo' })).toBe('4');
        expect(runHeavyTask({ kind: 'regexRun', pattern: 'x*', flags: '', text: 'abc' })).toBe('4');
    });
});

describe('applyDataTransformAsync', () => {
    it('drops a result when the document changed while it was computed', async () => {
        let current = '{"a":1}';
        const result = await applyDataTransformAsync(
            { content: current, isReadOnly: false },
            async text => { current = '{"a":1} typed meanwhile'; return text.replace('1', '2'); },
            () => current,
        );
        expect(result.kind).toBe('stale');
    });

    it('applies it otherwise, keeping the line endings', async () => {
        const result = await applyDataTransformAsync(
            { content: 'a: 1\r\n', isReadOnly: false },
            async () => 'a: 2\n',
            () => 'a: 1\r\n',
        );
        expect(result).toEqual({ kind: 'changed', content: 'a: 2\r\n' });
    });
});

describe('stopping a background task', () => {
    it('refuses a task whose signal was already aborted (a newer one replaced it)', async () => {
        const { HeavyTaskAborted, runHeavyTaskOffThread } = await import('./heavyTasks');
        const controller = new AbortController();
        controller.abort();
        await expect(runHeavyTaskOffThread({ kind: 'minifyJson', text: '{}' }, undefined, controller.signal))
            .rejects.toBeInstanceOf(HeavyTaskAborted);
    });

    it('starts no worker for a task aborted while the worker code was loading', async () => {
        const started = vi.fn();
        vi.stubGlobal('Worker', class {});
        vi.doMock('../workers/heavyTasks.worker?worker', () => ({
            default: class { constructor() { started(); } postMessage() {} terminate() {} },
        }));
        try {
            const { HeavyTaskAborted, runHeavyTaskOffThread } = await import('./heavyTasks');
            const controller = new AbortController();
            const task = runHeavyTaskOffThread({ kind: 'minifyJson', text: '{}' }, 1000, controller.signal);
            controller.abort();
            await expect(task).rejects.toBeInstanceOf(HeavyTaskAborted);
            expect(started).not.toHaveBeenCalled();
        } finally {
            vi.doUnmock('../workers/heavyTasks.worker?worker');
            vi.unstubAllGlobals();
        }
    });
});

describe('a background task that never finishes', () => {
    it.each([
        ['a preview', { kind: 'markdown', text: 'x' } as const],
        ['a regular expression', { kind: 'regexRun', pattern: '(a+)+$', flags: 'g', text: 'x' } as const],
    ])('is stopped at the time limit: %s', async (_name, task) => {
        const terminate = vi.fn();
        vi.stubGlobal('Worker', class {});
        vi.stubGlobal('window', globalThis);
        vi.doMock('../workers/heavyTasks.worker?worker', () => ({
            default: class { postMessage() {} terminate() { terminate(); } },
        }));
        try {
            const { HeavyTaskTimeout, runHeavyTaskOffThread } = await import('./heavyTasks');
            await expect(runHeavyTaskOffThread(task, 20)).rejects.toBeInstanceOf(HeavyTaskTimeout);
            expect(terminate).toHaveBeenCalledTimes(1);
        } finally {
            vi.doUnmock('../workers/heavyTasks.worker?worker');
            vi.unstubAllGlobals();
        }
    });
});

describe('running a regular expression to see that it finishes', () => {
    const run = (pattern: string, text: string, byLine = false) =>
        runHeavyTask({ kind: 'regexRun', pattern, flags: 'gu', text, byLine });

    it('goes through the whole text, however many matches come first', () => {
        // A slow last line must be reached, not hidden by the lines before it.
        expect(run('x|a', `${'x\n'.repeat(30_000)}a`, true)).toBe('30001');
        expect(run('x|a', `${'x\n'.repeat(30_000)}a`)).toBe('30001');
    });

    it('runs on each line by itself when asked to', () => {
        // Over the whole text the quotes would pair up across lines.
        expect(run('"[^"]*"|b', '"\nb\n"')).toBe('1');
        expect(run('"[^"]*"|b', '"\nb\n"', true)).toBe('1');
        expect(run('"[^"]*"|b', '"\nb\nb\n"')).toBe('1');
        expect(run('"[^"]*"|b', '"\nb\nb\n"', true)).toBe('2');
        expect(run('^a$', 'a\na', true)).toBe('2');
    });
});
