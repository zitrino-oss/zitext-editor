/**
 * The file decoder has already removed the encoding mark. Monaco consumes
 * one leading U+FEFF on createModel and setValue, so protect a literal one
 * in the document. Ordinary edits insert their text verbatim.
 */
export function initialModelText(content: string): string {
    return content.startsWith('\uFEFF') ? '\uFEFF' + content : content;
}
