import { useRef, useEffect, useCallback, useState } from 'react';
import Editor, { Monaco } from '@monaco-editor/react';
import { editor } from 'monaco-editor';
import { copySelection, cutSelection, pasteFromClipboard } from '../utils/editorCommands';
import { isMac } from '../utils/shortcuts';
import { initialModelText } from '../utils/initialModelText';
import { syncKeptModel } from '../utils/editorModels';
import '../monaco-config'; // Configure Monaco workers

interface EditorPanelProps {
    modelPath: string;
    content: string;
    language: string;
    editorTheme: string;
    fontSize: number;
    fontFamily: string;
    wordWrap: boolean;
    showMinimap: boolean;
    isReadOnly: boolean;
    enableColumnSelection: boolean;
    tabSize: number;
    insertSpaces: boolean;
    cursorLine: number;
    cursorColumn: number;
    scrollTop: number;
    scrollLeft: number;
    /** Custom keybinding string for Find (e.g. "Ctrl+F"). If omitted, uses Ctrl/Cmd+F. */
    findKeybinding?: string;
    /** Custom keybinding string for Find & Replace (e.g. "Ctrl+H"). If omitted, uses Ctrl+H (Cmd+Option+F on macOS). */
    replaceKeybinding?: string;
    /** JSON with comments (tsconfig.json, .vscode/*.json, *.jsonc): comments
     *  and trailing commas are not errors. */
    allowJsonComments?: boolean;
    /** The pane whose document decides how JSON is validated (Monaco's JSON
     *  settings are global). False for the inactive split pane. */
    isActivePane?: boolean;
    /** A new value moves the cursor to cursorLine/cursorColumn and scrolls it
     *  into view, after any scroll restore (including on first mount). */
    revealRequest?: number;
    onChange: (value: string) => void;
    onCursorChange: (line: number, column: number) => void;
    onScrollChange?: (scrollTop: number, scrollLeft: number) => void;
    onSelectionChange?: (selectionLength: number) => void;
    /** Called with the instance on mount, and with null on unmount so callers
     *  don't keep querying a disposed editor (e.g. while Markdown preview is up). */
    onEditorReady?: (editor: editor.IStandaloneCodeEditor | null) => void;
    onFocus?: () => void;
}

// Maps from the key string stored by KeybindingEditor (e.key / 'Space' / 'F1' etc.)
// to candidate Monaco KeyCode names. Multiple candidates handle naming differences
// across Monaco versions (e.g. 'Slash' in newer vs 'US_SLASH' in older builds).
const MONACO_KEY_MAP: Record<string, string[]> = {
    // Digits
    '0': ['Digit0'], '1': ['Digit1'], '2': ['Digit2'], '3': ['Digit3'],
    '4': ['Digit4'], '5': ['Digit5'], '6': ['Digit6'], '7': ['Digit7'],
    '8': ['Digit8'], '9': ['Digit9'],
    // Function keys
    'F1':  ['F1'],  'F2':  ['F2'],  'F3':  ['F3'],  'F4':  ['F4'],
    'F5':  ['F5'],  'F6':  ['F6'],  'F7':  ['F7'],  'F8':  ['F8'],
    'F9':  ['F9'],  'F10': ['F10'], 'F11': ['F11'], 'F12': ['F12'],
    // Whitespace / navigation
    'SPACE':     ['Space'],
    'TAB':       ['Tab'],
    'ENTER':     ['Enter'],
    'ESCAPE':    ['Escape'],
    'BACKSPACE': ['Backspace'],
    'DELETE':    ['Delete'],
    // Symbols (stored uppercase by KeybindingEditor for length-1 chars)
    '/':  ['Slash',       'US_SLASH'],
    ',':  ['Comma',       'US_COMMA'],
    '.':  ['Period',      'US_PERIOD'],
    '=':  ['Equal',       'US_EQUAL'],
    '-':  ['Minus',       'US_MINUS'],
    ';':  ['Semicolon',   'US_SEMICOLON'],
    "'":  ['Quote',       'US_QUOTE'],
    '`':  ['Backquote',   'US_BACKTICK'],
    '[':  ['BracketLeft', 'US_OPEN_SQUARE_BRACKET'],
    ']':  ['BracketRight','US_CLOSE_SQUARE_BRACKET'],
    '\\': ['Backslash',   'US_BACKSLASH'],
};

/**
 * Parse a binding string like "Ctrl+Shift+G" or "Ctrl+1" into a Monaco keybinding
 * number. Returns null if the key portion cannot be mapped (caller should fall back
 * to the default keybinding).
 */
function parseMonacoKey(binding: string, monaco: Monaco): number | null {
    const kc = monaco.KeyCode as unknown as Record<string, number>;
    const parts = binding.split('+');
    let result = 0;
    let hasKey = false;

    for (const part of parts) {
        switch (part.toLowerCase()) {
            case 'ctrl':
            case 'cmd':
                result |= monaco.KeyMod.CtrlCmd;
                break;
            case 'shift':
                result |= monaco.KeyMod.Shift;
                break;
            case 'alt':
            case 'option':
                result |= monaco.KeyMod.Alt;
                break;
            default: {
                const upper = part.toUpperCase();
                // Letters A-Z → KeyCode.KeyA … KeyCode.KeyZ
                if (upper.length === 1 && upper >= 'A' && upper <= 'Z') {
                    const code = kc[`Key${upper}`];
                    if (code !== undefined) { result |= code; hasKey = true; }
                    break;
                }
                // Everything else: look up in the table (try each candidate name)
                const candidates = MONACO_KEY_MAP[part] ?? MONACO_KEY_MAP[upper];
                if (candidates) {
                    for (const name of candidates) {
                        const code = kc[name];
                        if (code !== undefined) { result |= code; hasKey = true; break; }
                    }
                }
                break;
            }
        }
    }
    return hasKey ? result : null;
}

/** The last reveal request applied to each document (see the effect). */
const appliedReveals = new Map<string, number>();

/**
 * JSON validation settings are global in Monaco, so the focused editor sets
 * them for its document: JSON with comments tolerates comments and trailing
 * commas, plain JSON reports them.
 */
function applyJsonDiagnostics(monaco: Monaco, allowComments: boolean): void {
    monaco.languages.json.jsonDefaults.setDiagnosticsOptions({
        validate: true,
        allowComments,
        comments: allowComments ? 'ignore' : 'error',
        trailingCommas: allowComments ? 'ignore' : 'error',
        schemas: [],
        // Never fetch a document's "$schema" URL: an untrusted file must not
        // be able to make the editor send network requests.
        enableSchemaRequest: false,
    });
}

export function EditorPanel({
    modelPath,
    content,
    language,
    editorTheme,
    fontSize,
    fontFamily,
    wordWrap,
    showMinimap,
    isReadOnly,
    enableColumnSelection,
    tabSize,
    insertSpaces,
    cursorLine,
    cursorColumn,
    scrollTop,
    scrollLeft,
    findKeybinding,
    replaceKeybinding,
    allowJsonComments,
    isActivePane = true,
    revealRequest,
    onChange,
    onCursorChange,
    onScrollChange,
    onSelectionChange,
    onEditorReady,
    onFocus,
}: EditorPanelProps) {
    const editorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
    const monacoRef = useRef<Monaco | null>(null);
    // Tracks the Monaco keybinding values that are currently registered, so that
    // when the user changes a binding we can no-op the old key before registering
    // the new one (Monaco addCommand uses last-registered-wins for the same key).
    const activeFindKeyRef = useRef<number | null>(null);
    const activeReplaceKeyRef = useRef<number | null>(null);
    const [isEditorReady, setIsEditorReady] = useState(false);
    const onCursorChangeRef = useRef(onCursorChange);
    const onScrollChangeRef = useRef(onScrollChange);
    const onSelectionChangeRef = useRef(onSelectionChange);
    const onEditorReadyRef = useRef(onEditorReady);
    const onFocusRef = useRef(onFocus);
    onCursorChangeRef.current = onCursorChange;
    onScrollChangeRef.current = onScrollChange;
    onSelectionChangeRef.current = onSelectionChange;
    onEditorReadyRef.current = onEditorReady;
    onFocusRef.current = onFocus;
    const contentRef = useRef(content);
    contentRef.current = content;
    const modelPathRef = useRef(modelPath);
    modelPathRef.current = modelPath;
    const catchingUpRef = useRef(false);
    const allowJsonCommentsRef = useRef(allowJsonComments ?? false);
    allowJsonCommentsRef.current = allowJsonComments ?? false;

    // True while the user is holding the mouse button inside the editor.
    // The cursor-sync useEffect checks this flag and skips setPosition() while a drag is
    // in progress.  Without this guard the state/prop round-trip lags behind Monaco's actual
    // cursor during a drag-select, and the stale prop triggers setPosition() mid-stroke —
    // collapsing the selection and making it impossible to select more than a line or two.
    const isDraggingRef = useRef(false);

    // The last cursor position the editor itself emitted via onDidChangeCursorPosition.
    // Because cursorLine/cursorColumn are fed straight back from that callback, every
    // keystroke round-trips through props into the cursor-sync effect below. Comparing
    // incoming props against this ref lets us ignore those echoes and only re-position
    // Monaco for genuinely external changes (Go To Line, session restore).
    const lastEmittedPosRef = useRef<{ line: number; column: number } | null>(null);

    // Wire up drag-detection listeners once the editor DOM node is available.
    // isDraggingRef feeds the cursor-sync guard further below, unrelated to
    // column selection.
    useEffect(() => {
        if (!isEditorReady || !editorRef.current) return;
        const domNode = editorRef.current.getDomNode();
        if (!domNode) return;
        const onMouseDown = () => { isDraggingRef.current = true; };
        const onMouseUp   = () => { isDraggingRef.current = false; };
        domNode.addEventListener('mousedown', onMouseDown);
        window.addEventListener('mouseup', onMouseUp);   // global — catches release anywhere
        return () => {
            domNode.removeEventListener('mousedown', onMouseDown);
            window.removeEventListener('mouseup', onMouseUp);
        };
    }, [isEditorReady]);

    // Monaco's own mouse handling makes Alt+Shift+Drag a rectangular block
    // selection unconditionally — that decision is hardcoded off each raw
    // pointer event's modifier keys (see its internal viewController's
    // dispatchMouse, re-read on every pointerdown AND every subsequent
    // pointermove of the drag) and never consults the `columnSelection`
    // editor option, so there is no built-in option that gates this gesture.
    // To make the "Column Selection" setting actually control it, capture
    // pointerdown/pointermove/pointerup in the capture phase — before
    // Monaco's own listener (bound in the bubble phase on an inner view
    // node) ever sees them — and, only when the setting is off and only for
    // the duration of a drag that started as Alt+Shift, shadow altKey/
    // shiftKey to false on the same live event (rather than canceling and
    // replaying a synthetic one) so Monaco's pointer-capture handling keeps
    // working undisturbed and resolves the gesture as an ordinary drag-select.
    useEffect(() => {
        if (!isEditorReady || !editorRef.current || enableColumnSelection) return;
        const domNode = editorRef.current.getDomNode();
        if (!domNode) return;

        // The pointerId currently being suppressed, or null when no
        // Alt+Shift-drag is in progress.
        let suppressedPointerId: number | null = null;

        const suppressModifiers = (e: PointerEvent) => {
            Object.defineProperty(e, 'altKey', { get: () => false, configurable: true });
            Object.defineProperty(e, 'shiftKey', { get: () => false, configurable: true });
        };

        const onPointerDownCapture = (e: PointerEvent) => {
            if (e.button !== 0 || !e.altKey || !e.shiftKey) return;
            suppressedPointerId = e.pointerId;
            suppressModifiers(e);
        };
        const onPointerMoveCapture = (e: PointerEvent) => {
            if (e.pointerId !== suppressedPointerId) return;
            suppressModifiers(e);
        };
        const onPointerUpCapture = (e: PointerEvent) => {
            if (e.pointerId !== suppressedPointerId) return;
            suppressedPointerId = null;
            suppressModifiers(e);
        };

        domNode.addEventListener('pointerdown', onPointerDownCapture, true);
        domNode.addEventListener('pointermove', onPointerMoveCapture, true);
        domNode.addEventListener('pointerup', onPointerUpCapture, true);
        return () => {
            domNode.removeEventListener('pointerdown', onPointerDownCapture, true);
            domNode.removeEventListener('pointermove', onPointerMoveCapture, true);
            domNode.removeEventListener('pointerup', onPointerUpCapture, true);
        };
    }, [isEditorReady, enableColumnSelection]);

    useEffect(() => {
        if (!isEditorReady || !editorRef.current || !monacoRef.current) return;
        const editor = editorRef.current;
        const monaco = monacoRef.current;

        const defaultFindKey = monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyF;
        // macOS: Cmd+H hides the app, so Replace is Cmd+Option+F (Monaco's own default there).
        const defaultReplaceKey = isMac
            ? monaco.KeyMod.CtrlCmd | monaco.KeyMod.Alt | monaco.KeyCode.KeyF
            : monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyH;

        const newFindKey = findKeybinding
            ? (parseMonacoKey(findKeybinding, monaco) ?? defaultFindKey)
            : defaultFindKey;
        const newReplaceKey = replaceKeybinding
            ? (parseMonacoKey(replaceKeybinding, monaco) ?? defaultReplaceKey)
            : defaultReplaceKey;

        // If the find key changed, no-op the old one so it no longer opens Monaco's
        // built-in find widget or fires the previous custom handler.
        if (activeFindKeyRef.current !== null && activeFindKeyRef.current !== newFindKey) {
            editor.addCommand(activeFindKeyRef.current, () => { /* no-op: key was rebound */ });
        }
        editor.addCommand(newFindKey, () => {
            window.dispatchEvent(new CustomEvent('zitext-find'));
        });
        activeFindKeyRef.current = newFindKey;

        if (activeReplaceKeyRef.current !== null && activeReplaceKeyRef.current !== newReplaceKey) {
            editor.addCommand(activeReplaceKeyRef.current, () => { /* no-op: key was rebound */ });
        }
        editor.addCommand(newReplaceKey, () => {
            window.dispatchEvent(new CustomEvent('zitext-replace'));
        });
        activeReplaceKeyRef.current = newReplaceKey;

        // Suppress Monaco's built-in "Go to Line" widget (editor.action.gotoLine,
        // bound to Ctrl/Cmd+G). The app's global keydown handler already opens our
        // custom GoToLineModal on this chord; without this no-op override both the
        // native widget and the modal appear at once.
        editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyG, () => { /* no-op */ });
    }, [isEditorReady, findKeybinding, replaceKeybinding]);

    useEffect(() => {
        if (!editorRef.current) return;
        // Never call setPosition() while the mouse is held in the editor.
        // The state/prop round-trip lags behind Monaco's actual position during a
        // drag-select, so a stale prop would collapse the in-progress selection.
        if (isDraggingRef.current) return;
        // Skip echoes of the editor's own cursor movements. Typing fires
        // onDidChangeCursorPosition, which flows back here as new props one render
        // later; re-applying that value with setPosition() is what yanked the caret
        // away from where the user was typing. The props only differ from the last
        // emitted position for genuinely external changes (Go To Line, restore).
        const last = lastEmittedPosRef.current;
        if (last && last.line === cursorLine && last.column === cursorColumn) return;
        const pos = editorRef.current.getPosition();
        if (pos && pos.lineNumber === cursorLine && pos.column === cursorColumn) return;
        editorRef.current.setPosition({ lineNumber: cursorLine, column: cursorColumn });
        // Immediate, not the default Smooth: an animated reveal fires intermediate
        // onDidScrollChange events that round-trip through the scrollTop/scrollLeft
        // sync effect below, which calls setScrollPosition() mid-animation and snaps
        // the viewport back before it finishes centering (see FindReplaceBar's
        // revealRangeInCenter for the same race).
        editorRef.current.revealLineInCenterIfOutsideViewport(cursorLine, editor.ScrollType.Immediate);
    }, [cursorLine, cursorColumn]);

    // Switching to another tab reuses that tab's kept model as well. The
    // wrapper then writes to it only if `value` differs from the previous
    // tab's text, so two tabs with the same text would leave it out of date.
    // Catching up is not an edit: it must not mark the tab as changed.
    // Declared before the scroll restore and the reveal, which come last.
    useEffect(() => {
        const ed = editorRef.current;
        const model = ed?.getModel();
        if (!ed || !model) return;
        const version = model.getVersionId();
        catchingUpRef.current = true;
        try {
            syncKeptModel(model, contentRef.current, ed);
        } finally {
            catchingUpRef.current = false;
        }
        if (model.getVersionId() !== version) ed.setPosition({ lineNumber: cursorLine, column: cursorColumn });
        // Only when another document is shown.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [modelPath]);

    useEffect(() => {
        if (!editorRef.current) return;
        editorRef.current.setScrollPosition({ scrollTop, scrollLeft });
    }, [modelPath, scrollTop, scrollLeft]);

    // Declared after the scroll restore so it wins when both run in one commit
    // (opening a search result used to scroll back to the top). Waits for the
    // editor to mount, so a just-opened document is revealed too.
    // Each request is applied once per document, not once per editor view:
    // the view remounts on preview and split toggles, and replaying an old
    // request there jumped away from where the user had scrolled.
    useEffect(() => {
        const ed = editorRef.current;
        if (!isEditorReady || !ed || revealRequest === undefined) return;
        if (revealRequest <= (appliedReveals.get(modelPath) ?? 0)) return;
        appliedReveals.set(modelPath, revealRequest);
        ed.setPosition({ lineNumber: cursorLine, column: cursorColumn });
        ed.revealPositionInCenter({ lineNumber: cursorLine, column: cursorColumn }, editor.ScrollType.Immediate);
        ed.focus();
    }, [isEditorReady, revealRequest, cursorLine, cursorColumn, modelPath]);

    // Monaco is disposed when this unmounts (toggling Markdown preview does
    // exactly that). Publish null so consumers stop treating the dead instance
    // as a live editor — Find checks this to decide whether to search the
    // editor model or the rendered preview.
    useEffect(() => () => {
        editorRef.current = null;
        onEditorReadyRef.current?.(null);
    }, []);

    // The active pane re-applies when it gets another document (tab switch,
    // rename) or becomes active, without needing keyboard focus.
    useEffect(() => {
        const monaco = monacoRef.current;
        if (monaco && isEditorReady && isActivePane) applyJsonDiagnostics(monaco, allowJsonComments ?? false);
    }, [allowJsonComments, isActivePane, isEditorReady, modelPath]);

    const handleEditorWillMount = (monaco: Monaco) => {
        monacoRef.current = monaco;
        if (isActivePane) applyJsonDiagnostics(monaco, allowJsonComments ?? false);
        monaco.languages.typescript.javascriptDefaults.setEagerModelSync(true);
        monaco.languages.typescript.typescriptDefaults.setEagerModelSync(true);
        // Both panes of a split view can come back from the preview together.
        // Once their editors exist, each finds the shared model held by the
        // other and leaves it alone, so a kept model catches up before that.
        // (The wrapper keeps the first render's copy of this function, so the
        // path and text come from refs.)
        const kept = monaco.editor.getModel(monaco.Uri.parse(modelPathRef.current));
        if (kept) syncKeptModel(kept, contentRef.current);
    };

    const handleEditorDidMount = useCallback((editor: editor.IStandaloneCodeEditor, monaco: Monaco) => {
        editorRef.current = editor;
        // Keybinding overrides (Find / Replace) are registered in the useEffect above,
        // which fires once isEditorReady becomes true.
        setIsEditorReady(true);

        // The wrapper reuses a kept model as it is and updates it only when
        // `value` changes later. This runs before the wrapper listens for
        // changes, so catching up is not reported as an edit.
        const model = editor.getModel();
        if (model) syncKeptModel(model, contentRef.current, editor);

        editor.setPosition({ lineNumber: cursorLine, column: cursorColumn });
        editor.setScrollPosition({ scrollTop, scrollLeft });

        editor.onDidChangeCursorPosition((e) => {
            // Remember what we emit so the cursor-sync effect can tell this echo
            // apart from an external position change (see lastEmittedPosRef).
            lastEmittedPosRef.current = { line: e.position.lineNumber, column: e.position.column };
            onCursorChangeRef.current(e.position.lineNumber, e.position.column);
        });

        editor.onDidScrollChange((event) => {
            if (event.scrollTopChanged || event.scrollLeftChanged) {
                onScrollChangeRef.current?.(event.scrollTop, event.scrollLeft);
            }
        });

        // Track selection length
        if (onSelectionChangeRef.current) {
            editor.onDidChangeCursorSelection(() => {
                const selection = editor.getSelection();
                if (selection && !selection.isEmpty()) {
                    const model = editor.getModel();
                    if (model) {
                        const text = model.getValueInRange(selection);
                        onSelectionChangeRef.current?.(text.length);
                    }
                } else {
                    onSelectionChangeRef.current?.(0);
                }
            });
        }

        // Track focus; the focused document decides how JSON is validated.
        editor.onDidFocusEditorText(() => {
            applyJsonDiagnostics(monaco, allowJsonCommentsRef.current);
            onFocusRef.current?.();
        });

        onEditorReadyRef.current?.(editor);

        // Route clipboard actions through the Tauri clipboard plugin. Monaco's built-in
        // context-menu Copy/Cut/Paste rely on document.execCommand, which the Windows
        // WebView2 blocks (notably paste) — so right-click Copy/Paste silently did nothing.
        // These overrides make them work consistently cross-platform.
        // The implementations live in utils/editorCommands so the Edit menu drives the
        // exact same code paths.
        editor.addAction({
            id: 'zitext.clipboardCopy',
            label: 'Copy',
            contextMenuGroupId: '9_cutcopypaste',
            contextMenuOrder: 1,
            precondition: 'editorTextFocus',
            keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyC],
            run: (ed) => copySelection(ed),
        });
        editor.addAction({
            id: 'zitext.clipboardCut',
            label: 'Cut',
            contextMenuGroupId: '9_cutcopypaste',
            contextMenuOrder: 2,
            precondition: 'editorTextFocus && !editorReadonly',
            keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyX],
            run: (ed) => cutSelection(ed),
        });
        editor.addAction({
            id: 'zitext.clipboardPaste',
            label: 'Paste',
            contextMenuGroupId: '9_cutcopypaste',
            contextMenuOrder: 3,
            precondition: 'editorTextFocus && !editorReadonly',
            keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyV],
            run: (ed) => pasteFromClipboard(ed),
        });

        // The built-in Copy/Cut/Paste that these actions replace are removed from the
        // editor context menu in monaco-config.ts, so only these WebView2-safe ones show.

        editor.focus();
    }, [cursorLine, cursorColumn, scrollTop, scrollLeft]);

    function handleEditorChange(value: string | undefined) {
        if (value !== undefined && !catchingUpRef.current) {
            onChange(value);
        }
    }

    // The wrapper creates models from value on mount and defaultValue on
    // path changes. Later updates use setValue only for read-only editors.
    const initialText = initialModelText(content);
    return (
        <div className="editor-panel">
            <Editor
                height="100%"
                path={modelPath}
                // Models belong to tabs, not to this view. Without this the
                // wrapper disposes its model whenever the panel unmounts
                // (preview toggle, split/single switch), destroying undo history
                // and, when both split panes show one tab, the model the other
                // pane is still using (which then crashed the app). Models are
                // disposed only when their tab closes (disposeModelForTab).
                keepCurrentModel
                language={language}
                defaultValue={initialText}
                value={!isEditorReady || isReadOnly ? initialText : content}
                theme={editorTheme}
                beforeMount={handleEditorWillMount}
                onChange={handleEditorChange}
                onMount={handleEditorDidMount}
                options={{
                    fontSize,
                    fontFamily,
                    wordWrap: wordWrap ? 'on' : 'off',
                    // A link's hover is trusted markdown built from the text, so crafted
                    // text could put a clickable command in it.
                    links: false,
                    readOnly: isReadOnly,
                    lineNumbers: 'on',
                    minimap: { enabled: showMinimap },
                    scrollBeyondLastLine: false,
                    automaticLayout: true,
                    renderLineHighlight: 'all',
                    // Don't box the word under the cursor or auto-highlight text
                    // matching the current selection — users found the word-box
                    // distracting while typing.
                    occurrencesHighlight: 'off',
                    selectionHighlight: false,
                    cursorBlinking: 'smooth',
                    smoothScrolling: true,
                    contextmenu: true,
                    selectOnLineNumbers: true,
                    roundedSelection: false,
                    fixedOverflowWidgets: true,
                    padding: { top: 10, bottom: 10 },
                    columnSelection: false,
                    tabSize,
                    insertSpaces,
                    detectIndentation: false,
                    bracketPairColorization: { enabled: true },
                    folding: true,
                    foldingStrategy: 'auto',
                    foldingHighlight: true,
                    foldingImportsByDefault: false,
                    showFoldingControls: 'always',
                    unfoldOnClickAfterEndOfLine: true,
                }}
            />
        </div>
    );
}
