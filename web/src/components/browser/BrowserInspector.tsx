import React, { useEffect, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Eye,
  EyeOff,
  Redo2,
  RotateCcw,
  Send,
  SlidersHorizontal,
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
  changes: BrowserVisualChange[];
  busy: boolean;
  onEdit: (req: BrowserEditRequest) => void;
  onApply: (note: string, sendNow: boolean) => void;
}

export const BrowserInspector: React.FC<BrowserInspectorProps> = ({
  element,
  changes,
  busy,
  onEdit,
  onApply,
}) => {
  const [showSliders, setShowSliders] = useState(false);
  const [widthVal, setWidthVal] = useState('');
  const [heightVal, setHeightVal] = useState('');
  const [marginVal, setMarginVal] = useState('');
  const [paddingVal, setPaddingVal] = useState('');
  const [gapVal, setGapVal] = useState('');
  const [fontSizeVal, setFontSizeVal] = useState('');
  const [textVal, setTextVal] = useState('');
  const [noteVal, setNoteVal] = useState('');

  useEffect(() => {
    if (!element) {
      setWidthVal('');
      setHeightVal('');
      setMarginVal('');
      setPaddingVal('');
      setGapVal('');
      setFontSizeVal('');
      setTextVal('');
      setShowSliders(false);
      return;
    }
    setWidthVal(String(Math.round(element.rect.width)));
    setHeightVal(String(Math.round(element.rect.height)));
    setMarginVal(element.styles.margin ?? '');
    setPaddingVal(element.styles.padding ?? '');
    setGapVal(element.styles.gap ?? '');
    setFontSizeVal(element.styles.fontSize ?? '');
    setTextVal(element.editable_text ?? '');
  }, [element?.selector, element?.rect.width, element?.rect.height, element?.editable_text]);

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

  if (!element && changes.length === 0) {
    return (
      <div className="browser-floating-dock">
        <div className="browser-floating-hint">Click to select · Drag to move at 60fps</div>
      </div>
    );
  }

  return (
    <div className="browser-floating-dock">
      {showSliders && element && (
        <div className="browser-floating-popover">
          <div className="browser-popover-head">
            <span className="browser-inspector-sel" title={element.dom_path}>
              {element.selector}
            </span>
            <button
              type="button"
              className="browser-icon-btn"
              onClick={() => setShowSliders(false)}
              title="Close style controls"
            >
              <X size={12} />
            </button>
          </div>
          <div className="browser-inspector-grid">
            <div className="browser-field">
              <label>Width</label>
              <input
                value={widthVal}
                onChange={(e) => setWidthVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applySize()}
                onBlur={applySize}
              />
            </div>
            <div className="browser-field">
              <label>Height</label>
              <input
                value={heightVal}
                onChange={(e) => setHeightVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applySize()}
                onBlur={applySize}
              />
            </div>
            <div className="browser-field">
              <label>Padding</label>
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
            </div>
            <div className="browser-field">
              <label>Margin</label>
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
            </div>
            <div className="browser-field">
              <label>Gap</label>
              <input
                value={gapVal}
                placeholder="12px"
                onChange={(e) => setGapVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('gap', gapVal)}
                onBlur={() =>
                  gapVal !== (element.styles.gap ?? '') && applyStyle('gap', gapVal)
                }
              />
            </div>
            <div className="browser-field">
              <label>Font size</label>
              <input
                value={fontSizeVal}
                placeholder="16px"
                onChange={(e) => setFontSizeVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('fontSize', fontSizeVal)}
                onBlur={() =>
                  fontSizeVal !== (element.styles.fontSize ?? '') &&
                  applyStyle('fontSize', fontSizeVal)
                }
              />
            </div>
          </div>
          {element.editable_text !== null && (
            <div className="browser-field">
              <label>Text</label>
              <input
                value={textVal}
                onChange={(e) => setTextVal(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    onEdit({ action: 'text', selector: element.selector, text: textVal });
                  }
                }}
                onBlur={() => {
                  if (textVal !== (element.editable_text ?? '')) {
                    onEdit({ action: 'text', selector: element.selector, text: textVal });
                  }
                }}
              />
            </div>
          )}
        </div>
      )}

      <div className="browser-floating-pill">
        {element && (
          <div className="browser-pill-row">
            <span className="browser-pill-sel" title={element.dom_path}>
              {element.tag}
              {element.id ? `#${element.id}` : ''} · {element.rect.width}×{element.rect.height}
            </span>
            <button
              type="button"
              className="browser-pill-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: -1 })}
              title="Move earlier among siblings"
            >
              <ArrowUp size={12} />
            </button>
            <button
              type="button"
              className="browser-pill-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: 1 })}
              title="Move later among siblings"
            >
              <ArrowDown size={12} />
            </button>
            <button
              type="button"
              className="browser-pill-btn"
              disabled={busy}
              onClick={() => onEdit({ action: 'toggle_hide', selector: element.selector })}
              title={element.hidden ? 'Show element' : 'Hide element'}
            >
              {element.hidden ? <Eye size={12} /> : <EyeOff size={12} />}
            </button>
            <button
              type="button"
              className={`browser-pill-btn ${showSliders ? 'active' : ''}`}
              disabled={busy}
              onClick={() => setShowSliders((v) => !v)}
              title="Size, spacing, font & text"
            >
              <SlidersHorizontal size={12} />
            </button>
            {changes.length > 0 && (
              <>
                <span className="browser-pill-sep" />
                <button
                  type="button"
                  className="browser-pill-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'undo' })}
                  title="Undo last edit (Ctrl+Z)"
                >
                  <Undo2 size={12} />
                </button>
                <button
                  type="button"
                  className="browser-pill-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'redo' })}
                  title="Redo edit (Ctrl+Shift+Z / Ctrl+Y)"
                >
                  <Redo2 size={12} />
                </button>
                <button
                  type="button"
                  className="browser-pill-btn"
                  disabled={busy}
                  onClick={() => onEdit({ action: 'reset' })}
                  title="Reset all edits"
                >
                  <RotateCcw size={12} />
                </button>
              </>
            )}
          </div>
        )}

        {changes.length > 0 && (
          <div className="browser-pill-comment">
            <input
              className="browser-pill-input"
              value={noteVal}
              onChange={(e) => setNoteVal(e.target.value)}
              placeholder={`Comment on ${changes.length} edit${changes.length === 1 ? '' : 's'} — Enter to send…`}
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
              title="Send edits to Luna now"
            >
              <Send size={11} />
              <span>{changes.length}</span>
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
