/** The preview refuses HTML that would freeze the window while it is sanitized. */
import { describe, expect, it } from 'vitest';
import { assertPreviewableHtml, MAX_PREVIEW_INPUT_CHARS, PreviewTooComplex, renderMarkdown } from './markdownRender';
import { runHeavyTask } from './heavyTaskRunner';

const many = (count: number, make: (index: number) => string) => Array.from({ length: count }, (_, i) => make(i)).join('');

describe('renderMarkdown', () => {
    it('renders ordinary documents, including large ones with loose HTML', () => {
        expect(runHeavyTask({ kind: 'markdown', text: '# Title' })).toBe('<h1>Title</h1>\n');
        expect(() => renderMarkdown('- **a** [b](http://c.d) `e`\n    - f\n\n> g\n\n|h|\n|-|\n|i|\n\n'.repeat(2000))).not.toThrow();
        expect(() => renderMarkdown('<p>one<p><b><i>two</b></i>\n\n<ul><li>x<li>y</ul>\n\n'.repeat(20))).not.toThrow();
        expect(() => renderMarkdown('<br />\n\n</p>\n\n<textarea><div></textarea>\n\n'.repeat(500))).not.toThrow();
    });

    it.each([
        ['an oversized document', 'a'.repeat(MAX_PREVIEW_INPUT_CHARS + 1)],
        ['deeply nested quotes', `${'>'.repeat(300)} a`],
        ['deeply nested tags', '<div>'.repeat(300)],
        ['thousands of attributes on one tag', `<a ${many(1000, i => `a${i} `)}>x</a>`],
        ['unclosed formatting tags repeated in every paragraph',
            `<div>${many(90, i => `<b id=${i}>`)}</div>\n\n${'<p>x</p>'.repeat(5000)}`],
        ['a long attribute copied into every paragraph',
            `<div><b title="${'t'.repeat(10_000)}"></div>\n\n${'<p>x</p>'.repeat(1000)}`],
        ['formatting "closed" only inside comments',
            `${many(90, i => `<b id=${i}><!-- </b> -->`)}${'<p>x</p>'.repeat(5000)}`],
        ['a comment opener inside raw text',
            `<textarea><!--</textarea>${many(90, i => `<b id=${i}>`)}${'<p>x</p>'.repeat(5000)}`],
        ['a huge number of elements', '<br>'.repeat(300_000)],
        ['many elements to unwrap many levels deep', '<x>'.repeat(95) + '<br>'.repeat(40_000)],
    ])('refuses %s', (_name, text) => {
        expect(() => renderMarkdown(text)).toThrow(PreviewTooComplex);
    });

    it('bounds the HTML size', () => {
        expect(() => assertPreviewableHtml('x'.repeat(5_000_001))).toThrow(PreviewTooComplex);
    });
});
