import React, { useEffect, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Eye,
  EyeOff,
  RotateCcw,
  Send,
  Undo2,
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

  return (
    <div className="browser-inspector">
      <div className="browser-inspector-header">
        <div className="browser-inspector-sel" title={element?.dom_path ?? ''}>
          {element
            ? `${element.selector} (${element.rect.width}×${element.rect.height})`
            : 'Click any element in the page to edit it (drag to move)'}
        </div>
        <div className="browser-mode-group">
          <button
            type="button"
            className="browser-mode-btn"
            disabled={busy || changes.length === 0}
            onClick={() => onEdit({ action: 'undo' })}
            title="Undo last visual edit"
          >
            <Undo2 size={12} /> Undo
          </button>
          <button
            type="button"
            className="browser-mode-btn"
            disabled={busy || changes.length === 0}
            onClick={() => onEdit({ action: 'reset' })}
            title="Revert all visual edits"
          >
            <RotateCcw size={12} /> Reset
          </button>
        </div>
      </div>

      {element && (
        <>
          <div className="browser-mode-group">
            <button
              type="button"
              className="browser-mode-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: -1 })}
              title="Move earlier among siblings"
            >
              <ArrowUp size={12} /> Earlier
            </button>
            <button
              type="button"
              className="browser-mode-btn"
              disabled={busy || !canReorder}
              onClick={() => onEdit({ action: 'reorder', selector: element.selector, delta: 1 })}
              title="Move later among siblings"
            >
              <ArrowDown size={12} /> Later
            </button>
            <button
              type="button"
              className="browser-mode-btn"
              disabled={busy}
              onClick={() => onEdit({ action: 'toggle_hide', selector: element.selector })}
              title={element.hidden ? 'Show element again' : 'Hide element'}
            >
              {element.hidden ? <Eye size={12} /> : <EyeOff size={12} />}
              {element.hidden ? 'Show' : 'Hide'}
            </button>
          </div>

          <div className="browser-inspector-grid">
            <div className="browser-field">
              <label>Width (px)</label>
              <input
                value={widthVal}
                onChange={(e) => setWidthVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applySize()}
                onBlur={applySize}
              />
            </div>
            <div className="browser-field">
              <label>Height (px)</label>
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
                placeholder="e.g. 8px 16px"
                onChange={(e) => setPaddingVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('padding', paddingVal)}
                onBlur={() => paddingVal !== (element.styles.padding ?? '') && applyStyle('padding', paddingVal)}
              />
            </div>
            <div className="browser-field">
              <label>Margin</label>
              <input
                value={marginVal}
                placeholder="e.g. 0 12px"
                onChange={(e) => setMarginVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('margin', marginVal)}
                onBlur={() => marginVal !== (element.styles.margin ?? '') && applyStyle('margin', marginVal)}
              />
            </div>
            <div className="browser-field">
              <label>Gap</label>
              <input
                value={gapVal}
                placeholder="e.g. 12px"
                onChange={(e) => setGapVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('gap', gapVal)}
                onBlur={() => gapVal !== (element.styles.gap ?? '') && applyStyle('gap', gapVal)}
              />
            </div>
            <div className="browser-field">
              <label>Font size</label>
              <input
                value={fontSizeVal}
                placeholder="e.g. 16px"
                onChange={(e) => setFontSizeVal(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && applyStyle('fontSize', fontSizeVal)}
                onBlur={() => fontSizeVal !== (element.styles.fontSize ?? '') && applyStyle('fontSize', fontSizeVal)}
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
        </>
      )}

      {changes.length > 0 && (
        <div className="browser-changes-list">
          <div
            className="browser-unsaved-note"
            style={{ fontSize: '11px', color: 'var(--warning)' }}
          >
            Unsaved preview edits — reloading or navigating discards them until applied to source.
          </div>
          {changes.map((c, idx) => (
            <div key={idx} className="browser-change-row">
              <span>{idx + 1}.</span>
              <span>{c.summary}</span>
            </div>
          ))}
          <div className="browser-capture-actions">
            <input
              className="browser-note-input"
              value={noteVal}
              onChange={(e) => setNoteVal(e.target.value)}
              placeholder="Optional note for Luna (e.g. keep mobile layout responsive)..."
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  onApply(noteVal, true);
                  setNoteVal('');
                }
              }}
            />
            <button
              type="button"
              className="browser-mode-btn"
              disabled={busy}
              onClick={() => {
                onApply(noteVal, false);
                setNoteVal('');
              }}
              title="Attach visual edits to the chat composer without sending yet"
            >
              Attach
            </button>
            <button
              type="button"
              className="browser-mode-btn primary"
              disabled={busy}
              onClick={() => {
                onApply(noteVal, true);
                setNoteVal('');
              }}
              title="Apply visual edits and send immediately to Luna"
            >
              <Send size={12} /> Send ({changes.length})
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
