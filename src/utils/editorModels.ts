import type { editor } from 'monaco-editor';
import monaco from '../monaco-config';
import { modelUriForTab } from './editorModelIdentity';
export { modelUriForTab } from './editorModelIdentity';

export function getModelForTab(tabId: string) {
    return monaco.editor.getModel(monaco.Uri.parse(modelUriForTab(tabId)));
}

/** Equal apart from line endings: Monaco keeps one style per document. */
function sameText(a: string, b: string): boolean {
    return a === b || a.replace(/\r\n?/g, '\n') === b.replace(/\r\n?/g, '\n');
}

/**
 * Brings a tab's kept model up to date with the tab before it is used again.
 *
 * While a tab shows its Markdown preview no editor holds its model, so Reload
 * and Revert change only the tab's text. The model would then show the old
 * text, and the next edit would put it back over the newer file.
 *
 * A model that another editor holds is left alone: that editor keeps it
 * current, and its text can be newer than `content`.
 */
export function syncKeptModel(model: editor.ITextModel, content: string, view?: editor.ICodeEditor): void {
    if (model.isDisposed()) return;
    if (monaco.editor.getEditors().some(other => other !== view && other.getModel() === model)) return;
    if (sameText(model.getValue(), content)) return;
    model.pushStackElement();
    model.pushEditOperations([], [{ range: model.getFullModelRange(), text: content }], () => null);
    model.pushStackElement();
}

const MAX_DISPOSE_ATTEMPTS = 20;

/**
 * Disposes a closed tab's model once no editor is showing it any more.
 * The tab is removed from state first; disposal waits until React has
 * switched every editor to another model, because disposing a model an
 * editor still holds makes that editor's next sync read a null model and
 * throw.
 */
export function disposeModelForTab(tabId: string, attempt = 0): void {
    setTimeout(() => {
        const model = getModelForTab(tabId);
        if (!model || model.isDisposed()) return;
        const attached = monaco.editor.getEditors().some(editor => editor.getModel() === model);
        if (attached && attempt < MAX_DISPOSE_ATTEMPTS) {
            disposeModelForTab(tabId, attempt + 1);
            return;
        }
        if (!attached) model.dispose();
    }, attempt === 0 ? 0 : 50);
}
