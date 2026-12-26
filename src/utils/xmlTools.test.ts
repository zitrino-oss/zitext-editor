// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { formatXml, validateXml } from './xmlYamlTools';

describe('XML formatter', () => {
    it('preserves an XML declaration exactly', () => {
        const source = '<?xml version="1.0" encoding="UTF-8"?>\n<root><child>value</child></root>';
        expect(formatXml(source)).toMatch(/^<\?xml version="1\.0" encoding="UTF-8"\?>\n/);
    });

    it('does not change mixed-content whitespace', () => {
        const source = '<p>Hello <strong>world</strong> and <em>friends</em>.</p>';
        expect(formatXml(source)).toBe(source);
    });

    it('preserves CDATA, comments, processing instructions, and quoted greater-than signs', () => {
        const source = '<?xml-stylesheet type="text/xsl" href="style.xsl"?>\n' +
            '<root test="a > b"><!-- note --><value><![CDATA[a < b && c > d]]></value></root>';
        const formatted = formatXml(source);
        expect(formatted).toContain('<?xml-stylesheet type="text/xsl" href="style.xsl"?>');
        // XMLSerializer may use the equivalent escaped representation.
        expect(formatted).toContain('test="a &gt; b"');
        expect(formatted).toContain('<!-- note -->');
        expect(formatted).toContain('<![CDATA[a < b && c > d]]>');
        expect(validateXml(formatted).valid).toBe(true);
    });

    it('preserves namespaces, doctypes, and semantic structure', () => {
        const source = '<!DOCTYPE root SYSTEM "root.dtd"><root xmlns:x="urn:test"><x:item id="1"/></root>';
        const formatted = formatXml(source);
        expect(formatted).toContain('<!DOCTYPE root SYSTEM "root.dtd">');
        expect(formatted).toContain('xmlns:x="urn:test"');
        expect(validateXml(formatted).valid).toBe(true);
    });

    it('honors inherited xml:space preserve whitespace', () => {
        const source = '<root xml:space="preserve">  <first/>\n    <second/>  </root>';
        expect(formatXml(source)).toBe(source);
    });

    it('refuses internal DTD subsets instead of silently dropping them', () => {
        const source = '<!DOCTYPE root [<!ENTITY author "Donald Duck">]><root>&author;</root>';
        expect(() => formatXml(source)).toThrow(/internal DTD subset.*left unchanged/i);
    });

    it('rejects malformed input without producing partial output', () => {
        expect(() => formatXml('<root><child></root>')).toThrow(/Failed to format XML/);
        expect(validateXml('<root><child></root>').valid).toBe(false);
    });
});

describe('formatXml keeps the document as written', () => {
    it('keeps entity and character references', () => {
        const formatted = formatXml('<root><a>Tom &amp; Jerry &#169; &#xA9; &quot;q&quot; &apos;</a><b x="1 &amp; 2 &#10;"/></root>');
        expect(formatted).toContain('<a>Tom &amp; Jerry &#169; &#xA9; &quot;q&quot; &apos;</a>');
        expect(formatted).toContain('x="1 &amp; 2 &#10;"');
    });

    it('puts comments before the root element on their own line', () => {
        expect(formatXml('<?xml version="1.0"?><!-- header --><root><a/></root>'))
            .toBe('<?xml version="1.0"?>\n<!-- header -->\n<root>\n  <a/>\n</root>');
    });
});

describe('formatXml finds the real DOCTYPE', () => {
    const dtd = '<!DOCTYPE r [<!ENTITY co "Acme"><!ELEMENT r ANY>]><r><a/></r>';

    it.each([
        ['a comment', '<!-- <!DOCTYPE x> -->'],
        ['a processing instruction', '<?note <!DOCTYPE x> ?>'],
        ['a declaration and comments', '\uFEFF<?xml version="1.0"?>\n<!-- a -->\n<!-- <!DOCTYPE x> -->\n'],
    ])('keeps the internal subset after %s that mentions one', (_name, before) => {
        expect(() => formatXml(before + dtd)).toThrow(/internal DTD subset.*left unchanged/i);
    });

    it('ignores "<!DOCTYPE" that is only text', () => {
        const source = '<!-- <!DOCTYPE x [ --><!DOCTYPE r SYSTEM "r.dtd"><r><![CDATA[<!DOCTYPE y [ ]>]]></r>';
        expect(formatXml(source)).toContain('<!DOCTYPE r SYSTEM "r.dtd">');
        expect(formatXml('<r><![CDATA[<!DOCTYPE y []>]]></r>')).toContain('<![CDATA[<!DOCTYPE y []>]]>');
    });
});

describe('formatXml keeps white space that is content', () => {
    it.each([
        ['a space', '<sep> </sep>'],
        ['tabs and line breaks', '<sep>\t\n </sep>'],
        ['a no-break space', '<sep>\u00A0</sep>'],
        ['an em space written as a reference', '<sep>&#8195;</sep>'],
        ['a space written as a reference', '<sep>&#32;</sep>'],
    ])('keeps %s as an element\'s only text', (_name, element) => {
        expect(formatXml(`<r><a>x</a>${element}</r>`)).toBe(`<r>\n  <a>x</a>\n  ${element}\n</r>`);
    });

    it('does not indent next to text that is not XML white space', () => {
        expect(formatXml('<r>\u00A0<a/></r>')).toBe('<r>\u00A0<a/></r>');
        expect(formatXml('<r><a/>\u2028<b/></r>')).toBe('<r><a/>\u2028<b/></r>');
    });

    it('still replaces white space between elements', () => {
        expect(formatXml('<r> <a> <b/>\n\n</a>\t<!-- c --> </r>'))
            .toBe('<r>\n  <a>\n    <b/>\n  </a>\n  <!-- c -->\n</r>');
    });

    it('gives the same result when it runs again', () => {
        const once = formatXml('<r><sep> </sep><a><b> </b></a><c>\n</c></r>');
        expect(formatXml(once)).toBe(once);
    });
});
