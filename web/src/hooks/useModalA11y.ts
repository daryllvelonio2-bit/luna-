import { useEffect, useRef } from 'react';

/**
 * Minimal modal accessibility contract shared by the web dialogs:
 * remember the previously focused element, move focus into the dialog on
 * open, trap Tab inside, close on Escape, and restore focus on unmount.
 *
 * Usage:
 *   const cardRef = useModalA11y(isOpen, onClose);
 *   <div ref={cardRef} role="dialog" aria-modal="true">…</div>
 */
export function useModalA11y<T extends HTMLElement>(
  isOpen: boolean,
  onEscape: () => void,
): React.RefObject<T | null> {
  const ref = useRef<T | null>(null);
  const escapeRef = useRef(onEscape);
  escapeRef.current = onEscape;

  useEffect(() => {
    if (!isOpen) return;
    const previouslyFocused = document.activeElement as HTMLElement | null;
    const node = ref.current;

    // Move focus to the first focusable control (or the dialog itself).
    const focusable = () =>
      node
        ? (Array.from(
            node.querySelectorAll<HTMLElement>(
              'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])',
            ) as HTMLElement[]
          ).filter((el) => !el.hasAttribute('disabled'))
        : [];
    const initial = focusable()[0] ?? node;
    initial?.focus?.();

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        escapeRef.current();
        return;
      }
      if (e.key === 'Tab' && node) {
        const items = focusable();
        if (items.length === 0) return;
        const first = items[0];
        const last = items[items.length - 1];
        if (e.shiftKey) {
          if (document.activeElement === first || document.activeElement === node) {
            e.preventDefault();
            last.focus();
          }
        } else if (document.activeElement === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('keydown', onKeyDown, true);
      previouslyFocused?.focus?.();
    };
  }, [isOpen]);

  return ref;
}
