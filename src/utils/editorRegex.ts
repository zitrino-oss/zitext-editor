/** Times a regular expression the way the editor will run it. */
import type { editor } from 'monaco-editor';
import { checkRegexSpeed, type RegexCheckOptions } from './heavyTasks';

/**
 * Whether the pattern can match a line break, by Monaco's own rule: it holds a
 * line feed, or one of the escapes \n, \r and \W. Such a pattern runs over the
 * whole text; every other one runs on each line by itself.
 */
export function isMultilinePattern(source: string): boolean {
    return /^(?:[^\\\n]|\\[^nrW])*(?:\n|\\[nrW])/.test(source);
}

/**
 * 'slow' when the pattern does not get through all of the model's text within
 * the time limit. The answer holds for the model's current version only: an
 * edit can turn a fast pattern into one that never ends.
 */
export function checkEditorRegex(
    model: editor.ITextModel, pattern: string, matchCase: boolean, options: Omit<RegexCheckOptions, 'byLine'> = {},
): Promise<'ok' | 'slow'> {
    const multiline = isMultilinePattern(pattern);
    // Monaco's flags. "u" changes what a pattern means (\p{L}).
    const flags = `g${matchCase ? '' : 'i'}${multiline ? 'm' : ''}u`;
    // Monaco searches without the "\r" of a CRLF document.
    const text = model.getValue(1 /* EndOfLinePreference.LF */);
    return checkRegexSpeed(pattern, flags, text, { ...options, byLine: !multiline });
}
