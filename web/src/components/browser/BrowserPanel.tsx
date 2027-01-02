import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Crop,
  Globe,
  LoaderCircle,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointer2,
  MousePointerClick,
  Move,
  Plus,
  Power,
  RotateCw,
  X,
  Zap,
} from 'lucide-react';
import { api } from '../../api';
import { BrowserInspector } from './BrowserInspector';
import { DEVICES, DeviceSwitcher, type DeviceOption } from './DeviceSwitcher';
import { RadialToolMenu } from './RadialToolMenu';
import type {
  BrowserCapturePayload,
  BrowserEditRequest,
  BrowserElementInfo,
  BrowserEngine,
  BrowserFramePayload,
  BrowserMode,
  BrowserPendingAttachment,
  BrowserViewport,
  BrowserVisualChange,
} from './types';
import './browser.css';

// Legacy size-only presets, still understood when restoring an older
// session draft (`viewportPreset: '390×844'`); the device switcher below
// supersedes them for new picks.
const LEGACY_VIEWPORT_PRESETS: Record<string, { width: number; height: number; fit?: boolean }> = {
  Fit: { width: 0, height: 0, fit: true },
  '1280×800': { width: 1280, height: 800 },
  '1024×680': { width: 1024, height: 680 },
  '768×1024': { width: 768, height: 1024 },
  '390×844': { width: 390, height: 844 },
};

const DEV_SERVER_PRESETS = [
  'http://localhost:5173',
  'http://localhost:3000',
  'http://localhost:8080',
  'http://127.0.0.1:8082',
];

const MOD_ALT = 1;
const MOD_CTRL = 2;
const MOD_META = 4;
const MOD_SHIFT = 8;

function eventModifiers(e: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): number {
  return (
    (e.altKey ? MOD_ALT : 0) |
    (e.ctrlKey ? MOD_CTRL : 0) |
    (e.metaKey ? MOD_META : 0) |
    (e.shiftKey ? MOD_SHIFT : 0)
  );
}

function isLocalLikeUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return true;
  const normalized = trimmed.includes('://') ? trimmed : `http://${trimmed}`;
  try {
    const u = new URL(normalized);
    const host = u.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    if (host === 'localhost' || host.endsWith('.localhost') || host.endsWith('.local')) return true;
    if (host === '127.0.0.1' || host === '::1') return true;
    if (/^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host)) return true;
    return false;
  } catch {
    return false;
  }
}

function formatBridgeCaptureMarkdown(
  mode: 'element' | 'region',
  url: string,
  title: string,
  rect: { x: number; y: number; width: number; height: number },
  element: BrowserElementInfo | null,
): string {
  const MAX_TEXT = 120;
  const MAX_HTML = 320;
  const page = url || title;
  const sel = element?.selector || '';
  const lines: string[] = [
    sel
      ? `[${mode}] \`${sel}\` (${Math.round(rect.width)}×${Math.round(rect.height)}) — ${page}`
      : `[${mode}] (${Math.round(rect.width)}×${Math.round(rect.height)}) — ${page}`,
  ];
  if (element) {
    const meta: string[] = [];
    if (element.src) meta.push(`Src: ${element.src}`);
    if (element.href) meta.push(`Href: ${element.href}`);
    if (element.aria_label) meta.push(`Aria-label: "${element.aria_label}"`);
    if (meta.length) lines.push(meta.join(' · '));
    if (element.text) {
      const t = element.text.trim();
      lines.push(`Text: "${t.length > MAX_TEXT ? `${t.slice(0, MAX_TEXT)}…` : t}"`);
    }
    const styles = element.styles ?? {};
    const skip = new Set(['0px', '0', 'none', 'normal', 'auto', 'static', 'visible', 'rgba(0, 0, 0, 0)']);
    const useful = Object.entries(styles)
      .filter(([k, v]) => {
        if (!v || skip.has(v.trim())) return false;
        if (k === 'opacity' && v.trim() === '1') return false;
        if (/^margin(Top|Right|Bottom|Left)$/.test(k) && 'margin' in styles) return false;
        if (/^padding(Top|Right|Bottom|Left)$/.test(k) && 'padding' in styles) return false;
        if ((k === 'rowGap' || k === 'columnGap') && 'gap' in styles) return false;
        return true;
      })
      .slice(0, 8)
      .sort(([a], [b]) => a.localeCompare(b));
    if (useful.length) {
      lines.push(`Styles: ${useful.map(([k, v]) => `${k}: ${v}`).join('; ')}`);
    }
    if (element.outer_html) {
      const compact = element.outer_html.replace(/\s+/g, ' ').trim();
      const isIcon = element.tag === 'svg' || element.tag === 'img' || compact.includes('<svg');
      if (isIcon || compact.length <= MAX_HTML) {
        const clipped = compact.length > MAX_HTML ? `${compact.slice(0, MAX_HTML)}…` : compact;
        lines.push(`\`\`\`html\n${clipped}\n\`\`\``);
      }
    }
  }
  return lines.join('\n');
}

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
  isAgentWorking?: boolean;
}

type QueuedInteraction =
  | { kind: 'click'; x: number; y: number }
  | { kind: 'wheel'; x: number; y: number; dx: number; dy: number }
  | { kind: 'press'; key: string }
  | { kind: 'type'; text: string };

interface QueuedComment {
  id: string;
  note: string;
  label: string;
  selector?: string;
  rect?: { x: number; y: number; width: number; height: number };
  scrollX?: number;
  scrollY?: number;
  contextMarkdown: string;
  images: string[];
}

interface ActiveTaskMarker {
  id: string;
  index: number;
  selector?: string;
  rect?: { x: number; y: number; width: number; height: number };
  scrollX?: number;
  scrollY?: number;
  status: 'queued' | 'working' | 'done';
}

type DeliveryMode = 'queue' | 'auto';

interface BridgeSnapshotMsg {
  __lunaBridge: true;
  token: string;
  type: 'ready' | 'meta' | 'snapshot' | 'captured' | 'shortcut' | 'scroll' | 'error';
  name?: string;
  x?: number;
  y?: number;
  url?: string;
  title?: string;
  scrollX?: number;
  scrollY?: number;
  viewport?: BrowserViewport;
  element?: BrowserElementInfo | null;
  changes?: BrowserVisualChange[];
  changes_count?: number;
  mode?: 'element' | 'region' | BrowserMode;
  rect?: { x: number; y: number; width: number; height: number };
  message?: string;
}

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
  isAgentWorking = false,
}) => {
  const [available, setAvailable] = useState(true);
  const [isOpen, setIsOpen] = useState(false);
  const [engine, setEngine] = useState<BrowserEngine>('native');
  const [urlInput, setUrlInput] = useState('http://localhost:5173');
  const [currentUrl, setCurrentUrl] = useState('');
  const [pageTitle, setPageTitle] = useState('');
  const [deviceId, setDeviceId] = useState<string>('fit');
  const [deviceMenuOpen, setDeviceMenuOpen] = useState(false);
  const [deviceRotated, setDeviceRotated] = useState(false);
  const [viewport, setViewport] = useState<BrowserViewport>({ width: 1280, height: 800 });
  const [iframeUrl, setIframeUrl] = useState<string | null>(null);
  const [proxyOrigin, setProxyOrigin] = useState<string | null>(null);
  const [bridgeToken, setBridgeToken] = useState<string | null>(null);
  const [iframeNavKey, setIframeNavKey] = useState(0);
  const [literalFullscreen, setLiteralFullscreen] = useState(false);
  const [isOsFullscreen, setIsOsFullscreen] = useState(false);
  const [radialOpen, setRadialOpen] = useState(false);
  const radialOpenRef = useRef(false);
  radialOpenRef.current = radialOpen;
  const [radialAnchor, setRadialAnchor] = useState({ x: 240, y: 240 });
  const [containerSize, setContainerSize] = useState({ w: 600, h: 500 });
  const [stageSize, setStageSize] = useState({ w: 600, h: 500 });
  const bodyRef = useRef<HTMLDivElement>(null);
  const [frameImg, setFrameImg] = useState<string | null>(null);
  const [mode, setMode] = useState<BrowserMode>('browse');
  const [busy, setBusy] = useState(false);
  const [capturePendingShot, setCapturePendingShot] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedEl, setSelectedEl] = useState<BrowserElementInfo | null>(null);
  const [changes, setChanges] = useState<BrowserVisualChange[]>([]);
  const [pendingCapture, setPendingCapture] = useState<BrowserCapturePayload | null>(null);
  const [captureNote, setCaptureNote] = useState('');
  const [pastedImages, setPastedImages] = useState<string[]>([]);
  const [commentQueue, setCommentQueue] = useState<QueuedComment[]>([]);
  const [activeMarkers, setActiveMarkers] = useState<ActiveTaskMarker[]>([]);
  const [queueOpen, setQueueOpen] = useState(false);
  const [modeMenuOpen, setModeMenuOpen] = useState(false);
  const [deliveryMode, setDeliveryMode] = useState<DeliveryMode>(() => {
    try {
      return localStorage.getItem('luna.browserDeliveryMode.v1') === 'auto' ? 'auto' : 'queue';
    } catch {
      return 'queue';
    }
  });
  const captureNoteRef = useRef('');
  const prevWorkingRef = useRef(isAgentWorking);
  const markersPayloadRef = useRef<ActiveTaskMarker[]>([]);
  captureNoteRef.current = captureNote;
  const pendingCaptureRef = useRef<BrowserCapturePayload | null>(null);
  pendingCaptureRef.current = pendingCapture;
  const [livePoll, setLivePoll] = useState(false);
  const [wsConnected, setWsConnected] = useState(false);
  const [wsHasFrame, setWsHasFrame] = useState(false);
  const [streamFps, setStreamFps] = useState<number>(0);

  const iframeRef = useRef<HTMLIFrameElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLDivElement>(null);
  const streamCanvasRef = useRef<HTMLCanvasElement>(null);
  const canvasCtxRef = useRef<CanvasRenderingContext2D | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const wsLiveRef = useRef(false);
  wsLiveRef.current = wsConnected && wsHasFrame;
  const scrollPosRef = useRef({ x: 0, y: 0 });
  const bridgeTokenRef = useRef<string | null>(null);
  bridgeTokenRef.current = bridgeToken;
  const proxyOriginRef = useRef<string | null>(null);
  proxyOriginRef.current = proxyOrigin;
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;
  const modeRef = useRef(mode);
  modeRef.current = mode;

  // CDP rAF coalescing refs.
  const pendingMoveRef = useRef<{ x: number; y: number; modifiers: number } | null>(null);
  const moveRafRef = useRef(0);
  const pendingWheelRef = useRef<{ x: number; y: number; dx: number; dy: number; modifiers: number } | null>(null);
  const wheelRafRef = useRef(0);
  const cdpPressedRef = useRef(false);
  const fpsCounterRef = useRef({ frames: 0, since: Date.now() });
  const decodingRef = useRef(false);
  const pendingJpegRef = useRef<ArrayBuffer | null>(null);
  const dragStartRef = useRef<{ x: number; y: number } | null>(null);
  const dragStartedInSelectedRef = useRef(false);
  const [regionBox, setRegionBox] = useState<{ x: number; y: number; w: number; h: number } | null>(null);
  const [dragDelta, setDragDelta] = useState<{ dx: number; dy: number } | null>(null);

  // Serialized FIFO HTTP interaction queue fallback (when CDP WS is unavailable).
  const interactionQueueRef = useRef<QueuedInteraction[]>([]);
  const drainingRef = useRef(false);
  const busyRef = useRef(false);
  busyRef.current = busy;
  const refreshingRef = useRef(false);
  const lastRevisionRef = useRef<number>(0);
  const lastNavSeqRef = useRef<number>(0);
  const handleApplyRef = useRef<(note: string, sendNow: boolean) => Promise<void>>(async () => {});
  useEffect(() => {
    try {
      localStorage.setItem('luna.browserDeliveryMode.v1', deliveryMode);
    } catch {
      // ignore storage errors
    }
  }, [deliveryMode]);

  // Flip working markers to a brief green check flash when Luna finishes her turn.
  useEffect(() => {
    const wasWorking = prevWorkingRef.current;
    prevWorkingRef.current = isAgentWorking;
    if (wasWorking && !isAgentWorking) {
      setActiveMarkers((prev) =>
        prev.some((m) => m.status === 'working')
          ? prev.map((m) => (m.status === 'working' ? { ...m, status: 'done' } : m))
          : prev,
      );
      const t = window.setTimeout(() => {
        setActiveMarkers((prev) => prev.filter((m) => m.status !== 'done'));
      }, 1600);
      return () => window.clearTimeout(t);
    }
    return undefined;
  }, [isAgentWorking]);

  const draftCacheKey = `luna-browser-draft-${sessionId}`;
  const queueCacheKey = `luna-browser-queue-${sessionId}`;
  const markersCacheKey = `luna-browser-markers-${sessionId}`;
  const draftHydratedKeyRef = useRef<string | null>(null);
  const queueHydratedKeyRef = useRef<string | null>(null);
  const markersHydratedKeyRef = useRef<string | null>(null);

  // Persist active working markers across Luna-triggered reloads / restarts.
  useEffect(() => {
    try {
      const raw = sessionStorage.getItem(markersCacheKey);
      if (raw) {
        const parsed = JSON.parse(raw) as ActiveTaskMarker[];
        if (Array.isArray(parsed)) setActiveMarkers(parsed);
      } else {
        setActiveMarkers([]);
      }
    } catch {
      setActiveMarkers([]);
    }
    markersHydratedKeyRef.current = markersCacheKey;
  }, [markersCacheKey]);

  useEffect(() => {
    if (markersHydratedKeyRef.current !== markersCacheKey) return;
    try {
      sessionStorage.setItem(markersCacheKey, JSON.stringify(activeMarkers));
    } catch {
      // ignore storage quota errors
    }
  }, [markersCacheKey, activeMarkers]);

  // Restore queued batch comments across reloads and tab switches.
  useEffect(() => {
    try {
      const raw = sessionStorage.getItem(queueCacheKey);
      if (raw) {
        const parsed = JSON.parse(raw) as QueuedComment[];
        if (Array.isArray(parsed)) setCommentQueue(parsed);
      } else {
        setCommentQueue([]);
      }
    } catch {
      setCommentQueue([]);
    }
    queueHydratedKeyRef.current = queueCacheKey;
  }, [queueCacheKey]);

  useEffect(() => {
    if (queueHydratedKeyRef.current !== queueCacheKey) return;
    try {
      sessionStorage.setItem(queueCacheKey, JSON.stringify(commentQueue));
    } catch {
      // ignore storage quota errors
    }
  }, [queueCacheKey, commentQueue]);

  const postToBridge = useCallback((type: string, extra?: Record<string, unknown>) => {
    const win = iframeRef.current?.contentWindow;
    const tok = bridgeTokenRef.current;
    if (!win || !tok) return false;
    try {
      win.postMessage({ __lunaBridge: true, token: tok, type, ...extra }, '*');
      return true;
    } catch {
      return false;
    }
  }, []);

  // Build and sync lightweight GPU markers + animated Luna cursor to the live iframe.
  useEffect(() => {
    const queuedMarkers: ActiveTaskMarker[] = commentQueue.map((item, idx) => ({
      id: item.id,
      index: idx + 1,
      selector: item.selector,
      rect: item.rect,
      scrollX: item.scrollX,
      scrollY: item.scrollY,
      status: 'queued',
    }));
    const combined = [...queuedMarkers, ...activeMarkers];
    markersPayloadRef.current = combined;
    if (engine === 'native' && isOpen && bridgeToken) {
      postToBridge('setMarkers', { markers: combined });
    }
  }, [commentQueue, activeMarkers, engine, isOpen, bridgeToken, postToBridge]);

  const applyFrame = useCallback((payload: BrowserFramePayload) => {
    setFrameImg(payload.image);
    setCurrentUrl(payload.url);
    setUrlInput(payload.url || 'http://localhost:5173');
    setPageTitle(payload.title);
    setViewport(payload.viewport);
    setIsOpen(payload.open);
    setSelectedEl(payload.element);
    setChanges(payload.changes ?? []);
    if (typeof payload.revision === 'number') {
      lastRevisionRef.current = payload.revision;
    }
  }, []);

  // Restore cached draft comment/capture, mode, viewport preset, and fullscreen across reloads.
  useEffect(() => {
    try {
      const raw = sessionStorage.getItem(draftCacheKey);
      if (raw) {
        const parsed = JSON.parse(raw) as {
          captureNote?: string;
          pendingCapture?: BrowserCapturePayload | null;
          mode?: BrowserMode;
          literalFullscreen?: boolean;
          viewportPreset?: string;
        };
        if (typeof parsed.captureNote === 'string') setCaptureNote(parsed.captureNote);
        if (parsed.pendingCapture) setPendingCapture(parsed.pendingCapture);
        if (parsed.mode) setMode(parsed.mode);
        if (typeof parsed.literalFullscreen === 'boolean') {
          setLiteralFullscreen(parsed.literalFullscreen);
        }
        if (typeof parsed.viewportPreset === 'string' && parsed.viewportPreset) {
          const legacy = LEGACY_VIEWPORT_PRESETS[parsed.viewportPreset];
          if (legacy?.fit || parsed.viewportPreset === 'Fit') setDeviceId('fit');
          else if (DEVICES.some((d) => d.id === parsed.viewportPreset)) setDeviceId(parsed.viewportPreset);
          else if (legacy) {
            const match = DEVICES.find((d) => d.width === legacy.width && d.height === legacy.height);
            if (match) setDeviceId(match.id);
          }
        }
      }
    } catch {
      // ignore corrupted sessionStorage entry
    }
    draftHydratedKeyRef.current = draftCacheKey;
  }, [draftCacheKey]);

  useEffect(() => {
    if (draftHydratedKeyRef.current !== draftCacheKey) return;
    try {
      sessionStorage.setItem(
        draftCacheKey,
        JSON.stringify({ captureNote, pendingCapture, mode, literalFullscreen, viewportPreset: deviceId }),
      );
    } catch {
      // ignore storage quota errors
    }
  }, [draftCacheKey, captureNote, pendingCapture, mode, literalFullscreen, deviceId]);

  // Toggle literal 100vw x 100vh fullscreen on <body> so no ancestor `contain`/`backdrop-filter`
  // traps `position: fixed`, and zero Luna headers/toolbars remain visible.
  useEffect(() => {
    if (literalFullscreen && !paused) {
      document.body.classList.add('luna-browser-fullscreen');
    } else {
      document.body.classList.remove('luna-browser-fullscreen');
    }
    return () => {
      document.body.classList.remove('luna-browser-fullscreen');
    };
  }, [literalFullscreen, paused]);

  useEffect(() => {
    const onFsChange = () => {
      setIsOsFullscreen(Boolean(document.fullscreenElement));
    };
    document.addEventListener('fullscreenchange', onFsChange);
    return () => document.removeEventListener('fullscreenchange', onFsChange);
  }, []);

  // Hydrate initial session state when switching chats.
  useEffect(() => {
    let cancelled = false;
    setError(null);
    setIframeUrl(null);
    setProxyOrigin(null);
    setBridgeToken(null);
    setSelectedEl(null);
    setChanges([]);
    interactionQueueRef.current = [];
    drainingRef.current = false;

    api
      .browserState(sessionId)
      .then((st) => {
        if (cancelled) return;
        setAvailable(st.available);
        setIsOpen(st.open);
        setViewport(st.viewport);
        lastRevisionRef.current = st.revision ?? 0;
        lastNavSeqRef.current = st.nav_seq ?? 0;
        if (!st.url) {
          setFrameImg(null);
          return;
        }
        setCurrentUrl(st.url);
        setUrlInput(st.url);
        setPageTitle(st.title);
        if (st.proxy_origin && st.bridge_token) {
          try {
            const u = new URL(st.url);
            setEngine('native');
            setProxyOrigin(st.proxy_origin);
            setBridgeToken(st.bridge_token);
            setIframeUrl(`${st.proxy_origin}${u.pathname}${u.search}${u.hash}`);
            return;
          } catch {
            // Fall through to CDP if URL fails to parse.
          }
        }
        if (st.is_local) {
          return api.browserProxyOpen(sessionId, st.url, st.allow_public).then((px) => {
            if (cancelled) return;
            setEngine('native');
            setProxyOrigin(px.proxy_origin);
            setBridgeToken(px.bridge_token);
            setIframeUrl(px.iframe_url);
            lastRevisionRef.current = px.revision;
          });
        }
        setEngine('cdp');
        return api.browserFrame(sessionId).then((frame) => {
          if (!cancelled) applyFrame(frame);
        });
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, applyFrame]);

  // Listen to authenticated postMessage events from the injected native-iframe bridge.
  useEffect(() => {
    if (engine !== 'native') return;
    const onMessage = (ev: MessageEvent) => {
      const msg = ev.data as BridgeSnapshotMsg | null;
      const tok = bridgeTokenRef.current;
      if (!msg || msg.__lunaBridge !== true || !tok || msg.token !== tok) return;
      if (proxyOriginRef.current && ev.origin !== proxyOriginRef.current) return;
      if (typeof msg.scrollX === 'number' || typeof msg.scrollY === 'number') {
        scrollPosRef.current = { x: msg.scrollX ?? 0, y: msg.scrollY ?? 0 };
      }
      if (msg.viewport) setViewport(msg.viewport);
      if (msg.type === 'ready') {
        if (msg.url) {
          setCurrentUrl(msg.url);
          setUrlInput(msg.url);
        }
        if (typeof msg.title === 'string') setPageTitle(msg.title);
        setSelectedEl(msg.element ?? null);
        setChanges(msg.changes ?? []);
        postToBridge('setMode', { mode: modeRef.current });
        if (markersPayloadRef.current.length > 0) {
          postToBridge('setMarkers', { markers: markersPayloadRef.current });
        }
        return;
      }
      if (msg.type === 'meta') {
        if (msg.url) {
          setCurrentUrl(msg.url);
          setUrlInput(msg.url);
        }
        if (typeof msg.title === 'string') setPageTitle(msg.title);
        void api.browserProxyMeta(sessionIdRef.current, {
          url: msg.url,
          title: msg.title,
          changes_count: msg.changes_count,
          viewport_width: msg.viewport?.width,
          viewport_height: msg.viewport?.height,
        });
        return;
      }
      if (msg.type === 'snapshot') {
        if (msg.url) {
          setCurrentUrl(msg.url);
          setUrlInput(msg.url);
        }
        if (typeof msg.title === 'string') setPageTitle(msg.title);
        setSelectedEl(msg.element ?? null);
        setChanges(msg.changes ?? []);
        void api.browserProxyMeta(sessionIdRef.current, {
          url: msg.url,
          title: msg.title,
          changes_count: msg.changes?.length ?? 0,
        });
        return;
      }
      if (msg.type === 'captured' && msg.rect) {
        const capMode: 'element' | 'region' = msg.mode === 'region' ? 'region' : 'element';
        const capUrl = msg.url || currentUrl;
        const capTitle = msg.title || pageTitle;
        const capEl = msg.element ?? null;
        const capRect = msg.rect;
        const immediateMd = formatBridgeCaptureMarkdown(capMode, capUrl, capTitle, capRect, capEl);
        setPastedImages([]);
        setPendingCapture({
          image: null,
          rect: capRect,
          element: capEl,
          url: capUrl,
          title: capTitle,
          context_markdown: immediateMd,
        });
        setCaptureNote('');
        setCapturePendingShot(true);
        const sid = sessionIdRef.current;
        void api
          .browserCapture(sid, {
            mode: capMode,
            x: capRect.x,
            y: capRect.y,
            width: capRect.width,
            height: capRect.height,
            element: capEl,
            url: capUrl,
            title: capTitle,
            viewport_width: msg.viewport?.width,
            viewport_height: msg.viewport?.height,
            scroll_x: msg.scrollX ?? 0,
            scroll_y: msg.scrollY ?? 0,
          })
          .then((res) => {
            if (sessionIdRef.current !== sid) return;
            setPendingCapture((prev) =>
              prev && prev.rect.x === capRect.x && prev.rect.y === capRect.y
                ? { ...prev, image: res.image, context_markdown: res.context_markdown }
                : prev,
            );
          })
          .catch(() => {
            // Keep rich live DOM capture context even if headless screenshot fails.
          })
          .finally(() => {
            setCapturePendingShot(false);
          });
        return;
      }
      if (msg.type === 'shortcut' && msg.name) {
        if (
          msg.name === 'mode' &&
          (msg.mode === 'browse' ||
            msg.mode === 'capture-element' ||
            msg.mode === 'capture-region' ||
            msg.mode === 'edit')
        ) {
          setMode(msg.mode);
        } else if (msg.name === 'toggleFullscreen') {
          setLiteralFullscreen((v) => !v);
        } else if (msg.name === 'spawnRadial') {
          const rect = bodyRef.current?.getBoundingClientRect();
          setContainerSize({ w: rect?.width ?? 600, h: rect?.height ?? 500 });
          setRadialAnchor({
            x: typeof msg.x === 'number' ? msg.x : (rect?.width ?? 600) / 2,
            y: typeof msg.y === 'number' ? msg.y : (rect?.height ?? 500) / 2,
          });
          setRadialOpen(true);
        } else if (msg.name === 'escape') {
          if (radialOpenRef.current) {
            setRadialOpen(false);
          } else if (pendingCaptureRef.current) {
            setPendingCapture(null);
            setCaptureNote('');
            setPastedImages([]);
          } else if (literalFullscreen) {
            setLiteralFullscreen(false);
          }
        } else if (msg.name === 'sendEdits') {
          void handleApplyRef.current('', true);
        }
        return;
      }
      if (msg.type === 'scroll') {
        if (pendingCaptureRef.current && !captureNoteRef.current.trim()) {
          setPendingCapture(null);
          setCaptureNote('');
        }
        return;
      }
      if (msg.type === 'error' && msg.message) {
        setError(msg.message);
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [engine, currentUrl, pageTitle, postToBridge]);

  // Global edit & navigation shortcuts when focus sits inside the BrowserPanel UI
  // (floating pill, toolbar, fullscreen overlay) rather than inside the iframe.
  useEffect(() => {
    if (!isOpen || paused) return;
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName?.toLowerCase();
      const typing =
        tag === 'input' || tag === 'textarea' || tag === 'select' || Boolean(target?.isContentEditable);
      const mod = e.ctrlKey || e.metaKey;
      const k = e.key.toLowerCase();

      if (e.key === 'Escape' && !typing) {
        if (radialOpen) {
          e.preventDefault();
          setRadialOpen(false);
        } else if (pendingCapture) {
          e.preventDefault();
          setPendingCapture(null);
          setCaptureNote('');
          setPastedImages([]);
        } else if (literalFullscreen) {
          e.preventDefault();
          setLiteralFullscreen(false);
          if (document.fullscreenElement) void document.exitFullscreen().catch(() => {});
        } else if (mode !== 'browse') {
          e.preventDefault();
          setMode('browse');
        }
        return;
      }
      if (mod && k === 'z' && !typing && mode === 'edit') {
        e.preventDefault();
        void handleEdit({ action: e.shiftKey ? 'redo' : 'undo' });
        return;
      }
      if (mod && k === 'y' && !typing && mode === 'edit') {
        e.preventDefault();
        void handleEdit({ action: 'redo' });
        return;
      }
      if (mod && e.key === 'Enter' && mode === 'edit' && changes.length > 0) {
        e.preventDefault();
        void handleApplyVisualEdits('', true);
        return;
      }
      if (typing || mod) return;
      if (e.shiftKey && k === 'f') {
        e.preventDefault();
        setLiteralFullscreen((v) => !v);
        return;
      }
      if (k === 'm') {
        e.preventDefault();
        const rect = bodyRef.current?.getBoundingClientRect();
        setContainerSize({ w: rect?.width ?? 600, h: rect?.height ?? 500 });
        setRadialAnchor({ x: (rect?.width ?? 600) / 2, y: (rect?.height ?? 500) / 2 });
        setRadialOpen((v) => !v);
        return;
      }
      if (k === 'v') {
        e.preventDefault();
        setMode('browse');
        return;
      }
      if (k === 'p') {
        e.preventDefault();
        setMode('capture-element');
        return;
      }
      if (k === 'r') {
        e.preventDefault();
        setMode('capture-region');
        return;
      }
      if (k === 'e') {
        e.preventDefault();
        setMode('edit');
        return;
      }
      if (mode === 'edit' && selectedEl) {
        const step = e.shiftKey ? 10 : 1;
        if (e.key === 'ArrowUp' && e.altKey) {
          e.preventDefault();
          void handleEdit({ action: 'reorder', selector: selectedEl.selector, delta: -1 });
        } else if (e.key === 'ArrowDown' && e.altKey) {
          e.preventDefault();
          void handleEdit({ action: 'reorder', selector: selectedEl.selector, delta: 1 });
        } else if (e.key === 'ArrowUp') {
          e.preventDefault();
          void handleEdit({ action: 'move', selector: selectedEl.selector, dx: 0, dy: -step });
        } else if (e.key === 'ArrowDown') {
          e.preventDefault();
          void handleEdit({ action: 'move', selector: selectedEl.selector, dx: 0, dy: step });
        } else if (e.key === 'ArrowLeft') {
          e.preventDefault();
          void handleEdit({ action: 'move', selector: selectedEl.selector, dx: -step, dy: 0 });
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          void handleEdit({ action: 'move', selector: selectedEl.selector, dx: step, dy: 0 });
        } else if (e.key === '[') {
          e.preventDefault();
          void handleEdit({ action: 'reorder', selector: selectedEl.selector, delta: -1 });
        } else if (e.key === ']') {
          e.preventDefault();
          void handleEdit({ action: 'reorder', selector: selectedEl.selector, delta: 1 });
        } else if (k === 'h') {
          e.preventDefault();
          void handleEdit({ action: 'toggle_hide', selector: selectedEl.selector });
        } else if (e.key === 'Delete' || e.key === 'Backspace') {
          e.preventDefault();
          void handleEdit({ action: 'delete', selector: selectedEl.selector });
        }
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [isOpen, paused, mode, selectedEl, changes.length, pendingCapture, literalFullscreen, radialOpen]);

  // Sync mode changes straight to the live iframe bridge (< 1 ms).
  useEffect(() => {
    if (engine === 'native' && isOpen && bridgeToken) {
      postToBridge('setMode', { mode });
    }
  }, [engine, isOpen, bridgeToken, mode, postToBridge]);

  // Direct CDP WebSocket live stream (fallback engine for public sites or manual CDP mode).
  useEffect(() => {
    if (engine !== 'cdp' || !isOpen || paused) {
      setWsConnected(false);
      setWsHasFrame(false);
      setStreamFps(0);
      canvasCtxRef.current = null;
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
              canvasCtxRef.current = cv.getContext('2d', { alpha: false, desynchronized: true });
            }
            const ctx =
              canvasCtxRef.current ??
              (canvasCtxRef.current = cv.getContext('2d', { alpha: false, desynchronized: true }));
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
      if (moveRafRef.current) cancelAnimationFrame(moveRafRef.current);
      if (wheelRafRef.current) cancelAnimationFrame(wheelRafRef.current);
      if (wsRef.current === ws) wsRef.current = null;
      try {
        ws.close();
      } catch {
        // ignore
      }
    };
  }, [engine, isOpen, paused, sessionId]);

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

  // Track the stage size so a fixed device viewport can be scaled to fit
  // the pane (deviceScale) and re-fits on window/pane resizes.
  useEffect(() => {
    const node = stageRef.current;
    if (!node || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect) setStageSize({ w: rect.width, h: rect.height });
    });
    ro.observe(node);
    return () => ro.disconnect();
  }, [engine, isOpen]);

  // Match CDP screencast resolution to actual pane size when using `Fit` device.
  useEffect(() => {
    if (engine !== 'cdp' || !wsConnected || deviceId !== 'fit') return;
    const node = stageRef.current;
    if (!node || typeof ResizeObserver === 'undefined') return;
    let timer = 0;
    const ro = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (!rect) return;
      const w = Math.max(320, Math.min(2560, Math.round(rect.width - 24)));
      const h = Math.max(320, Math.min(1800, Math.round(rect.height - 24)));
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        setViewport({ width: w, height: h });
        sendWs({ kind: 'resize', width: w, height: h, quality: 68 });
      }, 180);
    });
    ro.observe(node);
    return () => {
      window.clearTimeout(timer);
      ro.disconnect();
    };
  }, [engine, wsConnected, deviceId, sendWs]);

  // Non-passive wheel listener in CDP mode so scrolling never fights `.browser-stage`.
  useEffect(() => {
    if (engine !== 'cdp' || !isOpen || mode !== 'browse') return;
    const el = canvasRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) return;
      const x = Math.max(0, Math.min(viewport.width, ((e.clientX - rect.left) / rect.width) * viewport.width));
      const y = Math.max(0, Math.min(viewport.height, ((e.clientY - rect.top) / rect.height) * viewport.height));
      if (wsLiveRef.current) {
        const cur = pendingWheelRef.current;
        pendingWheelRef.current = {
          x,
          y,
          dx: (cur?.dx ?? 0) + e.deltaX,
          dy: (cur?.dy ?? 0) + e.deltaY,
          modifiers: eventModifiers(e),
        };
        if (!wheelRafRef.current) {
          wheelRafRef.current = requestAnimationFrame(() => {
            wheelRafRef.current = 0;
            const w = pendingWheelRef.current;
            pendingWheelRef.current = null;
            if (w) sendWs({ kind: 'wheel', ...w });
          });
        }
        return;
      }
      enqueueInteraction({ kind: 'wheel', x, y, dx: e.deltaX, dy: e.deltaY });
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [engine, isOpen, mode, viewport.width, viewport.height, sendWs]);

  // Lightweight live nav-sync poller for native iframe mode: detects when Luna's
  // `browser` tool executes reload/back/forward/open and reloads the live iframe
  // immediately WITHOUT blocking on unsaved edits or clearing user drafts.
  useEffect(() => {
    if (engine !== 'native' || !isOpen || paused) return;
    const timer = window.setInterval(() => {
      if (document.hidden || refreshingRef.current) return;
      const sid = sessionIdRef.current;
      refreshingRef.current = true;
      api
        .browserState(sid)
        .then((st) => {
          if (sessionIdRef.current !== sid) return;
          const nextSeq = st.nav_seq ?? 0;
          if (nextSeq === lastNavSeqRef.current) return;
          lastNavSeqRef.current = nextSeq;
          lastRevisionRef.current = st.revision ?? lastRevisionRef.current;
          const action = st.nav_action;
          if (action === 'open' && st.url && st.proxy_origin && st.bridge_token) {
            try {
              const u = new URL(st.url);
              setProxyOrigin(st.proxy_origin);
              setBridgeToken(st.bridge_token);
              setCurrentUrl(st.url);
              setUrlInput(st.url);
              setIframeUrl(`${st.proxy_origin}${u.pathname}${u.search}${u.hash}`);
              setIframeNavKey((k) => k + 1);
            } catch {
              // ignore malformed nav_url
            }
          } else if (action === 'reload' || action === 'back' || action === 'forward') {
            postToBridge('nav', { action, preserveCache: true });
            if (action === 'reload') {
              onNotify?.('Luna reloaded — drafts & edits preserved.', 'info');
            }
          }
        })
        .catch(() => {})
        .finally(() => {
          refreshingRef.current = false;
        });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [engine, isOpen, paused, postToBridge, onNotify]);

  // Low-cost revision sync (CDP mode only; native iframe uses real HMR natively).
  useEffect(() => {
    if (engine !== 'cdp' || !isOpen || paused) return;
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
            if (sessionIdRef.current !== sid || drainingRef.current || busyRef.current) return;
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
      task.catch(() => {}).finally(() => {
        refreshingRef.current = false;
      });
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [engine, isOpen, paused, livePoll, wsConnected, mode, applyFrame]);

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

  const openWithEngine = async (targetUrl: string, chosenEngine: BrowserEngine) => {
    setBusy(true);
    setError(null);
    setPendingCapture(null);
    setSelectedEl(null);
    setChanges([]);
    interactionQueueRef.current = [];
    try {
      if (chosenEngine === 'native') {
        const px = await api.browserProxyOpen(sessionId, targetUrl, true);
        setEngine('native');
        setProxyOrigin(px.proxy_origin);
        setBridgeToken(px.bridge_token);
        setIframeUrl(px.iframe_url);
        setIframeNavKey((k) => k + 1);
        setCurrentUrl(px.url);
        setUrlInput(px.url);
        setIsOpen(true);
        lastRevisionRef.current = px.revision;
      } else {
        setEngine('cdp');
        setIframeUrl(null);
        const frame = await api.browserOpen(sessionId, targetUrl, true);
        applyFrame(frame);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleOpenUrl = async (targetUrl?: string) => {
    const raw = (targetUrl ?? urlInput).trim();
    if (!raw) return;
    if (isOpen && !confirmDiscardChanges('Navigating to another URL')) return;
    const preferred: BrowserEngine = isLocalLikeUrl(raw) ? 'native' : 'cdp';
    await openWithEngine(raw, preferred);
  };

  const handleNav = async (action: 'back' | 'forward' | 'reload') => {
    // Non-blocking: the native iframe bridge caches edits, scroll, focus, selection,
    // and input drafts before reloading and restores them right after.
    if (engine === 'native' && postToBridge('nav', { action, preserveCache: true })) {
      return;
    }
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
      setIframeUrl(null);
      setProxyOrigin(null);
      setBridgeToken(null);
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
      setIframeUrl(null);
      setProxyOrigin(null);
      setBridgeToken(null);
      setFrameImg(null);
      setSelectedEl(null);
      setChanges([]);
    }
    onClose();
  };

  const handleEdit = async (req: BrowserEditRequest) => {
    // Instant 60fps live DOM edit via bridge in native mode (zero HTTP subprocesses).
    if (engine === 'native' && postToBridge('edit', { payload: req })) {
      return;
    }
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
      const inline =
        engine === 'native'
          ? {
              url: currentUrl,
              title: pageTitle,
              changes,
              viewport_width: viewport.width,
              viewport_height: viewport.height,
              scroll_x: scrollPosRef.current.x,
              scroll_y: scrollPosRef.current.y,
            }
          : undefined;
      const res = await api.browserEditorApply(sessionId, note, inline);
      if (sendNow && onSendCapture) {
        onSendCapture(res.context_markdown, res.image ? [res.image] : []);
        onNotify?.(`Sent ${res.changes.length} visual edit(s) to Luna.`, 'info');
      } else {
        onAttachCapture({
          id: `browser-apply-${Date.now()}`,
          image: res.image ?? '',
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
  handleApplyRef.current = handleApplyVisualEdits;

  const handleMouseDown = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!isOpen || engine !== 'cdp' || e.button !== 0) return;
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
      return;
    }
    canvasRef.current?.focus();
    cdpPressedRef.current = true;
    if (wsLiveRef.current) {
      sendWs({
        kind: 'mousedown',
        x: pt.x,
        y: pt.y,
        button: 'left',
        clickCount: e.detail || 1,
        modifiers: eventModifiers(e),
      });
    }
  };

  const handleMouseMove = (e: React.MouseEvent<HTMLDivElement>) => {
    if (engine !== 'cdp') return;
    const pt = toViewportCoords(e);
    if (!dragStartRef.current) {
      if (mode === 'browse' && wsLiveRef.current) {
        pendingMoveRef.current = { x: pt.x, y: pt.y, modifiers: eventModifiers(e) };
        if (!moveRafRef.current) {
          moveRafRef.current = requestAnimationFrame(() => {
            moveRafRef.current = 0;
            const m = pendingMoveRef.current;
            pendingMoveRef.current = null;
            if (m) sendWs({ kind: 'move', ...m });
          });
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
    if (!isOpen || engine !== 'cdp' || e.button !== 0) return;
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

    setError(null);
    if (wsLiveRef.current && cdpPressedRef.current) {
      cdpPressedRef.current = false;
      sendWs({
        kind: 'mouseup',
        x: pt.x,
        y: pt.y,
        button: 'left',
        clickCount: e.detail || 1,
        modifiers: eventModifiers(e),
      });
      return;
    }
    enqueueInteraction({ kind: 'click', x: pt.x, y: pt.y });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!isOpen || engine !== 'cdp' || mode !== 'browse') return;
    const modifiers = eventModifiers(e);
    const special = ['Enter', 'Backspace', 'Tab', 'Escape', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Delete'];
    if (special.includes(e.key)) {
      e.preventDefault();
      if (wsLiveRef.current && sendWs({ kind: 'press', key: e.key, modifiers })) return;
      enqueueInteraction({ kind: 'press', key: e.key });
    } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      if (wsLiveRef.current && sendWs({ kind: 'type', text: e.key })) return;
      enqueueInteraction({ kind: 'type', text: e.key });
    } else if (e.key.length === 1 && (e.ctrlKey || e.metaKey || e.altKey)) {
      if (wsLiveRef.current) {
        e.preventDefault();
        sendWs({ kind: 'press', key: e.key, modifiers });
      }
    }
  };

  const handleCapturePaste = (e: React.ClipboardEvent<HTMLInputElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i];
      if (!item.type.startsWith('image/')) continue;
      const file = item.getAsFile();
      if (!file) continue;
      e.preventDefault();
      const reader = new FileReader();
      reader.onload = () => {
        if (typeof reader.result === 'string') {
          setPastedImages((prev) => [...prev, reader.result as string].slice(0, 4));
        }
      };
      reader.readAsDataURL(file);
    }
  };

  const queuePendingCapture = () => {
    if (!pendingCapture) return;
    const note = captureNote.trim();
    const rawSel =
      pendingCapture.element?.selector ||
      `Region ${Math.round(pendingCapture.rect.width)}×${Math.round(pendingCapture.rect.height)}`;
    const shortSel = rawSel.split(' > ').slice(-1)[0] || rawSel;
    const imgs = [
      ...(pendingCapture.image ? [pendingCapture.image] : []),
      ...pastedImages,
    ];
    setCommentQueue((prev) => [
      ...prev,
      {
        id: `q-${Date.now()}-${prev.length}`,
        note: note || '(visual edit)',
        label: shortSel,
        selector: pendingCapture.element?.selector,
        rect: pendingCapture.rect,
        scrollX: scrollPosRef.current.x,
        scrollY: scrollPosRef.current.y,
        contextMarkdown: pendingCapture.context_markdown,
        images: imgs,
      },
    ]);
    onNotify?.('Added to queue.', 'info');
    setPendingCapture(null);
    setCaptureNote('');
    setPastedImages([]);
  };

  const runCommentQueue = useCallback(() => {
    const hasComments = commentQueue.length > 0;
    const hasEdits = changes.length > 0;
    if (!hasComments && !hasEdits) return;

    const sections: string[] = [];
    let idx = 1;
    for (const item of commentQueue) {
      const body =
        item.note && item.note !== '(visual edit)'
          ? `${idx}. ${item.note}\n${item.contextMarkdown}`
          : `${idx}. ${item.contextMarkdown}`;
      sections.push(body);
      idx += 1;
    }
    if (hasEdits) {
      const editLines = changes.map(
        (c) => `  - ${c.summary}${c.selector ? ` (\`${c.selector}\`)` : ''}`,
      );
      sections.push(`${idx}. Apply these visual edits to source code:\n${editLines.join('\n')}`);
    }

    const total = commentQueue.length + (hasEdits ? changes.length : 0);
    const combinedText = `Implement these ${total} UI edit${total === 1 ? '' : 's'} together:\n\n${sections.join('\n\n')}`;
    const combinedImages = commentQueue.flatMap((item) => item.images).slice(0, 6);

    // Promote all queued boxes to active `working` state so Luna's cursor animates on them.
    const working: ActiveTaskMarker[] = commentQueue.map((item, i) => ({
      id: item.id,
      index: i + 1,
      selector: item.selector,
      rect: item.rect,
      scrollX: item.scrollX,
      scrollY: item.scrollY,
      status: 'working',
    }));
    if (hasEdits && selectedEl?.selector) {
      working.push({
        id: `edits-${Date.now()}`,
        index: working.length + 1,
        selector: selectedEl.selector,
        rect: selectedEl.rect,
        scrollX: scrollPosRef.current.x,
        scrollY: scrollPosRef.current.y,
        status: 'working',
      });
    }
    setActiveMarkers(working);

    if (onSendCapture) {
      onSendCapture(combinedText, combinedImages);
      onNotify?.(`Sent ${total} queued edit${total === 1 ? '' : 's'} to Luna.`, 'info');
    } else {
      onAttachCapture({
        id: `browser-queue-${Date.now()}`,
        image: combinedImages[0] ?? '',
        contextMarkdown: combinedText,
      });
      onNotify?.(`Attached ${total} queued edit${total === 1 ? '' : 's'} to composer.`, 'info');
    }
    setCommentQueue([]);
    setQueueOpen(false);
  }, [commentQueue, changes, selectedEl, onSendCapture, onAttachCapture, onNotify]);

  const submitPendingCapture = () => {
    if (!pendingCapture) return;
    if (deliveryMode === 'queue') {
      queuePendingCapture();
      return;
    }
    const note = captureNote.trim();
    const ctx = note
      ? `${note}\n\n${pendingCapture.context_markdown}`
      : pendingCapture.context_markdown;
    const imgs = [
      ...(pendingCapture.image ? [pendingCapture.image] : []),
      ...pastedImages,
    ];
    // Mark immediately as active so Luna's animated cursor glides straight to it.
    setActiveMarkers([
      {
        id: `auto-${Date.now()}`,
        index: 1,
        selector: pendingCapture.element?.selector,
        rect: pendingCapture.rect,
        scrollX: scrollPosRef.current.x,
        scrollY: scrollPosRef.current.y,
        status: 'working',
      },
    ]);
    if (onSendCapture) {
      onSendCapture(ctx, imgs);
      onNotify?.('Steered to Luna.', 'info');
    } else {
      onAttachCapture({
        id: `browser-cap-${Date.now()}`,
        image: imgs[0] ?? '',
        contextMarkdown: ctx,
      });
      onNotify?.('Captured UI attached to composer.', 'info');
    }
    setPendingCapture(null);
    setCaptureNote('');
    setPastedImages([]);
  };

  const activeDevice: DeviceOption =
    DEVICES.find((d) => d.id === deviceId) ?? DEVICES[0];
  const isFit = Boolean(activeDevice.fit);
  const deviceW = deviceRotated ? activeDevice.height : activeDevice.width;
  const deviceH = deviceRotated ? activeDevice.width : activeDevice.height;
  const deviceMismatch = !isFit && (viewport.width !== deviceW || viewport.height !== deviceH);

  const applyDevice = useCallback(
    async (device: DeviceOption, rotated: boolean) => {
      const w = rotated ? device.height : device.width;
      const h = rotated ? device.width : device.height;
      if (device.fit) {
        // `Fit` re-enters the pane-size effect above (CDP) / fluid box (native).
        return;
      }
      setViewport({ width: w, height: h });
      if (engine === 'cdp') {
        sendWs({
          kind: 'resize',
          width: w,
          height: h,
          quality: 68,
          deviceScaleFactor: device.deviceScaleFactor ?? 1,
          mobile: device.mobile ?? false,
          hasTouch: device.hasTouch ?? false,
          userAgent: device.userAgent,
        });
      } else if (engine === 'native' && isOpen) {
        try {
          await api.browserViewport(sessionId, w, h);
        } catch {
          // Native iframe sizing is box-driven; a daemon rejection must not
          // strand the switcher (the framed box still shows the device size).
        }
      }
    },
    [engine, isOpen, sendWs, sessionId],
  );

  // Scale a fixed device viewport down to fit the pane (never upscale past
  // 1: physical pixels are already small on phones). The stage keeps its
  // scroll area; the shell is sized to the scaled footprint so layout and
  // hit-testing (which use the unscaled canvas rect) stay correct.
  const deviceScale = (() => {
    if (isFit) return 1;
    const availW = Math.max(280, stageSize.w - 48);
    const availH = Math.max(280, stageSize.h - 96);
    return Math.min(1, availW / deviceW, availH / deviceH);
  })();

  const selectDevice = (device: DeviceOption) => {
    setDeviceId(device.id);
    setDeviceRotated(false);
    void applyDevice(device, false);
  };

  const rotateDevice = () => {
    const next = !deviceRotated;
    setDeviceRotated(next);
    void applyDevice(activeDevice, next);
  };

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
    engine === 'cdp' && mode === 'edit' && dragDelta && selectedEl && dragStartedInSelectedRef.current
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

  const showNativeIframe = engine === 'native' && isOpen && Boolean(iframeUrl);
  const showEmpty = !showNativeIframe && !frameImg;

  const toggleOsFullscreen = async () => {
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else {
        setLiteralFullscreen(true);
        await document.documentElement.requestFullscreen();
      }
    } catch {
      // Fall back to literal 100vw x 100vh in-window fullscreen if blocked.
    }
  };

  const exitAllFullscreen = () => {
    setLiteralFullscreen(false);
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => {});
    }
  };

  return (
    <div className={`browser-panel ${literalFullscreen ? 'literal-fullscreen' : ''}`}>
      {literalFullscreen && (
        <div className="browser-fullscreen-pill">
          <button
            type="button"
            className="browser-fs-btn"
            onClick={() => void toggleOsFullscreen()}
            title={isOsFullscreen ? 'Exit monitor fullscreen' : 'Monitor fullscreen (hide browser chrome)'}
          >
            <Monitor size={12} />
          </button>
          <button
            type="button"
            className="browser-fs-btn"
            onClick={exitAllFullscreen}
            title="Exit fullscreen"
          >
            <Minimize2 size={12} />
            <span>Exit</span>
          </button>
        </div>
      )}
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

        <DeviceSwitcher
          devices={DEVICES}
          value={deviceId}
          open={deviceMenuOpen}
          onToggle={() => setDeviceMenuOpen((v) => !v)}
          onClose={() => setDeviceMenuOpen(false)}
          onSelect={selectDevice}
          onRotate={rotateDevice}
        />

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
        <button
          type="button"
          className="browser-icon-btn"
          disabled={!isOpen}
          onClick={() => setLiteralFullscreen(true)}
          title="Literal fullscreen (Shift+F — 100% viewport, no Luna headers)"
        >
          <Maximize2 size={13} />
        </button>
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

      {engine === 'cdp' && isOpen && (
        <div className="browser-modebar">
          <div className="browser-mode-group">
            <label
              className="browser-public-toggle"
              title="Continuously poll screenshots every 5s in CDP mode"
            >
              <input
                type="checkbox"
                checked={livePoll}
                onChange={(e) => setLivePoll(e.target.checked)}
              />
              Live (5s)
            </label>
          </div>
        </div>
      )}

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

      <div ref={bodyRef} className="browser-body">
        {!available && engine === 'cdp' ? (
          <div className="browser-empty">
            <Globe size={28} />
            <div className="browser-empty-title">agent-browser CLI not found</div>
            <div className="browser-empty-sub">
              Local dev servers still run at native 60fps without it. For public sites or raster
              screenshots, install <code>npm i -g agent-browser</code>.
            </div>
          </div>
        ) : showEmpty ? (
          <div className="browser-empty">
            <Globe size={28} />
            <div className="browser-empty-title">Built-in Browser & Visual Editor</div>
            <div className="browser-empty-sub">
              Local apps open in a native 60fps live frame with instant HMR, drag-to-edit, and
              one-click element capture right beside chat.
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
        ) : showNativeIframe ? (
          <div
            ref={stageRef}
            className={`browser-stage ${isFit ? 'fit-mode' : 'device-mode'}`}
          >
            <div
              className={`browser-device-shell ${activeDevice.mobile ? 'phone-shell' : ''} ${isFit ? 'shell-fit' : 'shell-device'}`}
              style={
                isFit
                  ? undefined
                  : {
                      width: Math.round(deviceW * deviceScale),
                      height: Math.round(deviceH * deviceScale),
                      ['--device-w' as string]: `${deviceW}px`,
                      ['--device-h' as string]: `${deviceH}px`,
                      ['--device-scale' as string]: String(deviceScale),
                    }
              }
            >
              <div className="browser-device-caption">
                <span>
                  {activeDevice.name} · {isFit ? `${viewport.width}×${viewport.height}` : `${deviceW}×${deviceH}`}
                </span>
                {deviceMismatch && <span className="browser-device-caption-note">resyncing…</span>}
              </div>
              <div className={`browser-iframe-wrap ${isFit ? '' : 'preset-frame'}`}>
              <iframe
                ref={iframeRef}
                key={`${proxyOrigin ?? ''}-${iframeNavKey}`}
                src={iframeUrl!}
                title={pageTitle || currentUrl || 'Live Browser Preview'}
                className="browser-iframe"
                sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads"
              />
              </div>
            </div>
            {busy && (
              <div className="browser-loading-pill">
                <LoaderCircle size={12} className="browser-spin" /> Working…
              </div>
            )}
          </div>
        ) : (
          <div
            ref={stageRef}
            className={`browser-stage ${isFit ? '' : 'device-mode'}`}
            onScroll={() => {
              if (pendingCaptureRef.current && !captureNoteRef.current.trim()) {
                setPendingCapture(null);
                setCaptureNote('');
              }
            }}
          >
            <div
              className={`browser-device-shell ${activeDevice.mobile ? 'phone-shell' : ''} ${isFit ? 'shell-fit' : 'shell-device'}`}
              style={
                isFit
                  ? undefined
                  : {
                      width: Math.round(deviceW * deviceScale),
                      height: Math.round(deviceH * deviceScale),
                      ['--device-w' as string]: `${deviceW}px`,
                      ['--device-h' as string]: `${deviceH}px`,
                      ['--device-scale' as string]: String(deviceScale),
                    }
              }
            >
              {!isFit && (
                <div className="browser-device-caption">
                  <span>
                    {activeDevice.name} · {deviceW}×{deviceH}
                  </span>
                  {deviceMismatch && <span className="browser-device-caption-note">resyncing…</span>}
                </div>
              )}
              <div
                ref={canvasRef}
                className={`browser-canvas-wrap mode-${mode} ${isFit ? '' : 'device-canvas'}`}
                tabIndex={0}
                onMouseDown={handleMouseDown}
                onMouseMove={handleMouseMove}
                onMouseUp={(e) => void handleMouseUp(e)}
                onKeyDown={handleKeyDown}
              >
              <canvas
                ref={streamCanvasRef}
                className="browser-frame-canvas"
                style={{
                  display: mode === 'browse' && wsHasFrame ? 'block' : 'none',
                }}
              />
              {!(mode === 'browse' && wsHasFrame) && frameImg && (
                <img
                  src={frameImg}
                  alt={pageTitle || currentUrl || 'Browser preview'}
                  className="browser-frame-img"
                  draggable={false}
                />
              )}
              {mode === 'browse' && wsConnected && (
                <div className="browser-live-badge" title="CDP WebSocket screencast fallback">
                  <span className="browser-live-dot" />
                  <span>CDP{streamFps > 0 ? ` · ${streamFps} fps` : ''}</span>
                </div>
              )}
                {regionStyle && <div className="browser-selection-rect" style={regionStyle} />}
                {dragGhostStyle && <div className="browser-drag-ghost" style={dragGhostStyle} />}
              </div>
            </div>
            {busy && (
              <div className="browser-loading-pill">
                <LoaderCircle size={12} className="browser-spin" /> Working…
              </div>
            )}
          </div>
        )}

        {pendingCapture && (() => {
          const stageRect = stageRef.current?.getBoundingClientRect();
          const boxW = 300;
          const approxH = pendingCapture.image || capturePendingShot ? 220 : 52;
          let left = 12;
          let top = 12;
          if (stageRect) {
            const targetRect =
              engine === 'native' && isFit
                ? pendingCapture.rect
                : (() => {
                    const tl = toCssCoords(pendingCapture.rect.x, pendingCapture.rect.y);
                    const br = toCssCoords(
                      pendingCapture.rect.x + pendingCapture.rect.width,
                      pendingCapture.rect.y + pendingCapture.rect.height,
                    );
                    return {
                      x: tl.left + 12,
                      y: tl.top + 12,
                      width: br.left - tl.left,
                      height: br.top - tl.top,
                    };
                  })();
            const preferRight = targetRect.x + targetRect.width + 12 + boxW <= stageRect.width - 10;
            left = preferRight
              ? targetRect.x + targetRect.width + 12
              : Math.max(10, Math.min(stageRect.width - boxW - 10, targetRect.x));
            top = Math.max(10, Math.min(stageRect.height - approxH - 10, targetRect.y));
          }
          return (
            <div className="browser-float-anchor" style={{ left, top, width: boxW }}>
              {(pendingCapture.image || capturePendingShot) && (
                <div className="browser-float-preview">
                  {pendingCapture.image ? (
                    <img
                      src={pendingCapture.image}
                      alt="Captured preview"
                      className="browser-float-preview-img"
                    />
                  ) : (
                    <div className="browser-float-preview-loading">
                      <LoaderCircle size={18} className="browser-spin" />
                    </div>
                  )}
                </div>
              )}

              {pastedImages.length > 0 && (
                <div className="browser-float-refs">
                  {pastedImages.map((src, idx) => (
                    <div key={idx} className="browser-float-ref">
                      <img src={src} alt={`Reference ${idx + 1}`} />
                      <button
                        type="button"
                        className="browser-float-ref-x"
                        onClick={() =>
                          setPastedImages((prev) => prev.filter((_, i) => i !== idx))
                        }
                        title="Remove image"
                      >
                        <X size={10} />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              <div className="browser-float-comment">
                <input
                  className="browser-float-input"
                  value={captureNote}
                  onChange={(e) => setCaptureNote(e.target.value)}
                  onPaste={handleCapturePaste}
                  placeholder="Tell Luna what to change…"
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && e.shiftKey) {
                      e.preventDefault();
                      queuePendingCapture();
                    } else if (e.key === 'Enter') {
                      e.preventDefault();
                      submitPendingCapture();
                    } else if (e.key === 'Escape') {
                      setPendingCapture(null);
                      setCaptureNote('');
                      setPastedImages([]);
                    }
                  }}
                  autoFocus
                />
                <button
                  type="button"
                  className="browser-pill-send"
                  onClick={submitPendingCapture}
                  title={
                    deliveryMode === 'queue'
                      ? 'Add to queue (Enter)'
                      : 'Send as steer to Luna (Enter)'
                  }
                >
                  {deliveryMode === 'queue' ? (
                    <Plus size={14} strokeWidth={2.4} />
                  ) : (
                    <ArrowUp size={14} strokeWidth={2.4} />
                  )}
                </button>
              </div>
            </div>
          );
        })()}

        {mode === 'edit' && isOpen && (() => {
          const stRect = stageRef.current?.getBoundingClientRect();
          const stageSize = stRect ? { width: stRect.width, height: stRect.height } : null;
          const anchorRect = selectedEl
            ? engine === 'native' && isFit
              ? selectedEl.rect
              : (() => {
                  const tl = toCssCoords(selectedEl.rect.x, selectedEl.rect.y);
                  const br = toCssCoords(
                    selectedEl.rect.x + selectedEl.rect.width,
                    selectedEl.rect.y + selectedEl.rect.height,
                  );
                  return {
                    x: tl.left + 12,
                    y: tl.top + 12,
                    width: br.left - tl.left,
                    height: br.top - tl.top,
                  };
                })()
            : null;
          return (
            <BrowserInspector
              element={selectedEl}
              anchorRect={anchorRect}
              stageSize={stageSize}
              changes={changes}
              busy={busy}
              onEdit={(req) => void handleEdit(req)}
              onApply={(note, sendNow) => void handleApplyVisualEdits(note, sendNow)}
              onStartInlineEdit={
                engine === 'native' ? () => postToBridge('startInlineEdit') : undefined
              }
            />
          );
        })()}

        {isOpen && (() => {
          const totalQueued = commentQueue.length + changes.length;
          return (
            <div className="browser-queue-dock">
              {queueOpen && (
                <div className="browser-queue-popover">
                  <div className="browser-queue-head">
                    <span>{totalQueued} queued</span>
                    {totalQueued > 0 && (
                      <button
                        type="button"
                        className="browser-queue-clear"
                        onClick={() => {
                          setCommentQueue([]);
                          if (changes.length > 0) void handleEdit({ action: 'reset' });
                          setQueueOpen(false);
                        }}
                      >
                        Clear
                      </button>
                    )}
                  </div>
                  <div className="browser-queue-list">
                    {totalQueued === 0 ? (
                      <div className="browser-queue-empty">
                        Pick, comment, or edit to queue tasks.
                      </div>
                    ) : (
                      <>
                        {commentQueue.map((item, idx) => (
                          <div key={item.id} className="browser-queue-item">
                            <div className="browser-queue-item-body">
                              <span className="browser-queue-item-note">
                                {idx + 1}. {item.note}
                              </span>
                              <span className="browser-queue-item-sel">{item.label}</span>
                            </div>
                            <button
                              type="button"
                              className="browser-pill-btn"
                              onClick={() =>
                                setCommentQueue((prev) => prev.filter((q) => q.id !== item.id))
                              }
                              title="Remove from queue"
                            >
                              <X size={11} />
                            </button>
                          </div>
                        ))}
                        {changes.map((c, idx) => (
                          <div key={`edit-${idx}`} className="browser-queue-item">
                            <div className="browser-queue-item-body">
                              <span className="browser-queue-item-note">
                                {commentQueue.length + idx + 1}. {c.summary}
                              </span>
                              <span className="browser-queue-item-sel">
                                {c.selector || 'visual edit'}
                              </span>
                            </div>
                          </div>
                        ))}
                      </>
                    )}
                  </div>
                </div>
              )}

              {modeMenuOpen && (
                <div className="browser-mode-popover">
                  <button
                    type="button"
                    className={`browser-mode-opt ${deliveryMode === 'queue' ? 'active' : ''}`}
                    onClick={() => {
                      setDeliveryMode('queue');
                      setModeMenuOpen(false);
                    }}
                  >
                    <strong>Queue edits</strong>
                    <span>Hold all edits until you click Run all</span>
                  </button>
                  <button
                    type="button"
                    className={`browser-mode-opt ${deliveryMode === 'auto' ? 'active' : ''}`}
                    onClick={() => {
                      setDeliveryMode('auto');
                      setModeMenuOpen(false);
                    }}
                  >
                    <strong>Auto steer</strong>
                    <span>Send new comments straight to Luna</span>
                  </button>
                </div>
              )}

              <div className="browser-queue-bar">
                <button
                  type="button"
                  className="browser-queue-toggle"
                  onClick={() => {
                    setModeMenuOpen(false);
                    setQueueOpen((v) => !v);
                  }}
                  title="View queued comments & visual edits"
                >
                  <span>{totalQueued} queued</span>
                </button>
                <span className="browser-queue-sep" />
                <button
                  type="button"
                  className={`browser-queue-mode ${deliveryMode === 'auto' ? 'auto' : ''}`}
                  onClick={() => {
                    setQueueOpen(false);
                    setModeMenuOpen((v) => !v);
                  }}
                  title="Choose whether edits queue or auto-send to Luna"
                >
                  <span>{deliveryMode === 'auto' ? 'Auto' : 'Queue'} ▾</span>
                </button>
                <button
                  type="button"
                  className="browser-queue-run"
                  disabled={totalQueued === 0}
                  onClick={runCommentQueue}
                  title="Send all queued comments & edits together to Luna"
                >
                  <Zap size={12} />
                  <span>Run all</span>
                </button>
              </div>
            </div>
          );
        })()}

        {isOpen && (
          <>
            <button
              type="button"
              className={`radial-orb-trigger mode-${mode}`}
              onClick={() => {
                const rect = bodyRef.current?.getBoundingClientRect();
                const w = rect?.width ?? 600;
                const h = rect?.height ?? 500;
                setContainerSize({ w, h });
                setRadialAnchor({ x: w - 108, y: h - 108 });
                setRadialOpen((v) => !v);
              }}
              title="Tools selector (M / Alt+Right-Click)"
              aria-label="Open tool selector"
            >
              {mode === 'browse' && <MousePointer2 size={16} />}
              {mode === 'capture-element' && <MousePointerClick size={16} />}
              {mode === 'capture-region' && <Crop size={16} />}
              {mode === 'edit' && <Move size={16} />}
              {changes.length > 0 && <span className="radial-orb-badge">{changes.length}</span>}
            </button>

            <RadialToolMenu
              open={radialOpen}
              anchor={radialAnchor}
              mode={mode}
              isOpen={isOpen}
              isFullscreen={literalFullscreen}
              changesCount={changes.length}
              containerSize={containerSize}
              onSelectMode={setMode}
              onToggleFullscreen={() => setLiteralFullscreen((v) => !v)}
              onClose={() => setRadialOpen(false)}
            />
          </>
        )}
      </div>
    </div>
  );
};
