// @vitest-environment jsdom
/**
 * The preview refuses HTML that would freeze the window while it is sanitized
 * and displayed, and the window builds exactly the elements that were counted.
 */
import { Tokenizer } from 'parse5';
import { describe, expect, it } from 'vitest';
import { MAX_PREVIEW_INPUT_CHARS, renderMarkdown } from './markdownRender';
import { PREVIEW_TOO_COMPLEX } from './previewLimits';
import { runHeavyTask } from './heavyTaskRunner';

const many = (count: number, make: (index: number) => string) => Array.from({ length: count }, (_, i) => make(i)).join('');
/** Formatting tags left open: the browser makes all of them again in every paragraph. */
const copied = (tags: number, paragraphs: number) => `<p>${many(tags, i => `<b title=${i}>`)}${'<p>x'.repeat(paragraphs)}`;
const table = (rows: string) => `<table><tbody>${rows}</tbody></table>`;

describe('renderMarkdown', () => {
    it('renders ordinary documents, including large ones with loose HTML', () => {
        expect(runHeavyTask({ kind: 'markdown', text: '# Title' })).toBe('<h1>Title</h1>\n');
        expect(renderMarkdown('')).toBe('');
        expect(() => renderMarkdown('- **a** [b](http://c.d) `e`\n    - f\n\n> g\n\n|h|\n|-|\n|i|\n\n'.repeat(2000))).not.toThrow();
        expect(() => renderMarkdown('<p>one<p><b><i>two</b></i>\n\n<ul><li>x<li>y</ul>\n\n'.repeat(20))).not.toThrow();
        expect(() => renderMarkdown('<br />\n\n</p>\n\n<textarea><div></textarea>\n\n'.repeat(500))).not.toThrow();
    });

    it.each([
        ['a long log in a code block', `\`\`\`\n${'2026-01-01 12:00:00 INFO something happened\n'.repeat(40_000)}\`\`\``],
        ['a table with thousands of rows', `|a|b|c|d|\n|-|-|-|-|\n${'|1234|some text|2026-01-01|yes|\n'.repeat(5000)}`],
        ['a table with merged cells', table(many(300, () => '<tr><td rowspan="2" colspan="2">a</td><td>b</td></tr><tr><td>c</td></tr>'))],
        ['a long task list', '- [ ] do this\n'.repeat(10_000)],
        ['Arabic', `${'السلام عليكم ورحمة الله. '.repeat(20)}\n\n`.repeat(500)],
        ['Hebrew with English terms', `${'שלום עולם API זה '.repeat(25)}\n\n`.repeat(500)],
        ['Thai', `${'ภาษาไทยเป็นภาษาที่มีระดับเสียงของคำแน่นอน '.repeat(10)}\n\n`.repeat(500)],
        ['Korean', `${'한국어 문장은 띄어쓰기를 합니다. '.repeat(20)}\n\n`.repeat(500)],
        ['Japanese', `${'漢字はカタカナと、APIを使います。'.repeat(20)}\n\n`.repeat(500)],
        ['Chinese without line breaks', '汉字文章。'.repeat(100_000)],
        ['Russian', `${'Привет, это обычный текст. '.repeat(20)}\n\n`.repeat(1000)],
    ])('renders %s', (_name, text) => {
        expect(() => renderMarkdown(text)).not.toThrow();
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
        ['a huge number of elements', '<br>'.repeat(300_000)],
        ['HTML that grows when it is written out', '&'.repeat(1_500_000)],
        ['thousands of form controls', '<input type="datetime-local">'.repeat(10_000)],
        ['a few cells that span a huge grid',
            table(`<tr>${'<td rowspan="65534">x</td>'.repeat(1000)}</tr>${'<tr><td>x</td></tr>'.repeat(3000)}`)],
        ['cells that each span all rows below', table('<tr><td rowspan="0">x</td></tr>'.repeat(3000))],
        ['cells that span millions of columns', table(`<tr>${'<td colspan="1000">x</td>'.repeat(2000)}</tr>`)],
        ['one paragraph that changes direction at every letter', 'a\u05d0'.repeat(50_000)],
        ['one huge paragraph in a script with joined letters', 'السلام عليكم '.repeat(50_000)],
        ['Thai without a single space', 'ภาษาไทย'.repeat(10_000)],
    ])('refuses %s', (_name, text) => {
        expect(() => renderMarkdown(text)).toThrow(PREVIEW_TOO_COMPLEX);
    });
});

/** Inputs that look small, or closed, to anything but an HTML parser. */
const disguised: [string, (rest: string) => string][] = [
    ['a comment opener in an SVG title', rest => `<div><svg><p><title><!--</title>${rest}<br title="-->">`],
    ['a comment opener in CDATA', rest => `<div><svg><![CDATA[ > <!-- ]]></svg>${rest}<br title="-->">`],
    ['a no-break space in an attribute name', rest => `<div><i lang=a\u00A0b=">${rest}<br title=x">`],
    ['a comment opener in raw text', rest => `<div><textarea><!--</textarea>${rest}`],
    ['an ignored raw text tag in a template', rest => `<div><template><col><xmp></template>${rest}`],
    ['an ignored raw text tag in a select', rest => `<div><select><xmp></select>${rest}`],
    ['a button, which is taken away later', rest => `${rest.replace('<p>x', '<button><p>x')}`],
];

describe('the HTML for the window', () => {
    /** Start tags as they are written, before any tree is built from them. */
    const tagsIn = (html: string) => {
        let count = 0;
        const skip = () => {};
        new Tokenizer({ sourceCodeLocationInfo: false }, {
            onStartTag: () => { count += 1; },
            onEndTag: skip, onComment: skip, onDoctype: skip, onEof: skip,
            onCharacter: skip, onNullCharacter: skip, onWhitespaceCharacter: skip,
        }).write(html, true);
        return count;
    };
    const parsed = (html: string) => new DOMParser().parseFromString(html, 'text/html').body.querySelectorAll('*').length;
    const displayed = (html: string) => {
        const div = document.createElement('div');
        div.innerHTML = html;
        return div.querySelectorAll('*').length;
    };

    it.each(disguised)('holds everything the browser makes of %s', (_name, wrap) => {
        const html = renderMarkdown(wrap(copied(20, 30)));
        expect(tagsIn(html)).toBeGreaterThan(300);
        expect(parsed(html)).toBe(tagsIn(html));
        expect(displayed(html)).toBe(tagsIn(html));
    });

    it.each(disguised)('is refused for a small file that grows through %s', (_name, wrap) => {
        const text = wrap(copied(80, 2000));
        expect(text.length).toBeLessThan(10_000);
        expect(() => renderMarkdown(text)).toThrow(PREVIEW_TOO_COMPLEX);
    });

    it('is not nested deeper than the tags in it', () => {
        expect(() => renderMarkdown(`<div>${'<x><div></x>'.repeat(400)}`)).toThrow(PREVIEW_TOO_COMPLEX);
        expect(() => renderMarkdown(`<div>${'<x><div></x>'.repeat(50)}`)).not.toThrow();
    });

    it('holds only tags that are shown, and the text of the others', () => {
        expect(renderMarkdown('<section>a<!-- b --><button>c</button><svg><text>d</text></svg><title>e</title></section>')).toBe('ac');
        expect(renderMarkdown('<frameset><frame></frameset>')).toBe('');
    });

    it('keeps blank lines at the start of preformatted text each time it is parsed', () => {
        const pre = new DOMParser().parseFromString(renderMarkdown('<pre>\n\n\nx</pre>'), 'text/html').querySelector('pre')!;
        expect(pre.textContent).toBe('\n\nx');
    });

    it('builds exactly the elements in it, for thousands of random tag soups', () => {
        const tags = ('a b i em strong code font nobr u s p div span h1 h2 ul ol li dl dt dd table thead tbody tfoot tr td th caption '
            + 'colgroup col form button select option optgroup textarea title style script xmp iframe noembed noscript template svg math '
            + 'desc foreignObject mi mtext annotation-xml pre listing blockquote br hr img input details summary x object marquee applet '
            + 'body html head frameset image rt rp plaintext').split(' ');
        const attributes = ['', '', '', ' title=x', ' title="-->"', " title='</b>'", ' type=hidden', ' a\u00a0b="', ' encoding="text/html"', ' /', ' colspan=2'];
        const other = ['x', ' ', '\n', '&lt;', '\0', '<!--', '-->', '<!-->', '<![CDATA[', ']]>', '<?x', '>', '"', '<!doctype html>', '</', '--!>'];
        let seed = 20_261_226;
        const random = (below: number) => {
            seed = (seed + 0x6d2b79f5) | 0;
            let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
            value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
            return ((value ^ (value >>> 14)) >>> 0) % below;
        };
        const pick = (from: string[]) => from[random(from.length)];
        let elements = 0;
        for (let round = 0; round < 3000; round++) {
            const soup = many(5 + random(100), () => {
                const kind = random(10);
                return kind < 5 ? `<${pick(tags)}${pick(attributes)}>` : kind < 8 ? `</${pick(tags)}>` : pick(other);
            });
            const html = renderMarkdown(`<div>${soup}`);
            const count = tagsIn(html);
            if (parsed(html) !== count || displayed(html) !== count) {
                expect({ soup, parsed: parsed(html), displayed: displayed(html) }).toEqual({ soup, parsed: count, displayed: count });
            }
            elements += count;
        }
        expect(elements).toBeGreaterThan(5000); // the soups are not all empty
    }, 60_000);
});
