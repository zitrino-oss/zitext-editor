/**
 * Markdown to (unsanitized) HTML for the preview. Runs in the background
 * worker, where it can be stopped. Sanitizing and displaying the result need
 * the page's DOM and can't be stopped, so HTML that would be slow there is
 * refused here: size alone says little, as a few kilobytes of unclosed or
 * deeply nested tags become millions of operations.
 */
import { marked } from 'marked';
import { PREVIEW_TOO_COMPLEX } from './previewLimits';

export const MAX_PREVIEW_INPUT_CHARS = 2_000_000;
/** Also covers the copies the browser makes of unclosed formatting tags. */
const MAX_HTML_CHARS = 5_000_000;
const MAX_ELEMENTS = 250_000;
const MAX_DEPTH = 100;
/** The nesting depth of every element, added up: the sanitizer's work when it unwraps tags. */
const MAX_TOTAL_DEPTH = 3_000_000;
/** The sanitizer's work grows with the square of this. */
const MAX_ATTRIBUTES = 200;

const VOID_TAGS = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
/** Left open, the browser re-creates these around everything that follows. */
const FORMATTING_TAGS = new Set(['a', 'b', 'big', 'code', 'em', 'font', 'i', 'nobr', 's', 'small', 'strike', 'strong', 'tt', 'u']);
/** Their content is text, not markup. */
const RAW_TEXT_TAGS = new Set(['iframe', 'noembed', 'noframes', 'plaintext', 'script', 'style', 'textarea', 'title', 'xmp']);

/** Elements that a start tag closes implicitly, so unclosed ones don't count as nesting. */
const IMPLIED_END: Record<string, string[]> = {
    li: ['p', 'li'],
    dt: ['p', 'dt', 'dd'],
    dd: ['p', 'dt', 'dd'],
    td: ['p', 'td', 'th'],
    th: ['p', 'td', 'th'],
    tr: ['p', 'td', 'th', 'tr'],
    thead: ['p', 'td', 'th', 'tr', 'thead', 'tbody', 'tfoot'],
    tbody: ['p', 'td', 'th', 'tr', 'thead', 'tbody', 'tfoot'],
    tfoot: ['p', 'td', 'th', 'tr', 'thead', 'tbody', 'tfoot'],
    option: ['option'],
};
for (const tag of ['address', 'article', 'aside', 'blockquote', 'details', 'div', 'dl', 'figure', 'footer',
    'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'header', 'hr', 'main', 'nav', 'ol', 'p', 'pre', 'section', 'table', 'ul']) {
    IMPLIED_END[tag] = ['p'];
}

export class PreviewTooComplex extends Error {
    constructor() {
        super(PREVIEW_TOO_COMPLEX);
        this.name = 'PreviewTooComplex';
    }
}

/**
 * One pass over the tags, keeping a rough copy of the browser's open-element
 * stack. Where the two could differ it counts more, not less.
 */
export function assertPreviewableHtml(html: string): void {
    if (html.length > MAX_HTML_CHARS) throw new PreviewTooComplex();
    const tagName = /<(\/?)([a-z][^\s/>]*)/iy;
    const attribute = /[\s/]*[^\s/>][^\s/>=]*(?:\s*=\s*(?:"[^"]*"?|'[^']*'?|[^\s>]+)?)?/y;
    const commentEnd = /--!?>/g;
    const open: { name: string; chars: number }[] = [];
    // Formatting tags not yet closed, including ones a parent's end tag passed over.
    let formatting = 0;
    let formattingChars = 0;
    let elements = 0;
    let totalDepth = 0;
    let copiedChars = 0;
    let foreign = 0; // open <svg>/<math>, where "raw text" tags hold markup

    for (let start = html.indexOf('<'); start >= 0;) {
        tagName.lastIndex = start;
        const tag = tagName.exec(html);
        let next: number;
        if (!tag) {
            if (html.startsWith('<!--', start)) {
                commentEnd.lastIndex = start + 2;
                next = commentEnd.exec(html) ? commentEnd.lastIndex : html.length;
                elements++;
            } else if (/^<[!?/]/.test(html.slice(start, start + 2))) {
                const end = html.indexOf('>', start);
                next = end < 0 ? html.length : end + 1;
                elements++;
            } else {
                next = start + 1;
            }
        } else {
            const closing = tag[1] === '/';
            const name = tag[2].toLowerCase();
            let position = tagName.lastIndex;
            let attributes = 0;
            for (attribute.lastIndex = position; attribute.exec(html); attribute.lastIndex = position) {
                position = attribute.lastIndex;
                if (++attributes > MAX_ATTRIBUTES) throw new PreviewTooComplex();
            }
            const end = html.indexOf('>', position);
            next = end < 0 ? html.length : end + 1;

            copiedChars += formattingChars;
            elements += formatting;
            // "</p>" and "</br>" create an element even with nothing to close.
            if (!closing || name === 'p' || name === 'br') elements++;

            if (closing) {
                const top = open[open.length - 1];
                if (top?.name === name) {
                    open.pop();
                    if (FORMATTING_TAGS.has(name)) {
                        formatting--;
                        formattingChars -= top.chars;
                    }
                    if (name === 'svg' || name === 'math') foreign--;
                } else if (!FORMATTING_TAGS.has(name)) {
                    const at = open.map(entry => entry.name).lastIndexOf(name);
                    if (at >= 0) open.length = at;
                }
            } else {
                totalDepth += open.length;
                if (!VOID_TAGS.has(name)) {
                    const implied = IMPLIED_END[name];
                    while (implied && implied.includes(open[open.length - 1]?.name)) open.pop();
                    const chars = next - start;
                    open.push({ name, chars });
                    if (open.length > MAX_DEPTH) throw new PreviewTooComplex();
                    if (FORMATTING_TAGS.has(name)) {
                        formatting++;
                        formattingChars += chars;
                    }
                    if (name === 'svg' || name === 'math') foreign++;
                    if (RAW_TEXT_TAGS.has(name) && !foreign) {
                        const rawEnd = new RegExp(`</${name}(?=[\\s/>])`, 'ig');
                        rawEnd.lastIndex = next;
                        const found = name === 'plaintext' ? null : rawEnd.exec(html);
                        next = found ? found.index : html.length;
                    }
                }
            }
        }
        if (elements > MAX_ELEMENTS || totalDepth > MAX_TOTAL_DEPTH
            || html.length + copiedChars > MAX_HTML_CHARS) throw new PreviewTooComplex();
        start = html.indexOf('<', next);
    }
}

export function renderMarkdown(text: string): string {
    if (text.length > MAX_PREVIEW_INPUT_CHARS) throw new PreviewTooComplex();
    const html = marked.parse(text, { async: false });
    assertPreviewableHtml(html);
    return html;
}
