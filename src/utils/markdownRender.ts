/**
 * Markdown to (unsanitized) HTML for the preview. Runs in the background
 * worker, where it can be stopped. Sanitizing and displaying the result need
 * the page's DOM and can't be stopped, so HTML that would be slow there is
 * refused here (see previewHtml.ts).
 */
import { marked } from 'marked';
import { toPreviewHtml } from './previewHtml';
import { PreviewTooComplex } from './previewLimits';

export const MAX_PREVIEW_INPUT_CHARS = 2_000_000;

export function renderMarkdown(text: string): string {
    if (text.length > MAX_PREVIEW_INPUT_CHARS) throw new PreviewTooComplex();
    return toPreviewHtml(marked.parse(text, { async: false }));
}
