/** Shown instead of a preview. In a file of its own so the page doesn't load the Markdown parser for it. */
export const PREVIEW_TOO_COMPLEX = 'This document is too large or too deeply nested to preview.';

export class PreviewTooComplex extends Error {
    constructor() {
        super(PREVIEW_TOO_COMPLEX);
        this.name = 'PreviewTooComplex';
    }
}
