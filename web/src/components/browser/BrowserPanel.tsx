import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  Crop,
  Globe,
  LoaderCircle,
  Maximize2,
  Minimize2,
  MousePointer2,
  MousePointerClick,
  Move,
  Paperclip,
  RotateCw,
  X,
} from 'lucide-react';
import { api } from '../../api';
import { BrowserInspector } from './BrowserInspector';
import type {
  BrowserCapturePayload,
  BrowserEditRequest,
  BrowserElementInfo,
  BrowserFramePayload,
  BrowserMode,
  BrowserPendingAttachment,
  BrowserVisualChange,
  BrowserViewport,
} from './types';
import './browser.css';

const VIEWPORT_PRESETS: Array<{ label: string; width: number; height: number }> = [
  { label: '1280×800', width: 1280, height: 800 },
  { label: '1024×680', width: 1024, height: 680 },
  { label: '768×1024', width: 768, height: 1024 },
  { label: '390×844', width: 390, height: 844 },
];

const DEV_SERVER_PRESETS = [
  'http://localhost:5173',
  'http://localhost:3000',
  'http://localhost:8080',
  'http://localhost:3080',
];

interface BrowserPanelProps {
  sessionId: string;
  wide: boolean;
  onToggleWide: () => void;
  onClose: () => void;
  onAttachCapture: (attachment: BrowserPendingAttachment) => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
}

export const BrowserPanel: React.FC<BrowserPanelProps> = ({
  sessionId,
  wide,
  onToggleWide,
  onClose,
  onAttachCapture,
  onNotify,
}) => {
  const [available, setAvailable] = useState(true);
  const [isOpen, setIsOpen] = useState(false);
  const [urlInput, setUrlInput] = useState('http://localhost:5173');
  const [currentUrl, setCurrentUrl] = useState('');
  const [pageTitle, setPageTitle] = useState('');
  const [allowPublic, setAllowPublic] = useState(false);
  const [viewport, setViewport] = useState<BrowserViewport>({ width: 1280, height: 800 });
  const [frameImg, setFrameImg] = useState<string | null>(null);
  const [mode, setMode] = useState<BrowserMode>('browse');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedEl, setSelectedEl] = useState<BrowserElementInfo | null>(null);
  const [changes, setChanges] = useState<BrowserVisualChange[]>([]);
  const [pendingCapture, setPendingCapture] = useState<BrowserCapturePayload | null>(null);
  const [captureNote, setCaptureNote] = useState('');

  // Drag state for Capture Region and Visual Edit Move.
  const canvasRef = useRef<HTMLDivElement>(null);
  const dragStartRef = useRef<{ x: number; y: number } | null>(null);
  const [regionBox, setRegionBox] = useState<{ x: number; y: number; w: number; h: number } | null>(null);
  const [dragDelta, setDragDelta] = useState<{ dx: number; dy: number } | null>(null);

  const applyFrame = useCallback((payload: BrowserFramePayload) => {
    setFrameImg(payload.image);
    setCurrentUrl(payload.url);
    setUrlInput(payload.url || 'http://localhost:5173');
    setPageTitle(payload.title);
    setViewport(payload.viewport);
    setAllowPublic(payload.allow_public);
    setIsOpen(payload.open);
    setSelectedEl(payload.element);
    setChanges(payload.changes ?? []);
  }, []);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    setPendingCapture(null);
    api
      .browserState(sessionId)
      .then((st) => {
        if (cancelled) return;
        setAvailable(st.available);
        setIsOpen(st.open);
        setAllowPublic(st.allow_public);
        setViewport(st.viewport);
        if (st.url) {
          setCurrentUrl(st.url);
          setUrlInput(st.url);
          setPageTitle(st.title);
          return api.browserFrame(sessionId).then((frame) => {
            if (!cancelled) applyFrame(frame);
          });
        }
        setFrameImg(null);
        setSelectedEl(null);
        setChanges([]);
        return undefined;
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, applyFrame]);

  const toViewportCoords = (e: React.MouseEvent<HTMLDivElement>): { x: number; y: number } => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0 || rect.height === 0) return { x: 0, y: 0 };
    const x = ((e.clientX - rect.left) / rect.width) * viewport.width;
    const y = ((e.clientY - rect.top) / rect.height) * viewport.height;
    return {
      x: Math.max(0, Math.min(viewport.width, x)),
      y: Math.max(0, Math.min(viewport.height, y)),
    };
  };

  const toCssCoords = (vx: number, vy: number): { left: number; top: number } => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (!rect) return { left: 0, top: 0 };
    return {
      left: (vx / viewport.width) * rect.width,
      top: (vy / viewport.height) * rect.height,
    };
  };

  const handleOpenUrl = async (targetUrl?: string) => {
    const raw = (targetUrl ?? urlInput).trim();
    if (!raw) return;
    setBusy(true);
    setError(null);
    setPendingCapture(null);
    try {
      const frame = await api.browserOpen(sessionId, raw, allowPublic);
      applyFrame(frame);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleNav = async (action: 'back' | 'forward' | 'reload') => {
    setBusy(true);
    setError(null);
    try {
      const frame = await api.browserNav(sessionId, action);
      applyFrame(frame);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleViewportChange = async (value: string) => {
    const preset = VIEWPORT_PRESETS.find((p) => p.label === value);
    if (!preset) return;
    setViewport({ width: preset.width, height: preset.height });
    if (!isOpen) return;
    setBusy(true);
    setError(null);
    try {
      const frame = await api.browserViewport(sessionId, preset.width, preset.height);
      applyFrame(frame);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleEdit = async (req: BrowserEditRequest) => {
    setBusy(true);
    setError(null);
    try {
      const frame = await api.browserEditorEdit(sessionId, req);
      applyFrame(frame);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleApplyVisualEdits = async (note: string) => {
    setBusy(true);
    setError(null);
    try {
      const res = await api.browserEditorApply(sessionId, note);
      onAttachCapture({
        id: `browser-apply-${Date.now()}`,
        image: res.image,
        contextMarkdown: res.context_markdown,
      });
      onNotify?.(`Attached ${res.changes.length} visual edit(s) to composer.`, 'info');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleMouseDown = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!isOpen || busy || e.button !== 0) return;
    const pt = toViewportCoords(e);
    if (mode === 'capture-region' || mode === 'edit') {
      dragStartRef.current = pt;
      if (mode === 'capture-region') {
        setRegionBox({ x: pt.x, y: pt.y, w: 0, h: 0 });
      } else {
        setDragDelta({ dx: 0, dy: 0 });
      }
    }
  };

  const handleMouseMove = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!dragStartRef.current) return;
    const pt = toViewportCoords(e);
    const start = dragStartRef.current;
    if (mode === 'capture-region') {
      setRegionBox({
        x: Math.min(start.x, pt.x),
        y: Math.min(start.y, pt.y),
        w: Math.abs(pt.x - start.x),
        h: Math.abs(pt.y - start.y),
      });
    } else if (mode === 'edit') {
      setDragDelta({ dx: Math.round(pt.x - start.x), dy: Math.round(pt.y - start.y) });
    }
  };

  const handleMouseUp = async (e: React.MouseEvent<HTMLDivElement>) => {
    if (!isOpen || busy || e.button !== 0) return;
    const pt = toViewportCoords(e);
    const start = dragStartRef.current;
    dragStartRef.current = null;

    if (mode === 'capture-region' && start) {
      const rx = Math.min(start.x, pt.x);
      const ry = Math.min(start.y, pt.y);
      const rw = Math.abs(pt.x - start.x);
      const rh = Math.abs(pt.y - start.y);
      setRegionBox(null);
      if (rw < 6 || rh < 6) return;
      setBusy(true);
      setError(null);
      try {
        const cap = await api.browserCapture(sessionId, {
          mode: 'region',
          x: rx,
          y: ry,
          width: rw,
          height: rh,
        });
        setPendingCapture(cap);
        setCaptureNote('');
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    if (mode === 'edit' && start) {
      const dx = Math.round(pt.x - start.x);
      const dy = Math.round(pt.y - start.y);
      setDragDelta(null);
      setBusy(true);
      setError(null);
      try {
        if (Math.abs(dx) >= 4 || Math.abs(dy) >= 4) {
          // If no element selected yet, select the one where the drag began first.
          if (!selectedEl) {
            await api.browserEditorSelect(sessionId, start.x, start.y);
          }
          const frame = await api.browserEditorEdit(sessionId, {
            action: 'move',
            selector: selectedEl?.selector,
            dx,
            dy,
          });
          applyFrame(frame);
        } else {
          const frame = await api.browserEditorSelect(sessionId, pt.x, pt.y);
          applyFrame(frame);
        }
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    if (mode === 'capture-element') {
      setBusy(true);
      setError(null);
      try {
        const cap = await api.browserCapture(sessionId, {
          mode: 'element',
          x: pt.x,
          y: pt.y,
        });
        setPendingCapture(cap);
        setCaptureNote('');
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    // Browse mode: forward click directly to the controlled tab.
    canvasRef.current?.focus();
    setBusy(true);
    setError(null);
    try {
      const frame = await api.browserInteract(sessionId, { kind: 'click', x: pt.x, y: pt.y });
      applyFrame(frame);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleWheel = async (e: React.WheelEvent<HTMLDivElement>) => {
    if (!isOpen || busy || mode !== 'browse') return;
    const pt = toViewportCoords(e);
    setBusy(true);
    try {
      const frame = await api.browserInteract(sessionId, {
        kind: 'wheel',
        x: pt.x,
        y: pt.y,
        dx: e.deltaX,
        dy: e.deltaY,
      });
      applyFrame(frame);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleKeyDown = async (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!isOpen || busy || mode !== 'browse') return;
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const special = ['Enter', 'Backspace', 'Tab', 'Escape', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Delete'];
    if (special.includes(e.key)) {
      e.preventDefault();
      setBusy(true);
      try {
        const frame = await api.browserInteract(sessionId, { kind: 'press', key: e.key });
        applyFrame(frame);
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusy(false);
      }
    } else if (e.key.length === 1) {
      e.preventDefault();
      setBusy(true);
      try {
        const frame = await api.browserInteract(sessionId, { kind: 'type', text: e.key });
        applyFrame(frame);
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusy(false);
      }
    }
  };

  const attachPendingCapture = () => {
    if (!pendingCapture) return;
    const note = captureNote.trim();
    const ctx = note
      ? `${pendingCapture.context_markdown}\nNote: ${note}`
      : pendingCapture.context_markdown;
    onAttachCapture({
      id: `browser-cap-${Date.now()}`,
      image: pendingCapture.image,
      contextMarkdown: ctx,
    });
    setPendingCapture(null);
    setCaptureNote('');
    onNotify?.('Captured UI attached to composer.', 'info');
  };

  const activePresetLabel =
    VIEWPORT_PRESETS.find((p) => p.width === viewport.width && p.height === viewport.height)
      ?.label ?? `${viewport.width}×${viewport.height}`;

  const regionStyle: React.CSSProperties | undefined = regionBox
    ? (() => {
        const tl = toCssCoords(regionBox.x, regionBox.y);
        const br = toCssCoords(regionBox.x + regionBox.w, regionBox.y + regionBox.h);
        return {
          left: tl.left,
          top: tl.top,
          width: Math.max(1, br.left - tl.left),
          height: Math.max(1, br.top - tl.top),
        };
      })()
    : undefined;

  const dragGhostStyle: React.CSSProperties | undefined =
    mode === 'edit' && dragDelta && selectedEl
      ? (() => {
          const tl = toCssCoords(
            selectedEl.rect.x + dragDelta.dx,
            selectedEl.rect.y + dragDelta.dy,
          );
          const br = toCssCoords(
            selectedEl.rect.x + dragDelta.dx + selectedEl.rect.width,
            selectedEl.rect.y + dragDelta.dy + selectedEl.rect.height,
          );
          return {
            left: tl.left,
            top: tl.top,
            width: Math.max(2, br.left - tl.left),
            height: Math.max(2, br.top - tl.top),
          };
        })()
      : undefined;

  return (
    <div className="browser-panel">
      <div className="browser-toolbar">
        <button
          type="button"
          className="browser-icon-btn"
          disabled={!isOpen || busy}
          onClick={() => handleNav('back')}
          title="Back"
        >
          <ArrowLeft size={14} />
        </button>
        <button
          type="button"
          className="browser-icon-btn"
          disabled={!isOpen || busy}
          onClick={() => handleNav('forward')}
          title="Forward"
        >
          <ArrowRight size={14} />
        </button>
        <button
          type="button"
          className="browser-icon-btn"
          disabled={!isOpen || busy}
          onClick={() => handleNav('reload')}
          title="Reload"
        >
          <RotateCw size={13} className={busy ? 'browser-spin' : ''} />
        </button>

        <form
          className="browser-url-form"
          onSubmit={(e) => {
            e.preventDefault();
            void handleOpenUrl();
          }}
        >
          <Globe size={13} style={{ color: 'var(--text-muted)', flexShrink: 0 }} />
          <input
            className="browser-url-input"
            value={urlInput}
            onChange={(e) => setUrlInput(e.target.value)}
            placeholder="http://localhost:5173"
            aria-label="Browser URL"
          />
        </form>

        <select
          className="browser-viewport-select"
          value={activePresetLabel}
          onChange={(e) => void handleViewportChange(e.target.value)}
          title="Viewport size"
        >
          {VIEWPORT_PRESETS.map((p) => (
            <option key={p.label} value={p.label}>
              {p.label}
            </option>
          ))}
        </select>

        <button
          type="button"
          className="browser-icon-btn"
          onClick={onToggleWide}
          title={wide ? 'Balanced split' : 'Widen browser'}
        >
          {wide ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
        </button>
        <button
          type="button"
          className="browser-icon-btn"
          onClick={onClose}
          title="Close browser panel"
        >
          <X size={14} />
        </button>
      </div>

      <div className="browser-modebar">
        <div className="browser-mode-group">
          <button
            type="button"
            className={`browser-mode-btn ${mode === 'browse' ? 'active' : ''}`}
            onClick={() => setMode('browse')}
          >
            <MousePointer2 size={12} /> Browse
          </button>
          <button
            type="button"
            className={`browser-mode-btn ${mode === 'capture-element' ? 'active' : ''}`}
            disabled={!isOpen}
            onClick={() => setMode('capture-element')}
            title="Click any element to capture its image & styles"
          >
            <MousePointerClick size={12} /> Pick
          </button>
          <button
            type="button"
            className={`browser-mode-btn ${mode === 'capture-region' ? 'active' : ''}`}
            disabled={!isOpen}
            onClick={() => setMode('capture-region')}
            title="Drag any rectangle to capture it"
          >
            <Crop size={12} /> Region
          </button>
          <button
            type="button"
            className={`browser-mode-btn ${mode === 'edit' ? 'active' : ''}`}
            disabled={!isOpen}
            onClick={() => setMode('edit')}
            title="Select, drag, resize, reorder, tweak spacing, or edit text"
          >
            <Move size={12} /> Edit{changes.length > 0 ? ` (${changes.length})` : ''}
          </button>
        </div>

        <label className="browser-public-toggle" title="Allow opening public non-local URLs">
          <input
            type="checkbox"
            checked={allowPublic}
            onChange={(e) => setAllowPublic(e.target.checked)}
          />
          Public sites
        </label>
      </div>

      {error && (
        <div className="browser-error-bar">
          <span>{error}</span>
          <button
            type="button"
            className="browser-icon-btn"
            onClick={() => setError(null)}
            title="Dismiss"
          >
            <X size={13} />
          </button>
        </div>
      )}

      <div className="browser-body">
        {!available ? (
          <div className="browser-empty">
            <Globe size={28} />
            <div className="browser-empty-title">agent-browser CLI not found</div>
            <div className="browser-empty-sub">
              Install it globally with <code>npm i -g agent-browser</code> or set{' '}
              <code>LUNA_AGENT_BROWSER</code>, then reopen the Browser panel.
            </div>
          </div>
        ) : !frameImg ? (
          <div className="browser-empty">
            <Globe size={28} />
            <div className="browser-empty-title">Built-in Browser & Visual Editor</div>
            <div className="browser-empty-sub">
              Open your running app beside chat to click around, capture any element or region,
              or visually drag and adjust elements for Luna to implement in code.
            </div>
            <div className="browser-presets">
              {DEV_SERVER_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  className="browser-preset-chip"
                  disabled={busy}
                  onClick={() => void handleOpenUrl(preset)}
                >
                  {preset}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div className="browser-stage">
            <div
              ref={canvasRef}
              className={`browser-canvas-wrap mode-${mode}`}
              tabIndex={0}
              onMouseDown={handleMouseDown}
              onMouseMove={handleMouseMove}
              onMouseUp={(e) => void handleMouseUp(e)}
              onWheel={(e) => void handleWheel(e)}
              onKeyDown={(e) => void handleKeyDown(e)}
            >
              <img
                src={frameImg}
                alt={pageTitle || currentUrl || 'Browser preview'}
                className="browser-frame-img"
                draggable={false}
              />
              {regionStyle && <div className="browser-selection-rect" style={regionStyle} />}
              {dragGhostStyle && <div className="browser-drag-ghost" style={dragGhostStyle} />}
            </div>
            {busy && (
              <div className="browser-loading-pill">
                <LoaderCircle size={12} className="browser-spin" /> Working…
              </div>
            )}
          </div>
        )}

        {pendingCapture && (
          <div className="browser-capture-card">
            <img
              src={pendingCapture.image}
              alt="Captured UI"
              className="browser-capture-thumb"
            />
            <div className="browser-capture-meta">
              <div className="browser-capture-title">
                {pendingCapture.element?.selector ||
                  `Region ${Math.round(pendingCapture.rect.width)}×${Math.round(pendingCapture.rect.height)}`}
              </div>
              <input
                className="browser-note-input"
                value={captureNote}
                onChange={(e) => setCaptureNote(e.target.value)}
                placeholder="What should Luna change? (e.g. make this bigger)"
                onKeyDown={(e) => e.key === 'Enter' && attachPendingCapture()}
                autoFocus
              />
              <div className="browser-capture-actions">
                <button
                  type="button"
                  className="browser-mode-btn primary"
                  onClick={attachPendingCapture}
                >
                  <Paperclip size={12} /> Attach to chat
                </button>
                <button
                  type="button"
                  className="browser-mode-btn"
                  onClick={() => {
                    setPendingCapture(null);
                    setCaptureNote('');
                  }}
                >
                  Cancel
                </button>
              </div>
            </div>
          </div>
        )}

        {mode === 'edit' && isOpen && (
          <BrowserInspector
            element={selectedEl}
            changes={changes}
            busy={busy}
            onEdit={(req) => void handleEdit(req)}
            onApply={(note) => void handleApplyVisualEdits(note)}
          />
        )}
      </div>
    </div>
  );
};
