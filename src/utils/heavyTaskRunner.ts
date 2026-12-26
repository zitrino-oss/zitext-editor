/**
 * Work that can take long on a large or unusual document. The
 * same functions run in a background worker (workers/heavyTasks.worker.ts)
 * or, where workers are unavailable (tests), directly.
 */
import { formatJson, minifyJson, sortJsonKeys } from './jsonTools';
import { formatYaml } from './xmlYamlTools';
import { computeDiff, type DiffOptions } from './textDiff';
import { renderMarkdown } from './markdownRender';

export type HeavyTask =
    | { kind: 'formatJson'; text: string; indent: number }
    | { kind: 'minifyJson'; text: string }
    | { kind: 'sortJsonKeys'; text: string; indent: number }
    | { kind: 'formatYaml'; text: string; indent: number }
    /** Markdown preview HTML, not yet sanitized. */
    | { kind: 'markdown'; text: string }
    /** Finds every match of a regular expression once, to see that it finishes.
     *  `byLine` runs it on each line by itself. */
    | { kind: 'regexRun'; pattern: string; flags: string; text: string; byLine?: boolean }
    /** Compares two documents' lines; the result is the DiffResult as JSON. */
    | { kind: 'diff'; left: string[]; right: string[]; options: DiffOptions };

export function runHeavyTask(task: HeavyTask): string {
    switch (task.kind) {
        case 'formatJson': return formatJson(task.text, task.indent);
        case 'minifyJson': return minifyJson(task.text);
        case 'sortJsonKeys': return sortJsonKeys(task.text, task.indent);
        case 'formatYaml': return formatYaml(task.text, task.indent);
        case 'markdown': return renderMarkdown(task.text);
        case 'regexRun': {
            const regex = new RegExp(task.pattern, task.flags.includes('g') ? task.flags : `${task.flags}g`);
            let count = 0;
            // Every match, however many there are: the slow part of a document
            // can come after any number of quick ones. The caller's time limit
            // bounds the run.
            for (const text of task.byLine ? task.text.split('\n') : [task.text]) {
                regex.lastIndex = 0;
                for (let match = regex.exec(text); match; match = regex.exec(text)) {
                    count++;
                    if (match[0] === '') regex.lastIndex++; // empty match: move on
                }
            }
            return String(count);
        }
        case 'diff': return JSON.stringify(computeDiff(task.left, task.right, task.options));
    }
}
