// @vitest-environment jsdom
/**
 * Tab overflow (issue #160): with more tabs than fit, the bar must offer a way
 * to reach every tab — scroll arrows, a list of all tabs, vertical-wheel
 * scrolling — and keep the active tab on screen.
 *
 * jsdom has no layout, so the strip's size and each tab's position are faked:
 * tabs are TAB_W wide and laid out left to right from the strip's left edge.
 */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TabBar } from './TabBar';
import type { Tab } from '../types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const TAB_W = 150;
const layout = { stripWidth: 600 };

function stripOf(el: Element): HTMLElement | null {
    return el.closest('.tab-strip');
}

function tabIndex(el: HTMLElement): number {
    return Array.from(el.parentElement?.querySelectorAll('.tab') ?? []).indexOf(el);
}

const saved: Record<string, PropertyDescriptor | undefined> = {};
beforeEach(() => {
    const proto = HTMLElement.prototype;
    for (const key of ['scrollWidth', 'clientWidth', 'getBoundingClientRect'] as const) {
        saved[key] = Object.getOwnPropertyDescriptor(proto, key) ?? Object.getOwnPropertyDescriptor(Element.prototype, key);
    }
    Object.defineProperty(proto, 'clientWidth', {
        configurable: true,
        get(this: HTMLElement) { return this.classList.contains('tab-strip') ? layout.stripWidth : 0; },
    });
    Object.defineProperty(proto, 'scrollWidth', {
        configurable: true,
        get(this: HTMLElement) {
            return this.classList.contains('tab-strip') ? this.querySelectorAll('.tab').length * TAB_W : 0;
        },
    });
    Object.defineProperty(proto, 'getBoundingClientRect', {
        configurable: true,
        value(this: HTMLElement) {
            if (this.classList.contains('tab-strip')) return new DOMRect(0, 0, layout.stripWidth, 36);
            if (this.classList.contains('tab') && stripOf(this)) {
                const strip = stripOf(this)!;
                return new DOMRect(tabIndex(this) * TAB_W - strip.scrollLeft, 0, TAB_W, 36);
            }
            return new DOMRect(0, 0, 0, 0);
        },
    });
});

let cleanup: (() => void) | undefined;
afterEach(() => {
    cleanup?.();
    cleanup = undefined;
    for (const [key, desc] of Object.entries(saved)) {
        if (desc) Object.defineProperty(HTMLElement.prototype, key, desc);
        else delete (HTMLElement.prototype as unknown as Record<string, unknown>)[key];
    }
    layout.stripWidth = 600;
});

function makeTab(n: number): Tab {
    return {
        id: `t${n}`, path: `C:/work/notes/file-${n}.txt`, content: '', revision: 0,
        cursorLine: 1, cursorColumn: 1, isDirty: false, language: 'plaintext',
        isReadOnly: false, encoding: 'UTF-8', diskVersion: null, eol: 'LF',
        scrollTop: 0, scrollLeft: 0, title: `file-${n}.txt`, isUntitled: false,
        externallyModified: false, externalChangeCount: 0,
    };
}

function renderBar(count: number, activeTabId = 't1', onTabClick = vi.fn()) {
    const host = document.createElement('div');
    host.className = 'app';
    document.body.appendChild(host);
    const root = createRoot(host);
    const tabs = Array.from({ length: count }, (_, i) => makeTab(i + 1));
    const draw = (active: string) => act(() => root.render(
        <TabBar
            tabs={tabs} activeTabId={active} onTabClick={onTabClick} onTabClose={() => {}}
            onNewTab={() => {}} onReorder={() => {}} onRename={() => {}} onPinToggle={() => {}}
            onToggleSplitView={() => {}} splitViewEnabled={false}
            onTogglePreview={() => {}} isPreview={false} canPreview={false}
        />,
    ));
    draw(activeTabId);
    cleanup = () => { act(() => root.unmount()); host.remove(); };
    const strip = host.querySelector<HTMLElement>('.tab-strip')!;
    // jsdom has no smooth scrolling; make the arrows set scrollLeft directly.
    (strip as unknown as { scrollTo?: unknown }).scrollTo = undefined;
    return { host, strip, rerender: draw, onTabClick };
}

const button = (host: HTMLElement, label: string) =>
    host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);

describe('tab bar overflow', () => {
    it('shows no scroll controls while every tab fits', () => {
        const { host } = renderBar(3);
        expect(button(host, 'Scroll Tabs Left')).toBeNull();
        expect(button(host, 'List All Tabs')).toBeNull();
    });

    it('shows arrows and a tab list once the tabs overflow', () => {
        const { host, strip } = renderBar(20);
        const left = button(host, 'Scroll Tabs Left')!;
        const right = button(host, 'Scroll Tabs Right')!;
        expect(left.disabled).toBe(true);
        expect(right.disabled).toBe(false);

        act(() => right.click());
        expect(strip.scrollLeft).toBeGreaterThan(0);
        act(() => { strip.dispatchEvent(new Event('scroll')); });
        expect(button(host, 'Scroll Tabs Left')!.disabled).toBe(false);
    });

    it('scrolls the tabs sideways with a plain vertical mouse wheel', () => {
        const { strip } = renderBar(20);
        const wheel = new WheelEvent('wheel', { deltaY: 100, bubbles: true, cancelable: true });
        act(() => { strip.dispatchEvent(wheel); });
        expect(strip.scrollLeft).toBe(100);
        expect(wheel.defaultPrevented).toBe(true);
    });

    it('leaves a sideways touchpad swipe to the browser', () => {
        const { strip } = renderBar(20);
        const swipe = new WheelEvent('wheel', { deltaX: 80, deltaY: 5, bubbles: true, cancelable: true });
        act(() => { strip.dispatchEvent(swipe); });
        expect(swipe.defaultPrevented).toBe(false);
    });

    it('scrolls a newly active off-screen tab into view (Ctrl+Tab)', () => {
        const { strip, rerender } = renderBar(20);
        expect(strip.scrollLeft).toBe(0);
        // Tab 15 spans 2100–2250px; the strip shows 600px.
        rerender('t15');
        expect(strip.scrollLeft).toBe(15 * TAB_W - layout.stripWidth + 24);
        // And back to the first tab.
        rerender('t1');
        expect(strip.scrollLeft).toBe(0);
    });

    it('lists every open tab and switches to the one picked', () => {
        const { host, onTabClick } = renderBar(20);
        act(() => button(host, 'List All Tabs')!.click());
        const options = host.querySelectorAll<HTMLElement>('.tab-list [role="option"]');
        expect(options).toHaveLength(20);
        expect(options[0].getAttribute('aria-selected')).toBe('true');
        expect(options[0].textContent).toContain('notes');

        act(() => options[17].click());
        expect(onTabClick).toHaveBeenCalledWith('t18');
        expect(host.querySelector('.tab-list')).toBeNull();
    });

    it('closes the tab list with Escape', () => {
        const { host } = renderBar(20);
        const toggle = button(host, 'List All Tabs')!;
        act(() => toggle.click());
        const list = host.querySelector<HTMLElement>('.tab-list')!;
        act(() => { list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
        expect(host.querySelector('.tab-list')).toBeNull();
        expect(document.activeElement).toBe(toggle);
    });
});
