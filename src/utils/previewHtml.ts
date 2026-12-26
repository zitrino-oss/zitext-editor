/**
 * Turns Markdown's HTML output into HTML the window can show safely fast.
 *
 * The window parses this HTML twice, once to sanitize it and once to display
 * the result, and small inputs can become huge there: tags left open are made
 * again around everything that follows. Guessing at that from the text does
 * not work, so the HTML is parsed here, by the same rules, and the window gets
 * what was measured: this function's result parses back to exactly the tree it
 * was written from, element for element. The sanitizer then has nothing to
 * unwrap or move, and only takes attributes away, so its own output parses to
 * the same tree once more.
 *
 * This is about speed. What is safe to show is decided by the sanitizer alone,
 * which still sees every result.
 */
import { defaultTreeAdapter, html as spec, parse, parseFragment, serialize, type DefaultTreeAdapterTypes } from 'parse5';
import { isPreviewable } from './previewCost';
import { PreviewTooComplex } from './previewLimits';

type ChildNode = DefaultTreeAdapterTypes.ChildNode;
type ParentNode = DefaultTreeAdapterTypes.ParentNode;

/** The tags the sanitizer keeps (its ALLOWED_TAGS). */
export const SHOWN_TAGS = new Set([
    'div', 'span', 'p', 'br', 'hr', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6',
    'strong', 'em', 'b', 'i', 'u', 's', 'del', 'ins', 'mark', 'small', 'sup', 'sub', 'abbr',
    'code', 'pre', 'kbd', 'samp', 'blockquote', 'ul', 'ol', 'li', 'dl', 'dt', 'dd',
    'table', 'thead', 'tbody', 'tfoot', 'tr', 'th', 'td', 'caption',
    'a', 'img', 'details', 'summary', 'figure', 'figcaption', 'input',
]);

/** Of the other tags, those the sanitizer removes with everything in them. It keeps the content of the rest. */
export const HIDDEN_TAGS = new Set([
    'annotation-xml', 'audio', 'colgroup', 'desc', 'foreignobject', 'head', 'iframe', 'math', 'mi', 'mn', 'mo', 'ms', 'mtext',
    'noembed', 'noframes', 'noscript', 'plaintext', 'script', 'selectedcontent', 'style', 'svg', 'template', 'title', 'video', 'xmp',
]);

/** Stops the parser early; a tree this large is refused in any case. */
const MAX_PARSED_ELEMENTS = 100_000;
/** Ordinary documents need two. */
const MAX_ROUNDS = 6;

function parseOptions() {
    let elements = 0;
    return {
        scriptingEnabled: false, // like the sanitizer's parser
        treeAdapter: {
            ...defaultTreeAdapter,
            // Also called for the copies of tags that were left open.
            createElement: (...args: Parameters<typeof defaultTreeAdapter.createElement>) => {
                if (++elements > MAX_PARSED_ELEMENTS) throw new PreviewTooComplex();
                return defaultTreeAdapter.createElement(...args);
            },
        },
    };
}

/** The content of the page the sanitizer makes from the HTML. */
function parsePage(html: string): ParentNode | null {
    const page = parse(html, parseOptions()).childNodes.find(defaultTreeAdapter.isElementNode);
    return page?.childNodes.filter(defaultTreeAdapter.isElementNode).find(element => element.tagName === 'body') ?? null;
}

/** The content the preview's <div> gets from the HTML. */
function parseContent(html: string): ParentNode {
    const div = defaultTreeAdapter.createElement('div', spec.NS.HTML, []);
    return parseFragment(div, html, parseOptions());
}

/** Leaves only what the sanitizer leaves: text and shown tags. */
function keepShown(root: ParentNode): void {
    const parents = [root];
    for (let parent = parents.pop(); parent; parent = parents.pop()) {
        const kept: ChildNode[] = [];
        const pending = [...parent.childNodes].reverse();
        for (let node = pending.pop(); node; node = pending.pop()) {
            if (defaultTreeAdapter.isTextNode(node)) {
                const previous = kept[kept.length - 1];
                if (previous && defaultTreeAdapter.isTextNode(previous)) {
                    previous.value += node.value;
                } else {
                    node.parentNode = parent;
                    kept.push(node);
                }
            } else if (defaultTreeAdapter.isElementNode(node) && node.namespaceURI === spec.NS.HTML) {
                if (SHOWN_TAGS.has(node.tagName)) {
                    node.parentNode = parent;
                    kept.push(node);
                    parents.push(node);
                } else if (!HIDDEN_TAGS.has(node.tagName)) {
                    for (let i = node.childNodes.length - 1; i >= 0; i--) pending.push(node.childNodes[i]);
                }
            }
        }
        // The parser drops a line break right after <pre>. One more keeps the
        // text the same each time it is parsed.
        const [first] = kept;
        if ('tagName' in parent && parent.tagName === 'pre'
            && first && defaultTreeAdapter.isTextNode(first) && first.value.startsWith('\n')) {
            first.value = `\n${first.value}`;
        }
        parent.childNodes = kept;
    }
}

/** @throws PreviewTooComplex for HTML that would hold up the window. */
export function toPreviewHtml(html: string): string {
    let previous: string | null = null;
    let tree = parsePage(html);
    for (let round = 1; tree && round <= MAX_ROUNDS; round++) {
        keepShown(tree);
        // Before writing it out: copies of a long attribute add up only there.
        if (!isPreviewable(tree)) throw new PreviewTooComplex();
        const written = serialize(tree);
        if (written === previous) return written;
        previous = written;
        tree = parseContent(written);
    }
    if (tree) throw new PreviewTooComplex(); // still changing each time
    return '';
}
