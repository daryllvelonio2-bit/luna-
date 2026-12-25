import { useEffect, useRef, useState } from 'react';

/**
 * Breakpoint constants shared by JS-driven layout (sidebar overlay/rail).
 * CSS media queries in styles.css use the same widths; keep them in sync.
 */
export const VIEWPORT_NARROW = 768;
export const VIEWPORT_TABLET = 1024;

export const NARROW_QUERY = `(max-width: ${VIEWPORT_NARROW}px)`;
export const TABLET_QUERY = `(max-width: ${VIEWPORT_TABLET}px)`;

function queryMatches(query: string): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  return window.matchMedia(query).matches;
}

/**
 * Reactive matchMedia hook. Replaces ad-hoc `window.innerWidth` reads so
 * layout reacts to resizes and orientation changes, not just screen load.
 */
export function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState<boolean>(() => queryMatches(query));

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const mql = window.matchMedia(query);
    setMatches(mql.matches);
    const onChange = (e: MediaQueryListEvent) => setMatches(e.matches);
    mql.addEventListener('change', onChange);
    return () => mql.removeEventListener('change', onChange);
  }, [query]);

  return matches;
}

/** Convenience: true while the viewport is in the narrow (overlay sidebar) band. */
export function useIsNarrowViewport(): boolean {
  return useMediaQuery(NARROW_QUERY);
}

/**
 * ResizeObserver hook: tracks an element's content-box size.
 * The ref callback pattern keeps the observer attached to the mounted node.
 */
export function useResizeObserver<T extends HTMLElement>() {
  const ref = useRef<T | null>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });

  useEffect(() => {
    const node = ref.current;
    if (!node || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) return;
      const { width, height } = entry.contentRect;
      setSize((prev) =>
        Math.round(prev.width) === Math.round(width) && Math.round(prev.height) === Math.round(height)
          ? prev
          : { width, height },
      );
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  return { ref, width: size.width, height: size.height };
}

/**
 * Visual viewport height for mobile keyboards / collapsing browser chrome.
 * Writes `--visual-viewport-height` (px) on <html> so CSS `min(...dvh,
 * calc(var(--visual-viewport-height) * n))` caps track the visible area.
 */
export function useVisualViewportHeight(): number | null {
  const [height, setHeight] = useState<number | null>(() =>
    typeof window !== 'undefined' ? (window.visualViewport?.height ?? null) : null,
  );

  useEffect(() => {
    const vv = window.visualViewport;
    if (!vv) return;
    const apply = () => {
      const h = Math.round(vv.height);
      setHeight(h);
      document.documentElement.style.setProperty('--visual-viewport-height', `${h}px`);
    };
    apply();
    vv.addEventListener('resize', apply);
    return () => vv.removeEventListener('resize', apply);
  }, []);

  return height;
}
