/**
 * Estimates how long the window will take to sanitize and lay out a preview.
 * That work cannot be stopped once it has begun, so a document that would
 * freeze the window has to be recognized before it gets there.
 *
 * The weights are microseconds, measured in headless Chromium on a recent
 * laptop and rounded up. They are for comparing documents: other machines and
 * engines differ, but what is cheap or expensive stays much the same.
 */
import { defaultTreeAdapter as adapter, type DefaultTreeAdapterTypes } from 'parse5';

type Element = DefaultTreeAdapterTypes.Element;
type ParentNode = DefaultTreeAdapterTypes.ParentNode;

/** About 60,000 ordinary elements: Markdown files have 25 to 120 characters for each. */
const MAX_COST = 600_000;
const MAX_DEPTH = 100;
/** Text and attributes together. */
const MAX_CHARS = 5_000_000;
/** On one element. */
const MAX_ATTRIBUTES = 200;

const ELEMENT_COST = 10;
const TAG_COST: Record<string, number> = { a: 15, img: 15, hr: 15, details: 15 };
const CHECKBOX_COST = 15;
/** Other form controls are made of many parts. */
const CONTROL_COST = 100;
const ATTRIBUTE_COST = 3;
/** For each ancestor of each element. */
const DEPTH_COST = 0.03;

/** For each character. Where there is little room, every place the text can break becomes a line of its own. */
interface TextRates { letter: number; ideograph: number; space: number; lineBreak: number }
const WIDE: TextRates = { letter: 0.07, ideograph: 0.3, space: 0.07, lineBreak: 0.4 };
const IN_CELL: TextRates = { letter: 0.07, ideograph: 1, space: 0.8, lineBreak: 0.8 };
/** Each level of a list or quote takes away some width, until even words are broken up. */
const NESTED: TextRates = { letter: 1, ideograph: 1, space: 1, lineBreak: 1 };
const NARROW_DEPTH = 10;

/**
 * Where text goes from one script to another and the font may change. This is
 * less than it really costs (up to 15): Japanese does so in every sentence, and
 * a long Japanese document should be shown late rather than not at all.
 */
const SCRIPT_CHANGE_COST = 3;
/** Between scripts so rare that the browser searches all fonts for them. */
const RARE_SCRIPT_CHANGE_COST = 100;

/** Scripts written from right to left; the browser splits text where the direction changes. */
const isRightToLeft = (script: number) => (script >= 0x05 && script <= 0x08) || (script >= 0xfb && script <= 0xfe);
/** Scripts without spaces between words, for which the browser looks up every line break. */
const needsDictionary = (code: number) =>
    (code >= 0x0e00 && code <= 0x0eff) || (code >= 0x1000 && code <= 0x109f) || (code >= 0x1780 && code <= 0x17ff);

const LATIN = 1;
const HAN = 2;
const KANA = 3;
const HANGUL = 4;

/** Roughly the script of a character, or 0 for one that belongs to the text around it (punctuation, accents). */
function scriptOf(code: number): number {
    if (code < 0x80) return (code >= 0x30 && code <= 0x39) || (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a) ? LATIN : 0;
    if (code < 0xc0 || (code >= 0x300 && code < 0x370) || (code >= 0x2000 && code < 0x2070) || (code >= 0x3000 && code < 0x3040)) return 0;
    if (code < 0x300 || (code >= 0x1e00 && code < 0x1f00)) return LATIN;
    if (code >= 0x3040 && code < 0x3100) return KANA;
    if (code >= 0x2e80 && code < 0xa000) return HAN;
    if (code >= 0xac00 && code < 0xd7b0) return HANGUL;
    if (code >= 0xdc00 && code < 0xe000) return 0; // second half of a character
    if (code >= 0xd800 && code < 0xdc00) return code;
    return code >> 8;
}

const isRare = (script: number) => script >= 0xd800 && script < 0xd83c;

/**
 * Text costs little by the character, except where one paragraph holds very
 * much of it: some of the browser's work then grows with the square of the
 * paragraph's length. Ordinary paragraphs, in any language, are far below that.
 */
class TextCost {
    total = 0;
    private script = 0;
    private turns = 0;
    private shaped = 0;
    private unbroken = 0;

    add(text: string, rates: TextRates): void {
        for (let i = 0; i < text.length; i++) {
            const code = text.charCodeAt(i);
            if (code === 0x20 || code === 0x0a || code === 0x09) {
                this.total += code === 0x0a ? rates.lineBreak : rates.space;
                this.endWord();
                continue;
            }
            const own = scriptOf(code);
            const script = own || this.script;
            // Text can also break after punctuation.
            this.total += own === 0 ? rates.space : own === HAN || own === KANA || own === HANGUL ? rates.ideograph : rates.letter;
            if (script !== this.script) {
                if (this.script !== 0) {
                    this.total += isRare(script) ? RARE_SCRIPT_CHANGE_COST : SCRIPT_CHANGE_COST;
                    if (isRightToLeft(script) || isRightToLeft(this.script)) this.turns++;
                }
                this.script = script;
            }
            if (script !== LATIN && script !== HAN) this.shaped++;
            if (needsDictionary(code)) this.unbroken++;
        }
    }

    private endWord(): void {
        this.total += 0.012 * this.unbroken ** 2;
        this.unbroken = 0;
    }

    endParagraph(): void {
        this.endWord();
        this.total += 1e-4 * this.shaped ** 2 + 2e-3 * this.turns ** 2;
        this.script = this.turns = this.shaped = 0;
    }
}

function elementCost(element: Element): number {
    if (element.tagName !== 'input') return TAG_COST[element.tagName] ?? ELEMENT_COST;
    return element.attrs.some(attribute => attribute.name === 'type' && attribute.value === 'checkbox') ? CHECKBOX_COST : CONTROL_COST;
}

const INLINE_TAGS = new Set([
    'span', 'br', 'strong', 'em', 'b', 'i', 'u', 's', 'del', 'ins', 'mark', 'small', 'sup', 'sub', 'abbr', 'code', 'kbd',
    'samp', 'a', 'img', 'input',
]);

/** `colspan` and `rowspan` as the browser reads them. */
function span(cell: Element, name: string, max: number): number {
    const value = Number.parseInt(cell.attrs.find(attribute => attribute.name === name)?.value ?? '', 10);
    return value >= 0 ? Math.min(value, max) : 1;
}

/** A few cells can span millions of places in the table's grid, and the browser fills in each of them. */
function tableCost(table: Element): number {
    let columns = 0;
    let rowCount = 0;
    let spanned = 0;
    for (const section of table.childNodes) {
        if (!adapter.isElementNode(section)) continue;
        const rows = section.childNodes.filter(adapter.isElementNode).filter(row => row.tagName === 'tr');
        /** Columns taken by cells from above that end before the given row. */
        const ending = new Float64Array(rows.length + 1);
        let taken = 0;
        rows.forEach((row, index) => {
            taken -= ending[index];
            let own = 0;
            let staying = 0;
            for (const cell of row.childNodes) {
                if (!adapter.isElementNode(cell)) continue;
                const width = span(cell, 'colspan', 1000) || 1;
                const left = rows.length - index;
                const height = Math.min(span(cell, 'rowspan', 65534) || left, left);
                own += width;
                if (height > 1) {
                    spanned += width * height;
                    staying += width;
                    ending[index + height] += width;
                }
            }
            columns = Math.max(columns, own + taken);
            taken += staying;
        });
        rowCount += rows.length;
    }
    return 1e-3 * columns ** 2 + 0.08 * rowCount * columns + 2e-3 * spanned * columns;
}

/** Whether the window can sanitize and show the tree quickly. */
export function isPreviewable(root: ParentNode): boolean {
    let cost = 0;
    let chars = 0;
    const text = new TextCost();
    const pending = [{ node: root, next: 0, inline: false, cell: false }];
    while (pending.length > 0) {
        const parent = pending[pending.length - 1];
        if (parent.next === parent.node.childNodes.length) {
            pending.pop();
            if (!parent.inline) text.endParagraph();
            continue;
        }
        const node = parent.node.childNodes[parent.next++];
        if (adapter.isTextNode(node)) {
            chars += node.value.length;
            text.add(node.value, pending.length > NARROW_DEPTH ? NESTED : parent.cell ? IN_CELL : WIDE);
        } else if (adapter.isElementNode(node)) {
            const depth = pending.length;
            if (depth > MAX_DEPTH || node.attrs.length > MAX_ATTRIBUTES) return false;
            for (const attribute of node.attrs) chars += attribute.name.length + attribute.value.length;
            cost += elementCost(node) + ATTRIBUTE_COST * node.attrs.length + DEPTH_COST * depth;
            if (node.tagName === 'table') cost += tableCost(node);
            const inline = INLINE_TAGS.has(node.tagName);
            if (!inline) text.endParagraph();
            pending.push({ node, next: 0, inline, cell: parent.cell || node.tagName === 'td' || node.tagName === 'th' });
        }
        if (chars > MAX_CHARS || cost + text.total > MAX_COST) return false;
    }
    return cost + text.total <= MAX_COST;
}
