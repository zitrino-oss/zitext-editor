// @vitest-environment jsdom
/** A pattern is timed the way the editor will run it: same flags, same text. */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { editor } from 'monaco-editor';

const check = vi.hoisted(() => vi.fn(async (..._run: unknown[]) => 'ok'));
vi.mock('./heavyTasks', () => ({ checkRegexSpeed: check }));

// @ts-expect-error Monaco publishes no types for its internal modules.
import { SearchParams } from 'monaco-editor/esm/vs/editor/common/model/textModelSearch.js';
import { checkEditorRegex, isMultilinePattern } from './editorRegex';

const model = (text: string) => ({ getValue: (eol: number) => (eol === 1 ? text.replace(/\r\n/g, '\n') : text) }) as unknown as editor.ITextModel;

describe('checkEditorRegex', () => {
    beforeEach(() => { check.mockClear(); });
    afterEach(() => { vi.restoreAllMocks(); });

    const patterns = [
        'a+', '^a$', '(a+)+b', '\\p{L}+', 'a\\nb', 'a\nb', '\\r', '\\W+', '[\\W]', '\\\\n', '\\\\\\n', '\\w\\s\\d', '\\\\W', '\\u000a', '[^x]',
    ];

    it.each(patterns)('agrees with Monaco about /%s/', async pattern => {
        const regex: RegExp = new SearchParams(pattern, true, false, null).parseSearchRequest().regex;
        expect(isMultilinePattern(pattern)).toBe(regex.multiline);
        await checkEditorRegex(model('text'), pattern, false);
        const [source, flags, , options] = check.mock.calls[0] as [string, string, string, { byLine: boolean }];
        expect(source).toBe(regex.source.replace(/\\n/g, pattern.includes('\n') ? '\n' : '\\n'));
        expect([...flags].sort().join('')).toBe(regex.flags);
        expect(options.byLine).toBe(!regex.multiline);
    });

    it('takes the text without the carriage returns of a CRLF document', async () => {
        await checkEditorRegex(model('one\r\ntwo'), 'o$', true, { timeLimitMs: 300 });
        expect(check).toHaveBeenCalledWith('o$', 'gu', 'one\ntwo', { timeLimitMs: 300, byLine: true });
    });

    it('goes through a long unusual pattern quickly', () => {
        const started = performance.now();
        expect(isMultilinePattern('\\\\'.repeat(50_000))).toBe(false);
        expect(performance.now() - started).toBeLessThan(500);
    });
});
