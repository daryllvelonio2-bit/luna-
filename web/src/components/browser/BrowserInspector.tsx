import React, { useEffect, useState } from 'react';
import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  ArrowDown,
  ArrowUp,
  Bold,
  Eye,
  EyeOff,
  Italic,
  Redo2,
  RotateCcw,
  Send,
  SlidersHorizontal,
  Trash2,
  Type,
  Underline,
  Undo2,
  X,
} from 'lucide-react';
import type {
  BrowserEditRequest,
  BrowserElementInfo,
  BrowserVisualChange,
} from './types';

interface BrowserInspectorProps {
  element: BrowserElementInfo | null;
  anchorRect?: { x: number; y: number; width: number; height: number } | null;
  stageSize?: { width: number; height: number } | null;
  changes: BrowserVisualChange[];
  busy: boolean;
  onEdit: (req: BrowserEditRequest) => void;
  onApply: (note: string, sendNow: boolean) => void;
  onStartInlineEdit?: () => void;
}

const FONT_SIZE_PRESETS = [10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 36, 42, 48, 64];

function parsePx(raw: string | undefined, fallback: number): number {
  if (!raw) return fallback;
  const n = parseFloat(raw);
  return Number.isFinite(n) && n > 0 ? Math.round(n) : fallback;
}

function rgbToHex(raw: string | undefined, fallback: string): string {
  if (!raw) return fallback;
  const trimmed = raw.trim();
  if (/^#[0-9a-f]{6}$/i.test(trimmed)) return trimmed;
  const m = trimmed.match(/rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i);
  if (!m) return fallback;
  const toHex = (v: string) => Math.max(0, Math.min(255, Number(v))).toString(16).padStart(2, '0');
  return `#${toHex(m[1])}${toHex(m[2])}${toHex(m[3])}`;
}

export const BrowserInspector: React.FC<BrowserInspectorProps> = ({
  element,
  anchorRect,
  stageSize,
  changes,
  busy,
  onEdit,
  onApply,
  onStartInlineEdit,
}) => {
  const [showSpacing, setShowSpacing] = useState(false);
  const [widthVal, setWidthVal] = useState('');
  const [heightVal, setHeightVal] = useState('');
  const [marginVal, setMarginVal] = useState('');
  const [paddingVal, setPaddingVal] = useState('');
  const [gapVal, setGapVal] = useState('');
  const [noteVal, setNoteVal] = useState('');

  useEffect(() => {
    if (!element) {
      setShowSpacing(false);
      return;
    }
    setWidthVal(String(Math.round(element.rect.width)));
    setHeightVal(String(Math.round(element.rect.height)));
    setMarginVal(element.styles.margin ?? '');
    setPaddingVal(element.styles.padding ?? '');
    setGapVal(element.styles.gap ?? '');
  }, [element?.selector, element?.rect.width, element?.rect.height]);

  const applyStyle = (prop: string, value: string) => {
    if (!element) return;
    onEdit({ action: 'style', selector: element.selector, prop, value });
  };

  const applySize = () => {
    if (!element) return;
    const w = Number(widthVal);
    const h = Number(heightVal);
    onEdit({
      action: 'resize',
      selector: element.selector,
      width: Number.isFinite(w) && w > 0 ? w : undefined,
      height: Number.isFinite(h) && h > 0 ? h : undefined,
    });
  };

  const canReorder = (element?.parent_layout?.sibling_count ?? 0) > 1;
  const fontSizePx = parsePx(element?.styles.fontSize, 14);
  const isBold = Number(element?.styles.fontWeight) >= 600 || element?.styles.fontWeight === 'bold';
  const isItalic = element?.styles.fontStyle === 'italic';
  const isUnderline = Boolean(element?.styles.textDecoration?.includes('underline'));
  const textAlign = element?.styles.textAlign ?? 'left';
  const fgHex = rgbToHex(element?.styles.color, '#e5e7eb');
  const bgHex = rgbToHex(element?.styles.backgroundColor, '#111827');

  const isAnchorOffscreen = Boolean(
    anchorRect &&
      stageSize &&
      stageSize.height > 0 &&
      (anchorRect.y + anchorRect.height <= 0 ||
        anchorRect.y >= stageSize.height ||
        anchorRect.x + anchorRect.width <= 0 ||
        anchorRect.x >= stageSize.width),
  );

  // Position the Word/Docs-style mini toolbar right above the selected element
  // (auto-flips below when close to the top, clamped inside the preview stage).
  const miniToolbarStyle: React.CSSProperties | undefined =
    element && !isAnchorOffscreen && anchorRect && stageSize && stageSize.width > 0
      ? (() => {
          const estW = Math.min(460, Math.max(300, stageSize.width - 16));
          const estH = showSpacing ? 204 : 42;
          const left = Math.max(
            8,
            Math.min(stageSize.width - estW - 8, anchorRect.x),
          );
          const aboveTop = anchorRect.y - estH - 10;
          const top =
            aboveTop >= 8
              ? aboveTop
              : Math.min(
                  stageSize.height - estH - 8,
                  Math.max(8, anchorRect.y + anchorRect.height + 10),
                );
          return { left, top };
        })()
      : undefined;

  if (!element && changes.length === 0) {
    return (
      <div className="browser-floating-dock">
        <div className="browser-floating-hint">
          Click to select · Double-click text to edit inline · Drag to move
        </div>
      </div>
    );
  }

  return (
    <>
      {element && !isAnchorOffscreen && (
        <div
          className="word-mini-anchor"
          style={miniToolbarStyle ?? { left: '50%', top: 12, transform: 'translateX(-50%)' }}
        >
          <div className="word-mini-toolbar" role="toolbar" aria-label="Visual formatting toolbar">
            {/* Font size selector + quick A- / A+ */}
            <select
              className="word-size-select"
              value={FONT_SIZE_PRESETS.includes(fontSizePx) ? fontSizePx : fontSizePx}
              onChange={(e) => applyStyle('fontSize', `${e.target.value}px`)}
              title="Font size"
              disabled={busy}
            >
              {!FONT_SIZE_PRESETS.includes(fontSizePx) && (
                <option value={fontSizePx}>{fontSizePx}</option>
              )}
              {FONT_SIZE_PRESETS.map((sz) => (
                <option key={sz} value={sz}>
                  {sz}
                </option>
              ))}
            </select>
            <button
              type="button"
              className="word-mini-btn word-bump"
              disabled={busy}
              onClick={() => applyStyle('fontSize', `${Math.max(8, fontSizePx - 2)}px`)}
              title="Decrease font size"
            >
              A<span className="word-bump-sub">−</span>
            </button>
            <button
              type="button"
              className="word-mini-btn word-bump"
              disabled={busy}
              onClick={() => applyStyle('fontSize', `${Math.min(120, fontSizePx + 2)}px`)}
              title="Increase font size"
            >
              A<span className="word-bump-sub">+</span>
            </button>

            <span className="word-mini-sep" />

            {/* Bold / Italic / Underline */}
            <button
              type="button"
              className={`word-mini-btn ${isBold ? 'active' : ''}`}
              disabled={busy}
              onClick={() => applyStyle('fontWeight', isBold ? '400' : '700')}
              title="Bold"
            >
              <Bold size={13} />
            </button>
            <button
              type="button"
              className={`word-mini-btn ${isItalic ? 'active' : ''}`}
              disabled={busy}
              onClick={() => applyStyle('fontStyle', isItalic ? 'normal' : 'italic')}
              title="Italic"
            >
              <Italic size={13} />
            </button>
            <button
              type="button"
              className={`word-mini-btn ${isUnderline ? 'active' : ''}`}
              disabled={busy}
              onClick={() =>
                applyStyle('textDecoration', isUnderline ? 'none' : 'underline')
              }
              title="Underline"
            >
              <Underline size={13} />
            </button>

            <span className="word-mini-sep" />

            {/* Text & highlight colors */}
            <label className="word-color-btn" title="Text color">
              <span className="word-color-a">A</span>
              <span className="word-color-bar" style={{ background: fgHex }} />
              <input
                type="color"
                value={fgHex}
                onChange={(e) => applyStyle('color', e.target.value)}
                aria-label="Text color"
              />
            </label>
            <label className="word-color-btn" title="Background highlight">
              <span className="word-color-bg" style={{ background: bgHex }} />
              <input
                type="color"
                value={bgHex}
                onChange={(e) => applyStyle('backgroundColor', e.target.value)}
                aria-label="Background color"
              />
            </label>

            <span className="word-mini-sep" />

            {/* Alignment */}
            <button
              type="button"
              className={`word-mini-btn ${textAlign === 'left' || textAlign === 'start' ? 'active' : ''}`}
              disabled={busy}
              onClick={() => applyStyle('textAlign', 'left')}
              title="Align left"
            >
              <AlignLeft size={13} />
            </button>
            <button
              type="button"
              className={`word-mini-btn ${textAlign === 'center' ? 'active' : ''}`}
              disabled={busy}
              onClick={() => applyStyle('textAlign', 'center')}
              title="Align center"
            >
              <AlignCenter size={13} />
            </button>
            <button
              type="button"
              className={`word-mini-btn ${textAlign === 'right' || textAlign === 'end' ? 'active' : ''}`}
              disabled={busy}
              onClick={() => applyStyle('textAlign', 'right')}
              title="Align right"
            >
              <AlignRight size={13} />
            </button>

            <span className="word-mini-sep" />

            {/* Direct inline text edit, reorder, hide, spacing */}
            {onStartInlineEdit && (
              <button
                type="button"
                className="word-mini-btn"
                disabled={busy}
                onClick={onStartInlineEdit}
                title="Edit text directly on page (double-click)"
              >
                <Type size={13} />
              </button>
            )}
            <button
              type="button"
              className="word-mini-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: -1 })}
              title="Move earlier ([)"
            >
              <ArrowUp size={13} />
            </button>
            <button
              type="button"
              className="word-mini-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: 1 })}
              title="Move later (])"
            >
              <ArrowDown size={13} />
            </button>
            <button
              type="button"
              className="word-mini-btn"
              disabled={busy}
              onClick={() => onEdit({ action: 'toggle_hide', selector: element.selector })}
              title={element.hidden ? 'Show (H)' : 'Hide (H)'}
            >
              {element.hidden ? <Eye size={13} /> : <EyeOff size={13} />}
            </button>
            <button
              type="button"
              className="word-mini-btn danger"
              disabled={busy}
              onClick={() => onEdit({ action: 'delete', selector: element.selector })}
              title="Delete element (Del)"
            >
              <Trash2 size={13} />
            </button>
            <button
              type="button"
              className={`word-mini-btn ${showSpacing ? 'active' : ''}`}
              disabled={busy}
              onClick={() => setShowSpacing((v) => !v)}
              title="Size & spacing"
            >
              <SlidersHorizontal size={13} />
            </button>

            {changes.length > 0 && (
              <>
                <span className="word-mini-sep" />
                <button
                  type="button"
                  className="word-mini-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'undo' })}
                  title="Undo (Ctrl+Z)"
                >
                  <Undo2 size={13} />
                </button>
                <button
                  type="button"
                  className="word-mini-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'redo' })}
                  title="Redo (Ctrl+Shift+Z)"
                >
                  <Redo2 size={13} />
                </button>
                <button
                  type="button"
                  className="word-mini-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'reset' })}
                  title="Reset all edits"
                >
                  <RotateCcw size={12} />
                </button>
              </>
            )}
          </div>

          {showSpacing && (
            <div className="word-spacing-popover">
              <div className="word-spacing-head">
                <span>Layout</span>
                <button
                  type="button"
                  className="word-mini-btn word-spacing-close"
                  onClick={() => setShowSpacing(false)}
                  title="Close layout"
                >
                  <X size={12} />
                </button>
              </div>
              <label className="word-dim-row">
                <span>W</span>
                <input
                  value={widthVal}
                  onChange={(e) => setWidthVal(e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && applySize()}
                  onBlur={applySize}
                />
              </label>
              <label className="word-dim-row">
                <span>H</span>
                <input
                  value={heightVal}
                  onChange={(e) => setHeightVal(e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && applySize()}
                  onBlur={applySize}
                />
              </label>
              <label className="word-dim-row">
                <span>Pad</span>
                <input
                  value={paddingVal}
                  placeholder="8px 16px"
                  onChange={(e) => setPaddingVal(e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && applyStyle('padding', paddingVal)}
                  onBlur={() =>
                    paddingVal !== (element.styles.padding ?? '') &&
                    applyStyle('padding', paddingVal)
                  }
                />
              </label>
              <label className="word-dim-row">
                <span>Mar</span>
                <input
                  value={marginVal}
                  placeholder="0 12px"
                  onChange={(e) => setMarginVal(e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && applyStyle('margin', marginVal)}
                  onBlur={() =>
                    marginVal !== (element.styles.margin ?? '') &&
                    applyStyle('margin', marginVal)
                  }
                />
              </label>
              <label className="word-dim-row">
                <span>Gap</span>
                <input
                  value={gapVal}
                  placeholder="12px"
                  onChange={(e) => setGapVal(e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && applyStyle('gap', gapVal)}
                  onBlur={() =>
                    gapVal !== (element.styles.gap ?? '') && applyStyle('gap', gapVal)
                  }
                />
              </label>
            </div>
          )}
        </div>
      )}

      {changes.length > 0 && (
        <div className="browser-floating-dock">
          <div className="browser-floating-pill">
            <div className="browser-pill-comment">
              <input
                className="browser-pill-input"
                value={noteVal}
                onChange={(e) => setNoteVal(e.target.value)}
                placeholder={`Note on ${changes.length} edit${changes.length === 1 ? '' : 's'} — Enter to send…`}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    onApply(noteVal, true);
                    setNoteVal('');
                  }
                }}
              />
              <button
                type="button"
                className="browser-pill-send"
                disabled={busy}
                onClick={() => {
                  onApply(noteVal, true);
                  setNoteVal('');
                }}
                title="Send edits to Luna now (Ctrl+Enter)"
              >
                <Send size={11} />
                <span>{changes.length}</span>
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
};
