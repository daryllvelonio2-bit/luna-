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
  Power,
  RotateCw,
  Send,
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
  onSendCapture?: (text: string, images: string[]) => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
  embedded?: boolean;
  paused?: boolean;
}

type QueuedInteraction =
  | { kind: 'click'; x: number; y: number }
  | { kind: 'wheel'; x: number; y: number; dx: number; dy: number }
  | { kind: 'press'; key: string }
  | { kind: 'type'; text: string };

export const BrowserPanel: React.FC<BrowserPanelProps> = ({
  sessionId,
  wide,
  onToggleWide,
  onClose,
  onAttachCapture,
  onSendCapture,
  onNotify,
  embedded = false,
  paused = false,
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
  const [livePoll, setLivePoll] = useState(false);
  const [wsConnected, setWsConnected] = useState(false);
  const [wsHasFrame, setWsHasFrame] = useState(false);
  const [streamFps, setStreamFps] = useState<number>(0);

  // Drag state for Capture Region and Visual Edit Move.
  const canvasRef = useRef<HTMLDivElement>(null);
  const streamCanvasRef = useRef<HTMLCanvasElement>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const wsLiveRef = useRef(false);
  wsLiveRef.current = wsConnected && wsHasFrame;
  const lastMoveSentRef = useRef(0);
  const fpsCounterRef = useRef({ frames: 0, since: Date.now() });
  const decodingRef = useRef(false);
  const pendingJpegRef = useRef<ArrayBuffer | null>(null);
  const dragStartRef = useRef<{ x: number; y: number } | null>(null);
  const dragStartedInSelectedRef = useRef(false);
  const [regionBox, setRegionBox] = useState<{ x: number; y: number; w: number; h: number } | null>(null);
  const [dragDelta, setDragDelta] = useState<{ dx: number; dy: number } | null>(null);

  // Serialized FIFO interaction queue so rapid typing/clicking never drops input.
  const interactionQueueRef = useRef<QueuedInteraction[]>([]);
  const drainingRef = useRef(false);
  const busyRef = useRef(false);
  busyRef.current = busy;
  const refreshingRef = useRef(false);
  const lastRevisionRef = useRef<number>(0);
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;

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
    if (typeof payload.revision === 'number') {
      lastRevisionRef.current = payload.revision;
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    setPendingCapture(null);
    interactionQueueRef.current = [];
    drainingRef.current = false;
    api
      .browserState(sessionId)
      .then((st) => {
        if (cancelled) return;
        setAvailable(st.available);
        setIsOpen(st.open);
        setAllowPublic(st.allow_public);
        setViewport(st.viewport);
        lastRevisionRef.current = st.revision ?? 0;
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

  // Direct CDP WebSocket live stream (raw binary JPEG frames -> <canvas> via createImageBitmap,
  // zero React re-renders per frame, zero OS subprocesses for clicks/scrolls/typing).
  useEffect(() => {
    if (!isOpen || paused) {
      setWsConnected(false);
      setWsHasFrame(false);
      setStreamFps(0);
      return;
    }
    let closed = false;
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${proto}//${window.location.host}/api/sessions/${encodeURIComponent(sessionId)}/browser/stream`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = 'arraybuffer';
    wsRef.current = ws;
    fpsCounterRef.current = { frames: 0, since: Date.now() };

    const paintBuffer = (buf: ArrayBuffer) => {
      if (closed) return;
      if (decodingRef.current) {
        // Drop intermediate stale frame instead of building decode backlog.
        pendingJpegRef.current = buf;
        return;
      }
      decodingRef.current = true;
      const blob = new Blob([buf], { type: 'image/jpeg' });
      createImageBitmap(blob)
        .then((bmp) => {
          const cv = streamCanvasRef.current;
          if (!closed && cv) {
            if (cv.width !== bmp.width || cv.height !== bmp.height) {
              cv.width = bmp.width;
              cv.height = bmp.height;
            }
            const ctx = cv.getContext('2d');
            if (ctx) {
              ctx.drawImage(bmp, 0, 0);
            }
            setWsHasFrame((prev) => (prev ? prev : true));
            const counter = fpsCounterRef.current;
            counter.frames += 1;
            const elapsed = Date.now() - counter.since;
            if (elapsed >= 1000) {
              setStreamFps(Math.round((counter.frames * 1000) / elapsed));
              counter.frames = 0;
              counter.since = Date.now();
            }
          }
          bmp.close();
        })
        .catch(() => {})
        .finally(() => {
          decodingRef.current = false;
          const queued = pendingJpegRef.current;
          if (queued && !closed) {
            pendingJpegRef.current = null;
            paintBuffer(queued);
          }
        });
    };

    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        paintBuffer(ev.data);
        return;
      }
      if (typeof ev.data === 'string') {
        try {
          const msg = JSON.parse(ev.data) as {
            type?: string;
            connected?: boolean;
            url?: string;
            title?: string;
          };
          if (msg.type === 'status') {
            setWsConnected(Boolean(msg.connected));
            if (msg.url) {
              setCurrentUrl(msg.url);
              setUrlInput(msg.url);
            }
            if (msg.title) setPageTitle(msg.title);
          } else if (msg.type === 'meta' && msg.url) {
            setCurrentUrl(msg.url);
            setUrlInput(msg.url);
          }
        } catch {
          // ignore malformed control frame
        }
      }
    };
    ws.onclose = () => {
      if (wsRef.current === ws) wsRef.current = null;
      if (!closed) {
        setWsConnected(false);
        setWsHasFrame(false);
        setStreamFps(0);
      }
    };
    ws.onerror = () => {
      if (!closed) setWsConnected(false);
    };

    return () => {
      closed = true;
      pendingJpegRef.current = null;
      if (wsRef.current === ws) wsRef.current = null;
      try {
        ws.close();
      } catch {
        // ignore
      }
    };
  }, [isOpen, paused, sessionId]);

  const sendWs = useCallback((msg: Record<string, unknown>): boolean => {
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;
    try {
      ws.send(JSON.stringify(msg));
      return true;
    } catch {
      return false;
    }
  }, []);

  // Low-cost revision sync: poll only the in-memory `/state` endpoint (zero Chrome
  // eval or screenshot subprocesses). Fetch a frame screenshot only when `revision`
  // actually changed (e.g. Luna's `browser` tool acted on the tab), or every 5s when
  // the user explicitly enables `Live` mode for continuous HMR preview.
  useEffect(() => {
    if (!isOpen || paused) return;
    // When the live CDP WebSocket stream is connected in browse mode, Chromium
    // pushes every paint automatically — no polling screenshots needed.
    if (wsConnected && mode === 'browse' && !livePoll) return;
    const intervalMs = livePoll ? 5000 : 2500;
    const timer = window.setInterval(() => {
      if (
        document.hidden ||
        busyRef.current ||
        drainingRef.current ||
        refreshingRef.current ||
        dragStartRef.current ||
        interactionQueueRef.current.length > 0
      ) {
        return;
      }
      const sid = sessionIdRef.current;
      refreshingRef.current = true;
      const task = livePoll
        ? api.browserFrame(sid).then((frame) => {
            if (sessionIdRef.current === sid && !drainingRef.current && !busyRef.current) {
              applyFrame(frame);
            }
          })
        : api.browserState(sid).then((st) => {
            if (
              sessionIdRef.current !== sid ||
              drainingRef.current ||
              busyRef.current
            ) {
              return;
            }
            if (!st.open) {
              setIsOpen(false);
              setFrameImg(null);
              lastRevisionRef.current = st.revision ?? 0;
              return;
            }
            if ((st.revision ?? 0) !== lastRevisionRef.current) {
              return api.browserFrame(sid).then((frame) => {
                if (sessionIdRef.current === sid && !drainingRef.current && !busyRef.current) {
                  applyFrame(frame);
                }
              });
            }
          });
      task
        .catch(() => {
          // Transient poll failures are ignored; explicit user actions surface errors.
        })
        .finally(() => {
          refreshingRef.current = false;
        });
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [isOpen, paused, livePoll, wsConnected, mode, applyFrame]);

  const confirmDiscardChanges = (actionLabel: string): boolean => {
    if (changes.length === 0) return true;
    return window.confirm(
      `You have ${changes.length} unsaved visual edit${changes.length === 1 ? '' : 's'} in the page preview. ${actionLabel} will discard them until applied to source. Continue?`,
    );
  };

  const drainInteractionQueue = useCallback(async () => {
    if (drainingRef.current) return;
    drainingRef.current = true;
    setBusy(true);
    try {
      while (interactionQueueRef.current.length > 0) {
        const sid = sessionIdRef.current;
        const first = interactionQueueRef.current.shift()!;
        let payload: QueuedInteraction = first;
        if (first.kind === 'type') {
          let combined = first.text;
          while (
            interactionQueueRef.current.length > 0 &&
            interactionQueueRef.current[0].kind === 'type'
          ) {
            const next = interactionQueueRef.current.shift()!;
            if (next.kind === 'type') combined += next.text;
          }
          payload = { kind: 'type', text: combined };
        }
        try {
          const frame = await api.browserInteract(sid, payload);
          if (sessionIdRef.current === sid) applyFrame(frame);
        } catch (err) {
          if (sessionIdRef.current === sid) {
            setError(err instanceof Error ? err.message : String(err));
          }
          break;
        }
      }
    } finally {
      drainingRef.current = false;
      setBusy(false);
    }
  }, [applyFrame]);

  const enqueueInteraction = useCallback(
    (item: QueuedInteraction) => {
      interactionQueueRef.current.push(item);
      void drainInteractionQueue();
    },
    [drainInteractionQueue],
  );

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
    if (isOpen && !confirmDiscardChanges('Navigating to another URL')) return;
    setBusy(true);
    setError(null);
    setPendingCapture(null);
    interactionQueueRef.current = [];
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
    const label = action === 'reload' ? 'Reloading' : action === 'back' ? 'Going back' : 'Going forward';
    if (!confirmDiscardChanges(label)) return;
    setBusy(true);
    setError(null);
    interactionQueueRef.current = [];
    try {
      const frame = await api.browserNav(sessionId, action);
      applyFrame(frame);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleCloseTab = async () => {
    if (isOpen && !confirmDiscardChanges('Closing this browser tab')) return;
    interactionQueueRef.current = [];
    setBusy(true);
    setError(null);
    try {
      await api.browserClose(sessionId);
      setIsOpen(false);
      setFrameImg(null);
      setCurrentUrl('');
      setPageTitle('');
      setSelectedEl(null);
      setChanges([]);
      setPendingCapture(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleClosePanel = async () => {
    if (isOpen) {
      if (!confirmDiscardChanges('Closing the browser panel')) return;
      interactionQueueRef.current = [];
      try {
        await api.browserClose(sessionId);
      } catch {
        // Still close the UI panel even if daemon cleanup already exited.
      }
      setIsOpen(false);
      setFrameImg(null);
      setSelectedEl(null);
      setChanges([]);
    }
    onClose();
  };

  const handleViewportChange = async (value: string) => {
    const preset = VIEWPORT_PRESETS.find((p) => p.label === value);
    if (!preset) return;
    setViewport({ width: preset.width, height: preset.height });
    if (!isOpen) return;
    if (sendWs({ kind: 'resize', width: preset.width, height: preset.height })) {
      return;
    }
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

  const handleApplyVisualEdits = async (note: string, sendNow: boolean) => {
    setBusy(true);
    setError(null);
    try {
      const res = await api.browserEditorApply(sessionId, note);
      if (sendNow && onSendCapture) {
        onSendCapture(res.context_markdown, [res.image]);
        onNotify?.(`Sent ${res.changes.length} visual edit(s) to Luna.`, 'info');
      } else {
        onAttachCapture({
          id: `browser-apply-${Date.now()}`,
          image: res.image,
          contextMarkdown: res.context_markdown,
        });
        onNotify?.(`Attached ${res.changes.length} visual edit(s) to composer.`, 'info');
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleMouseDown = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!isOpen || e.button !== 0) return;
    const pt = toViewportCoords(e);
    if (mode === 'capture-region' || mode === 'edit') {
      if (busy) return;
      dragStartRef.current = pt;
      if (mode === 'capture-region') {
        setRegionBox({ x: pt.x, y: pt.y, w: 0, h: 0 });
      } else {
        const inSelected = Boolean(
          selectedEl &&
            pt.x >= selectedEl.rect.x &&
            pt.x <= selectedEl.rect.x + selectedEl.rect.width &&
            pt.y >= selectedEl.rect.y &&
            pt.y <= selectedEl.rect.y + selectedEl.rect.height,
        );
        dragStartedInSelectedRef.current = inSelected;
        setDragDelta({ dx: 0, dy: 0 });
      }
    }
  };

  const handleMouseMove = (e: React.MouseEvent<HTMLDivElement>) => {
    const pt = toViewportCoords(e);
    if (!dragStartRef.current) {
      if (mode === 'browse' && wsLiveRef.current) {
        const now = performance.now();
        if (now - lastMoveSentRef.current >= 16) {
          lastMoveSentRef.current = now;
          sendWs({ kind: 'move', x: pt.x, y: pt.y });
        }
      }
      return;
    }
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
    if (!isOpen || e.button !== 0) return;
    const pt = toViewportCoords(e);
    const start = dragStartRef.current;
    dragStartRef.current = null;

    if (mode === 'capture-region' && start) {
      if (busy) return;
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
      dragStartedInSelectedRef.current = false;
      setDragDelta(null);
      if (busy) return;
      setBusy(true);
      setError(null);
      try {
        if (Math.abs(dx) >= 4 || Math.abs(dy) >= 4) {
          // Always select the element under drag start so dragging a different
          // element never moves a previously selected one.
          const selectedFrame = await api.browserEditorSelect(sessionId, start.x, start.y);
          const targetSelector = selectedFrame.element?.selector;
          const frame = await api.browserEditorEdit(sessionId, {
            action: 'move',
            selector: targetSelector,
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
      if (busy) return;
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

    // Browse mode: instant zero-subprocess CDP click when streaming, HTTP queue fallback otherwise.
    canvasRef.current?.focus();
    setError(null);
    if (wsLiveRef.current && sendWs({ kind: 'click', x: pt.x, y: pt.y, button: 'left' })) {
      return;
    }
    enqueueInteraction({ kind: 'click', x: pt.x, y: pt.y });
  };

  const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    if (!isOpen || mode !== 'browse') return;
    const pt = toViewportCoords(e);
    if (wsLiveRef.current && sendWs({ kind: 'wheel', x: pt.x, y: pt.y, dx: e.deltaX, dy: e.deltaY })) {
      return;
    }
    enqueueInteraction({ kind: 'wheel', x: pt.x, y: pt.y, dx: e.deltaX, dy: e.deltaY });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!isOpen || mode !== 'browse') return;
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const special = ['Enter', 'Backspace', 'Tab', 'Escape', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Delete'];
    if (special.includes(e.key)) {
      e.preventDefault();
      if (wsLiveRef.current && sendWs({ kind: 'press', key: e.key })) return;
      enqueueInteraction({ kind: 'press', key: e.key });
    } else if (e.key.length === 1) {
      e.preventDefault();
      if (wsLiveRef.current && sendWs({ kind: 'type', text: e.key })) return;
      enqueueInteraction({ kind: 'type', text: e.key });
    }
  };

  const submitPendingCapture = (sendNow: boolean) => {
    if (!pendingCapture) return;
    const note = captureNote.trim();
    const ctx = note
      ? `${pendingCapture.context_markdown}\nNote: ${note}`
      : pendingCapture.context_markdown;
    if (sendNow && onSendCapture) {
      onSendCapture(ctx, [pendingCapture.image]);
      onNotify?.('Sent captured UI to Luna.', 'info');
    } else {
      onAttachCapture({
        id: `browser-cap-${Date.now()}`,
        image: pendingCapture.image,
        contextMarkdown: ctx,
      });
      onNotify?.('Captured UI attached to composer.', 'info');
    }
    setPendingCapture(null);
    setCaptureNote('');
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
    mode === 'edit' && dragDelta && selectedEl && dragStartedInSelectedRef.current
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

        {isOpen && (
          <button
            type="button"
            className="browser-icon-btn"
            disabled={busy}
            onClick={() => void handleCloseTab()}
            title="Shut down this browser tab"
          >
            <Power size={13} />
          </button>
        )}
        {!embedded && (
          <>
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
              onClick={() => void handleClosePanel()}
              title="Close browser panel and shut down tab"
            >
              <X size={14} />
            </button>
          </>
        )}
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

        <div className="browser-mode-group">
          <label
            className="browser-public-toggle"
            title="Continuously poll screenshots every 5s for HMR changes (off by default; Luna tool updates always sync cheaply)"
          >
            <input
              type="checkbox"
              checked={livePoll}
              onChange={(e) => setLivePoll(e.target.checked)}
            />
            Live (5s)
          </label>
          <label className="browser-public-toggle" title="Allow opening public non-local URLs">
            <input
              type="checkbox"
              checked={allowPublic}
              onChange={(e) => setAllowPublic(e.target.checked)}
            />
            Public sites
          </label>
        </div>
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
              onWheel={handleWheel}
              onKeyDown={handleKeyDown}
            >
              <canvas
                ref={streamCanvasRef}
                className="browser-frame-canvas"
                style={{
                  display: mode === 'browse' && wsHasFrame ? 'block' : 'none',
                }}
              />
              {!(mode === 'browse' && wsHasFrame) && (
                <img
                  src={frameImg}
                  alt={pageTitle || currentUrl || 'Browser preview'}
                  className="browser-frame-img"
                  draggable={false}
                />
              )}
              {mode === 'browse' && wsConnected && (
                <div className="browser-live-badge" title="Direct CDP WebSocket screencast (zero-subprocess input)">
                  <span className="browser-live-dot" />
                  <span>LIVE{streamFps > 0 ? ` · ${streamFps} fps` : ''}</span>
                </div>
              )}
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
                onKeyDown={(e) => e.key === 'Enter' && submitPendingCapture(false)}
                autoFocus
              />
              <div className="browser-capture-actions">
                <button
                  type="button"
                  className="browser-mode-btn"
                  onClick={() => submitPendingCapture(false)}
                >
                  <Paperclip size={12} /> Attach
                </button>
                {onSendCapture && (
                  <button
                    type="button"
                    className="browser-mode-btn primary"
                    onClick={() => submitPendingCapture(true)}
                  >
                    <Send size={12} /> Send now
                  </button>
                )}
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
            onApply={(note, sendNow) => void handleApplyVisualEdits(note, sendNow)}
          />
        )}
      </div>
    </div>
  );
};
