import React, { useEffect, useMemo, useRef } from 'react';
import type { KnowledgeEdge, KnowledgeNode } from '../types';
import {
  buildFormationScene,
  hashString,
  HUB_GLYPHS,
  resolveParticleColor,
  rgbToCss,
  type ColorByMode,
  type FormationMode,
  type GlyphKind,
} from './brainLayouts';

export interface HoverNodeInfo {
  node: KnowledgeNode;
  x: number;
  y: number;
  linkCount: number;
}

export interface HoverEdgeInfo {
  edge: KnowledgeEdge;
  source: KnowledgeNode;
  target: KnowledgeNode;
  x: number;
  y: number;
}

export interface NeuronGraphSettings {
  colorBy: ColorByMode;
  monoRgb: [number, number, number];
  showLinks: boolean;
  showNames: boolean;
  showSymbols: boolean;
  motion: number;     // 0..2
  dotSize: number;    // 0.5..2.5
  glow: number;       // 0..2.5
  dust: boolean;
  simpleView: boolean;
  privateMode: boolean;
}

export interface NeuronGraphProps {
  nodes: KnowledgeNode[];
  edges: KnowledgeEdge[];
  formation: FormationMode;
  settings: NeuronGraphSettings;
  selectedNodeId: string | null;
  selectedEdgeId: string | null;
  matchingIds: Set<string> | null;
  growthPlaying: boolean;
  growthProgress: number; // 0..1 when playing, 1 when idle
  resetCameraToken: number;
  snapshotToken: number;
  onSelectNode: (nodeId: string | null) => void;
  onSelectEdge: (edgeId: string | null, info?: HoverEdgeInfo | null) => void;
  onHoverNode: (info: HoverNodeInfo | null) => void;
  onHoverEdge: (info: HoverEdgeInfo | null) => void;
}

interface ProjectedPoint {
  sx: number;
  sy: number;
  depth: number; // camera-space z (larger = farther)
  scale: number;
  visible: boolean;
}

function getSprite(
  cache: Map<string, HTMLCanvasElement>,
  rgb: [number, number, number],
  hot: boolean
): HTMLCanvasElement {
  const key = `${rgb[0]},${rgb[1]},${rgb[2]}:${hot ? 1 : 0}`;
  const existing = cache.get(key);
  if (existing) return existing;

  const size = 64;
  const c = document.createElement('canvas');
  c.width = size;
  c.height = size;
  const g = c.getContext('2d');
  if (g) {
    const mid = size / 2;
    const grad = g.createRadialGradient(mid, mid, 0, mid, mid, mid);
    if (hot) {
      grad.addColorStop(0.0, 'rgba(255,255,255,1)');
      grad.addColorStop(0.14, 'rgba(255,255,255,0.94)');
      grad.addColorStop(0.28, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0.78)`);
      grad.addColorStop(0.56, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0.22)`);
      grad.addColorStop(1.0, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0)`);
    } else {
      grad.addColorStop(0.0, 'rgba(255,255,255,0.92)');
      grad.addColorStop(0.16, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0.78)`);
      grad.addColorStop(0.45, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0.22)`);
      grad.addColorStop(1.0, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0)`);
    }
    g.fillStyle = grad;
    g.fillRect(0, 0, size, size);
  }
  cache.set(key, c);
  return c;
}

function drawGlyph(
  ctx: CanvasRenderingContext2D,
  kind: GlyphKind,
  x: number,
  y: number,
  r: number,
  stroke: string
) {
  ctx.save();
  ctx.translate(x, y);
  ctx.strokeStyle = stroke;
  ctx.fillStyle = stroke;
  ctx.lineWidth = 1.35;
  ctx.lineCap = 'square';
  ctx.lineJoin = 'miter';

  const s = r * 0.48;
  ctx.beginPath();
  switch (kind) {
    case 'arch':
      ctx.arc(0, s * 0.25, s * 0.9, Math.PI, 0);
      ctx.closePath();
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(-s * 0.45, s * 0.25);
      ctx.lineTo(s * 0.45, s * 0.25);
      ctx.stroke();
      break;
    case 'diamond':
      ctx.moveTo(0, -s);
      ctx.lineTo(s, 0);
      ctx.lineTo(0, s);
      ctx.lineTo(-s, 0);
      ctx.closePath();
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(0, 0, 1.5, 0, Math.PI * 2);
      ctx.fill();
      break;
    case 'triangle':
      ctx.moveTo(-s * 0.95, -s * 0.65);
      ctx.lineTo(s * 0.95, -s * 0.65);
      ctx.lineTo(0, s * 0.95);
      ctx.closePath();
      ctx.stroke();
      break;
    case 'squarePlus':
      ctx.rect(-s * 0.82, -s * 0.82, s * 1.64, s * 1.64);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(-s * 0.42, 0);
      ctx.lineTo(s * 0.42, 0);
      ctx.moveTo(0, -s * 0.42);
      ctx.lineTo(0, s * 0.42);
      ctx.stroke();
      break;
    case 'crosshair':
      ctx.arc(0, 0, s * 0.72, 0, Math.PI * 2);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(-s * 1.05, 0);
      ctx.lineTo(-s * 0.4, 0);
      ctx.moveTo(s * 0.4, 0);
      ctx.lineTo(s * 1.05, 0);
      ctx.moveTo(0, -s * 1.05);
      ctx.lineTo(0, -s * 0.4);
      ctx.moveTo(0, s * 0.4);
      ctx.lineTo(0, s * 1.05);
      ctx.stroke();
      break;
    case 'hex':
      for (let i = 0; i < 6; i++) {
        const a = (i / 6) * Math.PI * 2 - Math.PI / 2;
        const px = Math.cos(a) * s * 0.95;
        const py = Math.sin(a) * s * 0.95;
        if (i === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.closePath();
      ctx.stroke();
      break;
    case 'minus':
      ctx.arc(0, 0, s * 0.85, 0, Math.PI * 2);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(-s * 0.48, 0);
      ctx.lineTo(s * 0.48, 0);
      ctx.stroke();
      break;
    case 'bars':
      ctx.moveTo(-s * 0.6, s * 0.6);
      ctx.lineTo(-s * 0.6, -s * 0.15);
      ctx.moveTo(0, s * 0.6);
      ctx.lineTo(0, -s * 0.7);
      ctx.moveTo(s * 0.6, s * 0.6);
      ctx.lineTo(s * 0.6, -s * 0.4);
      ctx.stroke();
      break;
    case 'chevron':
      ctx.moveTo(-s * 0.75, s * 0.35);
      ctx.lineTo(0, -s * 0.55);
      ctx.lineTo(s * 0.75, s * 0.35);
      ctx.stroke();
      break;
    default:
      ctx.arc(0, 0, s * 0.78, 0, Math.PI * 2);
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(0, 0, s * 0.28, 0, Math.PI * 2);
      ctx.fill();
      break;
  }
  ctx.restore();
}

function drawReticle(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  half: number,
  color: string,
  alpha = 0.95
) {
  const arm = Math.max(5, Math.min(9, half * 0.46));
  ctx.save();
  ctx.strokeStyle = color;
  ctx.globalAlpha = alpha;
  ctx.lineWidth = 1.4;
  ctx.beginPath();
  // Top-left
  ctx.moveTo(x - half, y - half + arm);
  ctx.lineTo(x - half, y - half);
  ctx.lineTo(x - half + arm, y - half);
  // Top-right
  ctx.moveTo(x + half - arm, y - half);
  ctx.lineTo(x + half, y - half);
  ctx.lineTo(x + half, y - half + arm);
  // Bottom-right
  ctx.moveTo(x + half, y + half - arm);
  ctx.lineTo(x + half, y + half);
  ctx.lineTo(x + half - arm, y + half);
  // Bottom-left
  ctx.moveTo(x - half + arm, y + half);
  ctx.lineTo(x - half, y + half);
  ctx.lineTo(x - half, y + half - arm);
  ctx.stroke();
  ctx.restore();
}

function distToSegmentSq(
  px: number,
  py: number,
  x1: number,
  y1: number,
  x2: number,
  y2: number
): { distSq: number; t: number } {
  const dx = x2 - x1;
  const dy = y2 - y1;
  const lenSq = dx * dx + dy * dy;
  if (lenSq < 1e-4) {
    const ex = px - x1;
    const ey = py - y1;
    return { distSq: ex * ex + ey * ey, t: 0 };
  }
  let t = ((px - x1) * dx + (py - y1) * dy) / lenSq;
  if (t < 0) t = 0;
  else if (t > 1) t = 1;
  const nx = x1 + t * dx;
  const ny = y1 + t * dy;
  const ex = px - nx;
  const ey = py - ny;
  return { distSq: ex * ex + ey * ey, t };
}

function maskLabel(text: string, privateMode: boolean): string {
  if (!privateMode) return text;
  if (text.length <= 4) return '••••';
  return '••••••••';
}

export const NeuronGraph: React.FC<NeuronGraphProps> = ({
  nodes,
  edges,
  formation,
  settings,
  selectedNodeId,
  selectedEdgeId,
  matchingIds,
  growthPlaying,
  growthProgress,
  resetCameraToken,
  snapshotToken,
  onSelectNode,
  onSelectEdge,
  onHoverNode,
  onHoverEdge,
}) => {
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const spriteCacheRef = useRef<Map<string, HTMLCanvasElement>>(new Map());

  // Build deterministic 3D formations when graph topology or simple mode changes
  const scene = useMemo(
    () => buildFormationScene(nodes, edges, settings.simpleView),
    [nodes, edges, settings.simpleView]
  );

  // Node lookup + adjacency + chronological age normalization
  const meta = useMemo(() => {
    const byId = new Map<string, KnowledgeNode>();
    const edgeById = new Map<string, KnowledgeEdge>();
    const neighbors = new Map<string, Set<string>>();
    const linkCounts = new Map<string, number>();

    let minTs = Infinity;
    let maxTs = -Infinity;
    for (const n of nodes) {
      byId.set(n.id, n);
      neighbors.set(n.id, new Set());
      const t = n.updated_at ? Date.parse(n.updated_at) : NaN;
      if (Number.isFinite(t)) {
        if (t < minTs) minTs = t;
        if (t > maxTs) maxTs = t;
      }
    }
    const hasTsRange = Number.isFinite(minTs) && Number.isFinite(maxTs) && maxTs > minTs;

    const ageNormById = new Map<string, number>();
    nodes.forEach((n, idx) => {
      const t = n.updated_at ? Date.parse(n.updated_at) : NaN;
      const norm = Number.isFinite(t) && hasTsRange
        ? (t - minTs) / (maxTs - minTs)
        : (idx + 0.5) / Math.max(1, nodes.length);
      ageNormById.set(n.id, norm);
    });

    for (const e of edges) {
      edgeById.set(e.id, e);
      if (neighbors.has(e.source) && neighbors.has(e.target)) {
        neighbors.get(e.source)!.add(e.target);
        neighbors.get(e.target)!.add(e.source);
        linkCounts.set(e.source, (linkCounts.get(e.source) || 0) + 1);
        linkCounts.set(e.target, (linkCounts.get(e.target) || 0) + 1);
      }
    }

    const hubGlyphById = new Map<string, GlyphKind>();
    const seedById = new Map<string, number>();
    nodes.forEach((n) => {
      seedById.set(n.id, (hashString(n.id) % 100) * 0.06);
    });
    nodes
      .filter((n) => n.kind === 'hub')
      .forEach((h, i) => {
        hubGlyphById.set(h.id, HUB_GLYPHS[i % HUB_GLYPHS.length]);
      });

    return { byId, edgeById, neighbors, linkCounts, ageNormById, hubGlyphById, seedById };
  }, [nodes, edges]);

  // Mutable animation state inside refs for zero-React-render 60fps loop
  const stateRef = useRef({
    yaw: 1.22,
    pitch: 0.16,
    targetYaw: null as number | null,
    targetPitch: null as number | null,
    velYaw: 0,
    velPitch: 0,
    zoom: 1.0,
    targetZoom: 1.0,
    panX: 0,
    panY: 0,
    targetPanX: 0,
    targetPanY: 0,
    blackholeMix: 0,
    hoveredNodeId: null as string | null,
    hoveredEdgeId: null as string | null,
    pointerX: -9999,
    pointerY: -9999,
    isDragging: false,
    dragMoved: false,
    dragStartX: 0,
    dragStartY: 0,
    lastDragX: 0,
    lastDragY: 0,
    time: 0,
    width: 1200,
    height: 760,
    dpr: 1,
    nodePos: {} as Record<string, { x: number; y: number; z: number }>,
    ambientPos: [] as Array<{ x: number; y: number; z: number }>,
    projectedNodes: new Map<string, ProjectedPoint>(),
    projectedEdges: [] as Array<{
      edge: KnowledgeEdge;
      a: ProjectedPoint;
      b: ProjectedPoint;
    }>,
    lastHoverNodeId: null as string | null,
    lastHoverEdgeId: null as string | null,
  });

  // Live prop refs so the RAF loop always reads fresh state without restarting
  const propsRef = useRef({
    nodes,
    edges,
    formation,
    settings,
    selectedNodeId,
    selectedEdgeId,
    matchingIds,
    growthPlaying,
    growthProgress,
    scene,
    meta,
    onSelectNode,
    onSelectEdge,
    onHoverNode,
    onHoverEdge,
  });
  propsRef.current = {
    nodes,
    edges,
    formation,
    settings,
    selectedNodeId,
    selectedEdgeId,
    matchingIds,
    growthPlaying,
    growthProgress,
    scene,
    meta,
    onSelectNode,
    onSelectEdge,
    onHoverNode,
    onHoverEdge,
  };

  // Seed initial positions when scene changes
  useEffect(() => {
    const st = stateRef.current;
    const targets = scene.nodeTargets[formation];
    const nextNodePos: Record<string, { x: number; y: number; z: number }> = {};
    for (const n of nodes) {
      const existing = st.nodePos[n.id];
      const tgt = targets[n.id] || { x: 0, y: 0, z: 0 };
      nextNodePos[n.id] = existing ? existing : { x: tgt.x, y: tgt.y, z: tgt.z };
    }
    st.nodePos = nextNodePos;

    if (st.ambientPos.length !== scene.ambient.length) {
      st.ambientPos = scene.ambient.map((p) => {
        const tgt = p.targets[formation];
        return { x: tgt.x, y: tgt.y, z: tgt.z };
      });
    }
  }, [scene, nodes, formation]);

  // Reset camera when requested
  useEffect(() => {
    if (resetCameraToken === 0) return;
    const st = stateRef.current;
    st.targetZoom = 1.0;
    st.targetPanX = 0;
    st.targetPanY = 0;
    st.velYaw = 0;
    st.velPitch = 0;
    if (formation === 'brain') {
      st.targetYaw = 1.22;
      st.targetPitch = 0.16;
    } else if (formation === 'body') {
      st.targetYaw = 0.08;
      st.targetPitch = 0.02;
    } else if (formation === 'blackhole') {
      st.targetYaw = 0.06;
      st.targetPitch = 0.24;
    } else if (formation === 'galaxy') {
      st.targetYaw = 0.25;
      st.targetPitch = 0.72;
    } else {
      st.targetYaw = 0.35;
      st.targetPitch = 0.24;
    }
  }, [resetCameraToken, formation]);

  // Heroic camera framing when switching formation
  useEffect(() => {
    const st = stateRef.current;
    st.targetPanX = 0;
    st.targetPanY = 0;
    st.velYaw = 0;
    st.velPitch = 0;
    if (formation === 'blackhole') {
      st.targetYaw = 0.06;
      st.targetPitch = 0.24;
      st.targetZoom = 1.02;
    } else if (formation === 'galaxy') {
      st.targetYaw = 0.25;
      st.targetPitch = 0.72;
      st.targetZoom = 0.98;
    } else if (formation === 'body') {
      st.targetYaw = 0.08;
      st.targetPitch = 0.02;
      st.targetZoom = 0.96;
    } else if (formation === 'planet') {
      st.targetYaw = 0.35;
      st.targetPitch = 0.22;
      st.targetZoom = 0.94;
    } else {
      st.targetYaw = 1.22;
      st.targetPitch = 0.16;
      st.targetZoom = 1.02;
    }
  }, [formation]);

  // Smooth fly-to framing when a node is selected
  useEffect(() => {
    const st = stateRef.current;
    if (!selectedNodeId) {
      st.targetPanX = 0;
      st.targetPanY = 0;
      return;
    }
    // Offset slightly left so the right-side detail popup doesn't hide the focused node
    const p = st.projectedNodes.get(selectedNodeId);
    if (!p || !p.visible) return;
    const idealScreenX = st.width > 820 ? st.width * 0.42 : st.width * 0.5;
    const idealScreenY = st.height * 0.48;
    const dx = idealScreenX - p.sx;
    const dy = idealScreenY - p.sy;
    st.targetPanX = Math.max(-260, Math.min(260, st.panX + dx * 0.55));
    st.targetPanY = Math.max(-180, Math.min(180, st.panY + dy * 0.55));
    if (st.targetZoom < 1.15) st.targetZoom = 1.28;
  }, [selectedNodeId]);

  // Export clean PNG snapshot
  useEffect(() => {
    if (snapshotToken === 0) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    try {
      const url = canvas.toDataURL('image/png');
      const a = document.createElement('a');
      a.href = url;
      a.download = `luna-memory-${formation}-${Date.now()}.png`;
      a.click();
    } catch {
      // ignore snapshot failure
    }
  }, [snapshotToken, formation]);

  // Main resize + 60fps animation loop
  useEffect(() => {
    const wrap = wrapRef.current;
    const canvas = canvasRef.current;
    if (!wrap || !canvas) return;
    const ctx = canvas.getContext('2d', { alpha: false });
    if (!ctx) return;

    const resize = () => {
      const rect = wrap.getBoundingClientRect();
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const w = Math.max(1, Math.round(rect.width));
      const h = Math.max(1, Math.round(rect.height));
      if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
      }
      stateRef.current.width = w;
      stateRef.current.height = h;
      stateRef.current.dpr = dpr;
    };

    resize();
    const ro = new ResizeObserver(resize);
    ro.observe(wrap);

    let rafId = 0;
    let lastTs = performance.now();

    const frame = (now: number) => {
      rafId = requestAnimationFrame(frame);
      const dt = Math.min(0.05, Math.max(0.001, (now - lastTs) / 1000));
      lastTs = now;

      const st = stateRef.current;
      const pr = propsRef.current;
      const { width: w, height: h, dpr } = st;
      const { settings: cfg, formation: mode, scene: sc, meta: m } = pr;

      st.time += dt * Math.max(0.08, cfg.motion);

      // Gentle auto-orbit unless dragging, snapping to preset angle, or closely inspecting
      const idleOrbit = !st.isDragging && !pr.selectedNodeId && !pr.selectedEdgeId;
      if (st.targetYaw !== null && !st.isDragging) {
        const dyaw = st.targetYaw - st.yaw;
        st.yaw += dyaw * (1 - Math.exp(-5.0 * dt));
        if (Math.abs(dyaw) < 0.015) st.targetYaw = null;
      } else if (idleOrbit) {
        const orbitSpeed =
          mode === 'blackhole' ? 0.08 : mode === 'body' ? 0.06 : mode === 'galaxy' ? 0.09 : 0.085;
        st.yaw += dt * orbitSpeed * cfg.motion;
      }

      if (st.targetPitch !== null && !st.isDragging) {
        const dpitch = st.targetPitch - st.pitch;
        st.pitch += dpitch * (1 - Math.exp(-5.0 * dt));
        if (Math.abs(dpitch) < 0.01) st.targetPitch = null;
      }

      if (!st.isDragging) {
        st.yaw += st.velYaw * dt;
        st.pitch += st.velPitch * dt;
        const damp = Math.exp(-5.8 * dt);
        st.velYaw *= damp;
        st.velPitch *= damp;
        st.pitch = Math.max(-1.18, Math.min(1.18, st.pitch));
      }

      // Smooth camera zoom / pan / black hole occlusion mix
      const camLerp = 1 - Math.exp(-6.5 * dt);
      st.zoom += (st.targetZoom - st.zoom) * camLerp;
      st.panX += (st.targetPanX - st.panX) * camLerp;
      st.panY += (st.targetPanY - st.panY) * camLerp;
      const targetBhMix = mode === 'blackhole' ? 1 : 0;
      st.blackholeMix += (targetBhMix - st.blackholeMix) * (1 - Math.exp(-4.5 * dt));

      // Morph particle positions smoothly toward target formation
      const morphK = 1 - Math.exp(-4.2 * dt);
      const nodeTargets = sc.nodeTargets[mode];
      for (let i = 0; i < pr.nodes.length; i++) {
        const n = pr.nodes[i];
        const cur = st.nodePos[n.id];
        const tgt = nodeTargets[n.id];
        if (cur && tgt) {
          cur.x += (tgt.x - cur.x) * morphK;
          cur.y += (tgt.y - cur.y) * morphK;
          cur.z += (tgt.z - cur.z) * morphK;
        }
      }
      for (let i = 0; i < sc.ambient.length; i++) {
        const cur = st.ambientPos[i];
        const tgt = sc.ambient[i].targets[mode];
        if (cur && tgt) {
          cur.x += (tgt.x - cur.x) * morphK;
          cur.y += (tgt.y - cur.y) * morphK;
          cur.z += (tgt.z - cur.z) * morphK;
        }
      }

      // Projection setup (camera sits looking toward origin)
      const cosY = Math.cos(st.yaw);
      const sinY = Math.sin(st.yaw);
      const cosP = Math.cos(st.pitch);
      const sinP = Math.sin(st.pitch);
      const minDim = Math.min(w, h);
      const fov = minDim * 1.24 * st.zoom;
      const camDist = 540;
      const centerX = w * 0.5 + st.panX;
      const centerY = h * 0.48 + st.panY;

      const project = (x: number, y: number, z: number): ProjectedPoint => {
        // Rotate around Y (yaw)
        const x1 = x * cosY - z * sinY;
        const z1 = x * sinY + z * cosY;
        // Rotate around X (pitch)
        const y2 = y * cosP - z1 * sinP;
        const z2 = y * sinP + z1 * cosP;
        const depth = z2 + camDist;
        if (depth <= 20) {
          return { sx: -9999, sy: -9999, depth, scale: 0, visible: false };
        }
        const scale = fov / depth;
        return {
          sx: centerX + x1 * scale,
          sy: centerY + y2 * scale,
          depth,
          scale,
          visible: true,
        };
      };

      // Begin crisp pitch-black frame
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.globalCompositeOperation = 'source-over';
      ctx.globalAlpha = 1;
      ctx.fillStyle = '#000000';
      ctx.fillRect(0, 0, w, h);

      // Subtle optical ambient nebula wash matching formation tint
      if (cfg.glow > 0.15) {
        const bgGrad = ctx.createRadialGradient(
          centerX,
          centerY,
          0,
          centerX,
          centerY,
          minDim * 0.58 * Math.min(1.4, st.zoom)
        );
        if (cfg.colorBy === 'mono') {
          const [mr, mg, mb] = cfg.monoRgb;
          bgGrad.addColorStop(0, `rgba(${mr},${mg},${mb},${0.06 * cfg.glow})`);
          bgGrad.addColorStop(1, 'rgba(0,0,0,0)');
        } else {
          bgGrad.addColorStop(0, `rgba(60,80,165,${0.065 * cfg.glow})`);
          bgGrad.addColorStop(0.55, `rgba(110,45,120,${0.025 * cfg.glow})`);
          bgGrad.addColorStop(1, 'rgba(0,0,0,0)');
        }
        ctx.fillStyle = bgGrad;
        ctx.fillRect(0, 0, w, h);
      }

      // 1. Drifting outer dust specks (crisp tiny circular star pinpoints)
      if (cfg.dust) {
        ctx.fillStyle = '#ffffff';
        for (let i = 0; i < sc.dust.length; i++) {
          const d = sc.dust[i];
          const drift = st.time * d.speed;
          const dx = d.x + Math.sin(drift + d.phase) * 14;
          const dy = d.y + Math.cos(drift * 0.8 + d.phase) * 11;
          const p = project(dx, dy, d.z);
          if (!p.visible || p.sx < -4 || p.sx > w + 4 || p.sy < -4 || p.sy > h + 4) continue;
          const twinkle = 0.72 + 0.28 * Math.sin(st.time * 1.4 + d.phase);
          ctx.globalAlpha = d.alpha * twinkle;
          const r = Math.max(0.55, Math.min(1.55, d.size * (p.scale * 0.45)));
          ctx.beginPath();
          ctx.arc(p.sx, p.sy, r, 0, Math.PI * 2);
          ctx.fill();
        }
        ctx.globalAlpha = 1;
      }

      // Project all real nodes
      st.projectedNodes.clear();
      for (let i = 0; i < pr.nodes.length; i++) {
        const n = pr.nodes[i];
        const pos = st.nodePos[n.id];
        if (!pos) continue;
        const breathe = 1 + Math.sin(st.time * 0.8 + (m.seedById.get(n.id) ?? 0)) * 0.012;
        st.projectedNodes.set(n.id, project(pos.x * breathe, pos.y * breathe, pos.z * breathe));
      }

      const activeNodeId = st.hoveredNodeId || pr.selectedNodeId;
      const activeEdgeObj = (st.hoveredEdgeId || pr.selectedEdgeId)
        ? m.edgeById.get(st.hoveredEdgeId || pr.selectedEdgeId || '') || null
        : null;
      const activeNeighbors = activeNodeId ? m.neighbors.get(activeNodeId) || null : null;
      const hasSearch = pr.matchingIds !== null && pr.matchingIds.size > 0;
      const growthP = pr.growthPlaying ? pr.growthProgress : 1;

      // 2. Hit-testing (only when pointer inside canvas & not dragging)
      let hitNode: KnowledgeNode | null = null;
      let hitNodePt: ProjectedPoint | null = null;
      if (!st.isDragging && st.pointerX > 0 && st.pointerY > 0 && st.pointerX < w && st.pointerY < h) {
        let bestDist = 18 * 18;
        for (let i = 0; i < pr.nodes.length; i++) {
          const n = pr.nodes[i];
          const p = st.projectedNodes.get(n.id);
          if (!p || !p.visible) continue;
          const age = m.ageNormById.get(n.id) ?? 0;
          if (age > growthP) continue;
          const r = n.kind === 'hub' ? 18 : 11;
          const dx = st.pointerX - p.sx;
          const dy = st.pointerY - p.sy;
          const dSq = dx * dx + dy * dy;
          const thresh = Math.max(bestDist, r * r);
          if (dSq < thresh && (dSq < bestDist || n.kind === 'hub')) {
            if (dSq < r * r) {
              bestDist = dSq;
              hitNode = n;
              hitNodePt = p;
            }
          }
        }
      }

      // Check link hit only if no node is hovered
      let hitEdge: { edge: KnowledgeEdge; a: ProjectedPoint; b: ProjectedPoint } | null = null;
      if (
        !hitNode &&
        cfg.showLinks &&
        !st.isDragging &&
        st.pointerX > 0 &&
        st.pointerY > 0
      ) {
        let bestEdgeDistSq = 7.5 * 7.5;
        for (let i = 0; i < pr.edges.length; i++) {
          const e = pr.edges[i];
          const pa = st.projectedNodes.get(e.source);
          const pb = st.projectedNodes.get(e.target);
          if (!pa || !pb || !pa.visible || !pb.visible) continue;
          const ageA = m.ageNormById.get(e.source) ?? 0;
          const ageB = m.ageNormById.get(e.target) ?? 0;
          if (Math.max(ageA, ageB) > growthP) continue;
          const res = distToSegmentSq(st.pointerX, st.pointerY, pa.sx, pa.sy, pb.sx, pb.sy);
          if (res.distSq < bestEdgeDistSq) {
            bestEdgeDistSq = res.distSq;
            hitEdge = { edge: e, a: pa, b: pb };
          }
        }
      }

      st.hoveredNodeId = hitNode ? hitNode.id : null;
      st.hoveredEdgeId = hitEdge ? hitEdge.edge.id : null;

      if (st.hoveredNodeId !== st.lastHoverNodeId) {
        st.lastHoverNodeId = st.hoveredNodeId;
        if (hitNode && hitNodePt) {
          pr.onHoverNode({
            node: hitNode,
            x: hitNodePt.sx,
            y: hitNodePt.sy,
            linkCount: m.linkCounts.get(hitNode.id) || 0,
          });
        } else {
          pr.onHoverNode(null);
        }
      }
      if (st.hoveredEdgeId !== st.lastHoverEdgeId) {
        st.lastHoverEdgeId = st.hoveredEdgeId;
        if (hitEdge) {
          const src = m.byId.get(hitEdge.edge.source);
          const dst = m.byId.get(hitEdge.edge.target);
          if (src && dst) {
            pr.onHoverEdge({
              edge: hitEdge.edge,
              source: src,
              target: dst,
              x: st.pointerX,
              y: st.pointerY,
            });
          } else {
            pr.onHoverEdge(null);
          }
        } else {
          pr.onHoverEdge(null);
        }
      }

      // 3. Delicate cortical filament web between ambient neighbors (adds organic neural depth)
      if (cfg.showLinks && !cfg.simpleView && sc.filamentPairs.length > 0 && st.blackholeMix < 0.6) {
        ctx.save();
        ctx.globalCompositeOperation = 'lighter';
        ctx.lineWidth = 0.65;
        const dimForFocus = activeNodeId || activeEdgeObj ? 0.25 : 1;
        for (let i = 0; i < sc.filamentPairs.length; i++) {
          const [ia, ib] = sc.filamentPairs[i];
          const ambA = sc.ambient[ia];
          if (ambA.ageNorm > growthP) continue;
          const pa = st.ambientPos[ia];
          const pb = st.ambientPos[ib];
          const sa = project(pa.x, pa.y, pa.z);
          const sb = project(pb.x, pb.y, pb.z);
          if (!sa.visible || !sb.visible) continue;
          const rgb = resolveParticleColor(
            cfg.colorBy,
            cfg.monoRgb,
            ambA.cluster,
            ambA.category,
            ambA.kind,
            ambA.ageNorm
          );
          const alpha = 0.08 * dimForFocus * (1 - st.blackholeMix);
          ctx.strokeStyle = rgbToCss(rgb, alpha);
          ctx.beginPath();
          ctx.moveTo(sa.sx, sa.sy);
          ctx.lineTo(sb.sx, sb.sy);
          ctx.stroke();
        }
        ctx.restore();
      }

      // 4. Real knowledge graph links (axons)
      st.projectedEdges = [];
      if (cfg.showLinks) {
        ctx.save();
        ctx.globalCompositeOperation = 'lighter';
        for (let i = 0; i < pr.edges.length; i++) {
          const e = pr.edges[i];
          const pa = st.projectedNodes.get(e.source);
          const pb = st.projectedNodes.get(e.target);
          if (!pa || !pb || !pa.visible || !pb.visible) continue;
          const ageA = m.ageNormById.get(e.source) ?? 0;
          const ageB = m.ageNormById.get(e.target) ?? 0;
          const edgeAge = Math.max(ageA, ageB);
          if (edgeAge > growthP) continue;

          st.projectedEdges.push({ edge: e, a: pa, b: pb });

          const isEdgeSelected =
            pr.selectedEdgeId === e.id || st.hoveredEdgeId === e.id;
          const isNodeConnected =
            activeNodeId !== null && (e.source === activeNodeId || e.target === activeNodeId);
          const isHighlighted = isEdgeSelected || isNodeConnected;
          const isDimmed = (activeNodeId !== null || activeEdgeObj !== null || hasSearch) && !isHighlighted;

          const srcNode = m.byId.get(e.source);
          const rgb = srcNode
            ? resolveParticleColor(
                cfg.colorBy,
                cfg.monoRgb,
                srcNode.cluster,
                srcNode.category,
                srcNode.kind,
                ageA
              )
            : [148, 163, 184] as [number, number, number];

          const birthBoost = pr.growthPlaying && edgeAge > growthP - 0.08 ? 0.5 : 0;

          if (isHighlighted) {
            ctx.strokeStyle = rgbToCss(rgb, isEdgeSelected ? 0.92 : 0.72);
            ctx.lineWidth = isEdgeSelected ? 2.1 : 1.45;
            ctx.beginPath();
            ctx.moveTo(pa.sx, pa.sy);
            ctx.lineTo(pb.sx, pb.sy);
            ctx.stroke();

            // Traveling white light pulse along active synapse!
            const t = (st.time * 0.7 + (i * 0.23)) % 1;
            const px = pa.sx + (pb.sx - pa.sx) * t;
            const py = pa.sy + (pb.sy - pa.sy) * t;
            const spr = getSprite(spriteCacheRef.current, rgb, true);
            const ps = 14 + cfg.glow * 6;
            ctx.drawImage(spr, px - ps * 0.5, py - ps * 0.5, ps, ps);
          } else {
            const baseA = (e.confidence === 'EXTRACTED' ? 0.22 : 0.12) + birthBoost;
            ctx.strokeStyle = rgbToCss(rgb, isDimmed ? baseA * 0.18 : baseA);
            ctx.lineWidth = 0.75;
            ctx.beginPath();
            ctx.moveTo(pa.sx, pa.sy);
            ctx.lineTo(pb.sx, pb.sy);
            ctx.stroke();
          }
        }
        ctx.restore();
      }

      // 5. Black hole central pitch-black event horizon occlusion + blazing photon ring
      // Drawn between rear particles and front accretion band for crisp Interstellar silhouette
      const holeR = 74 * st.blackholeMix * (fov / camDist);
      const drawBlackHoleCore = () => {
        if (st.blackholeMix <= 0.03) return;
        ctx.save();
        ctx.globalCompositeOperation = 'source-over';
        ctx.fillStyle = '#000000';
        ctx.beginPath();
        ctx.arc(centerX, centerY, holeR, 0, Math.PI * 2);
        ctx.fill();

        ctx.globalCompositeOperation = 'lighter';
        const ringColor = cfg.colorBy === 'mono' ? cfg.monoRgb : [255, 244, 224] as [number, number, number];
        const ringGrad = ctx.createRadialGradient(
          centerX,
          centerY,
          holeR * 0.93,
          centerX,
          centerY,
          holeR * 1.28
        );
        ringGrad.addColorStop(0, 'rgba(0,0,0,0)');
        ringGrad.addColorStop(0.24, rgbToCss(ringColor, 0.72 * st.blackholeMix * Math.min(1.4, cfg.glow)));
        ringGrad.addColorStop(0.5, rgbToCss(ringColor, 0.16 * st.blackholeMix));
        ringGrad.addColorStop(1, 'rgba(0,0,0,0)');
        ctx.fillStyle = ringGrad;
        ctx.beginPath();
        ctx.arc(centerX, centerY, holeR * 1.32, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      };

      // 6. Volumetric ambient glowing particle cloud (rear pass -> black hole void -> front pass)
      const dotScale = cfg.dotSize;
      const glowScale = Math.max(0.25, cfg.glow);
      const focusDim = activeNodeId || activeEdgeObj ? 0.34 : hasSearch ? 0.24 : 1.0;

      const drawAmbientParticle = (i: number) => {
        const ap = sc.ambient[i];
        if (ap.ageNorm > growthP) return;
        const pos = st.ambientPos[i];
        const p = project(pos.x, pos.y, pos.z);
        if (!p.visible || p.sx < -40 || p.sx > w + 40 || p.sy < -40 || p.sy > h + 40) return;

        // Keep event horizon interior pure pitch black (never clutter with stray lens dots)
        if (st.blackholeMix > 0.25) {
          const dCenter = Math.hypot(p.sx - centerX, p.sy - centerY);
          const isFrontDisk = ap.layer === 'ring' && p.depth < camDist - 22 && Math.abs(p.sy - centerY) < holeR * 0.26;
          if (dCenter < holeR * 0.99 && !isFrontDisk) return;
        }

        const rgb = resolveParticleColor(
          cfg.colorBy,
          cfg.monoRgb,
          ap.cluster,
          ap.category,
          ap.kind,
          ap.ageNorm
        );

        const depthNorm = Math.max(0.25, Math.min(1.42, 520 / p.depth));
        const twinkle = 0.85 + 0.15 * Math.sin(st.time * 1.9 + ap.phase);
        const birthFlash =
          pr.growthPlaying && ap.ageNorm > growthP - 0.04 ? 1.85 : 1.0;

        const baseSize = (2.6 + ap.weight * 4.4) * dotScale * depthNorm * (0.58 + glowScale * 0.28) * (birthFlash > 1 ? 1.5 : 1);
        const alpha = Math.min(
          1,
          ap.alpha * twinkle * focusDim * Math.min(1.25, 0.52 + depthNorm * 0.45) * (0.42 + glowScale * 0.34) * birthFlash
        );
        if (alpha < 0.025) return;

        ctx.globalAlpha = alpha;
        const spr = getSprite(spriteCacheRef.current, rgb, ap.weight > 1.1 || birthFlash > 1);
        ctx.drawImage(spr, p.sx - baseSize * 0.5, p.sy - baseSize * 0.5, baseSize, baseSize);
      };

      ctx.save();
      ctx.globalCompositeOperation = 'lighter';
      if (st.blackholeMix > 0.05) {
        // Rear pass first
        for (let i = 0; i < sc.ambient.length; i++) {
          const ap = sc.ambient[i];
          if (ap.layer === 'ring') {
            const pos = st.ambientPos[i];
            if (project(pos.x, pos.y, pos.z).depth < camDist - 12) continue;
          }
          drawAmbientParticle(i);
        }
        ctx.restore();
        drawBlackHoleCore();
        ctx.save();
        ctx.globalCompositeOperation = 'lighter';
        // Front accretion band sweeping smoothly across void
        for (let i = 0; i < sc.ambient.length; i++) {
          const ap = sc.ambient[i];
          if (ap.layer !== 'ring') continue;
          const pos = st.ambientPos[i];
          if (project(pos.x, pos.y, pos.z).depth >= camDist - 12) continue;
          drawAmbientParticle(i);
        }
      } else {
        for (let i = 0; i < sc.ambient.length; i++) {
          drawAmbientParticle(i);
        }
      }

      // 7. Real knowledge nodes (memories, notes, tags, concepts, hubs) sorted far-to-near
      const sortedNodes = pr.nodes
        .map((n) => ({ node: n, pt: st.projectedNodes.get(n.id) }))
        .filter((x): x is { node: KnowledgeNode; pt: ProjectedPoint } => Boolean(x.pt && x.pt.visible))
        .sort((a, b) => b.pt.depth - a.pt.depth);

      for (let i = 0; i < sortedNodes.length; i++) {
        const { node, pt } = sortedNodes[i];
        const age = m.ageNormById.get(node.id) ?? 0;
        if (age > growthP) continue;

        const isSelected = pr.selectedNodeId === node.id;
        const isHovered = st.hoveredNodeId === node.id;
        const isEdgeEndpoint = activeEdgeObj !== null && (activeEdgeObj.source === node.id || activeEdgeObj.target === node.id);
        const isNeighbor = activeNeighbors?.has(node.id) ?? false;
        const isSearchMatch = hasSearch ? pr.matchingIds!.has(node.id) : true;
        const isFocused = isSelected || isHovered || isEdgeEndpoint || isNeighbor;

        // Keep real nodes clear of black hole void unless sitting well in front
        if (st.blackholeMix > 0.25 && !isSelected && !isHovered) {
          const dCenter = Math.hypot(pt.sx - centerX, pt.sy - centerY);
          if (dCenter < holeR * 1.02 && pt.depth > camDist - 35) continue;
        }

        const dimFactor =
          (activeNodeId || activeEdgeObj)
            ? isFocused ? 1.0 : 0.16
            : hasSearch
            ? isSearchMatch ? 1.0 : 0.14
            : 1.0;

        const rgb = resolveParticleColor(
          cfg.colorBy,
          cfg.monoRgb,
          node.cluster,
          node.category,
          node.kind,
          age
        );

        const deg = m.linkCounts.get(node.id) || node.degree || 0;
        const degBoost = Math.min(2.1, 0.85 + Math.sqrt(Math.max(1, deg)) * 0.32);
        const depthNorm = Math.max(0.42, Math.min(1.5, 520 / pt.depth));
        const birthFlash = pr.growthPlaying && age > growthP - 0.05 ? 2.1 : 1.0;

        const isHot = node.kind === 'hub' || node.kind === 'note' || isSelected || isHovered || isEdgeEndpoint || birthFlash > 1;
        const spr = getSprite(spriteCacheRef.current, rgb, isHot);

        const spriteSize =
          (node.kind === 'hub' ? 28 : node.kind === 'note' ? 18 : 13.5) *
          degBoost *
          dotScale *
          depthNorm *
          (0.62 + glowScale * 0.38) *
          (isSelected || isHovered ? 1.45 : isSearchMatch && hasSearch ? 1.35 : 1.0);

        ctx.globalAlpha = Math.min(1, dimFactor * (isHot ? 0.98 : 0.88) * (0.65 + glowScale * 0.32));
        ctx.drawImage(spr, pt.sx - spriteSize * 0.5, pt.sy - spriteSize * 0.5, spriteSize, spriteSize);
      }
      ctx.restore();

      // 8. Crisp Hub Symbol Badges (geometric rings) — and optional leader lines ONLY when Show Names is ON
      if (cfg.showSymbols || cfg.showNames) {
        const hubs = sortedNodes.filter((x) => x.node.kind === 'hub');
        for (let i = 0; i < hubs.length; i++) {
          const { node, pt } = hubs[i];
          const age = m.ageNormById.get(node.id) ?? 0;
          if (age > growthP) continue;

          const isSelected = pr.selectedNodeId === node.id;
          const isHovered = st.hoveredNodeId === node.id;
          const isEdgeEndpoint = activeEdgeObj !== null && (activeEdgeObj.source === node.id || activeEdgeObj.target === node.id);
          const isNeighbor = activeNeighbors?.has(node.id) ?? false;
          // Keep real nodes clear of black hole void unless sitting well in front
        if (st.blackholeMix > 0.25 && !isSelected && !isHovered) {
          const dCenter = Math.hypot(pt.sx - centerX, pt.sy - centerY);
          if (dCenter < holeR * 1.02 && pt.depth > camDist - 35) continue;
        }

        const dimFactor =
            (activeNodeId || activeEdgeObj)
              ? isSelected || isHovered || isEdgeEndpoint || isNeighbor ? 1.0 : 0.25
              : hasSearch
              ? pr.matchingIds!.has(node.id) ? 1.0 : 0.25
              : 1.0;

          const rgb = resolveParticleColor(
            cfg.colorBy,
            cfg.monoRgb,
            node.cluster,
            node.category,
            node.kind,
            age
          );
          const glyph = m.hubGlyphById.get(node.id) || 'dot';
          const badgeR = isSelected || isHovered ? 13 : 10.5;

          if (cfg.showSymbols) {
            ctx.save();
            ctx.globalAlpha = dimFactor;
            // Subtle dark interior for crisp geometric readability
            ctx.fillStyle = 'rgba(0, 0, 0, 0.55)';
            ctx.beginPath();
            ctx.arc(pt.sx, pt.sy, badgeR, 0, Math.PI * 2);
            ctx.fill();

            ctx.strokeStyle = rgbToCss(rgb, isSelected || isHovered ? 1 : 0.85);
            ctx.lineWidth = isSelected || isHovered ? 1.8 : 1.25;
            ctx.beginPath();
            ctx.arc(pt.sx, pt.sy, badgeR, 0, Math.PI * 2);
            ctx.stroke();

            drawGlyph(ctx, glyph, pt.sx, pt.sy, badgeR, isSelected || isHovered ? '#ffffff' : rgbToCss(rgb, 0.96));
            ctx.restore();
          }

          // Leader line + monospace name box: ONLY shown when user explicitly turns ON "Names" in Settings!
          if (cfg.showNames && dimFactor > 0.4) {
            const label = maskLabel(node.label, cfg.privateMode);
            const sub = maskLabel(node.subtitle || 'Topic Hub', cfg.privateMode);
            const vx = pt.sx - centerX;
            const vy = pt.sy - centerY;
            const vLen = Math.hypot(vx, vy) || 1;
            const dirX = vx >= 0 ? 1 : -1;
            const push = 46 + (i % 3) * 14;
            const lx = pt.sx + (vx / vLen) * push;
            const ly = pt.sy + (vy / vLen) * push * 0.92;

            ctx.save();
            ctx.globalAlpha = dimFactor * 0.94;
            ctx.strokeStyle = 'rgba(255,255,255,0.42)';
            ctx.lineWidth = 0.9;
            ctx.beginPath();
            ctx.moveTo(pt.sx + (vx / vLen) * (badgeR + 2), pt.sy + (vy / vLen) * (badgeR + 2));
            ctx.lineTo(lx, ly);
            ctx.lineTo(lx + dirX * 14, ly);
            ctx.stroke();

            ctx.font = '600 11px "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace';
            const nameW = ctx.measureText(label).width;
            ctx.font = '400 9.5px "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace';
            const subW = ctx.measureText(sub).width;
            const boxW = Math.max(nameW, subW + 10);
            const textX = Math.max(14, Math.min(w - boxW - 14, dirX > 0 ? lx + 16 : lx - 16 - boxW));
            const textY = Math.max(66, Math.min(h - 108, ly));

            ctx.fillStyle = '#f8fafc';
            ctx.textBaseline = 'bottom';
            ctx.textAlign = 'left';
            ctx.font = '600 11px "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace';
            ctx.fillText(label, textX, textY - 2);

            ctx.fillStyle = 'rgba(0,0,0,0.88)';
            ctx.fillRect(textX, textY + 1, subW + 10, 15);
            ctx.strokeStyle = 'rgba(255,255,255,0.32)';
            ctx.lineWidth = 0.9;
            ctx.strokeRect(textX, textY + 1, subW + 10, 15);
            ctx.fillStyle = 'rgba(226,232,240,0.92)';
            ctx.textBaseline = 'middle';
            ctx.font = '400 9.5px "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace';
            ctx.fillText(sub, textX + 5, textY + 8.5);
            ctx.restore();
          }
        }
      }

      // 9. Sharp corner-bracket reticle `[ ]` around hovered or selected node
      const reticleTargets = [
        pr.selectedNodeId ? { id: pr.selectedNodeId, strong: true } : null,
        st.hoveredNodeId && st.hoveredNodeId !== pr.selectedNodeId
          ? { id: st.hoveredNodeId, strong: false }
          : null,
      ].filter((x): x is { id: string; strong: boolean } => x !== null);

      for (const rt of reticleTargets) {
        const node = m.byId.get(rt.id);
        const pt = st.projectedNodes.get(rt.id);
        if (!node || !pt || !pt.visible) continue;
        const half = node.kind === 'hub' ? 19 : 14;
        drawReticle(ctx, pt.sx, pt.sy, half, '#ffffff', rt.strong ? 0.98 : 0.78);
      }

      // Update cursor affordance cleanly
      canvas.style.cursor = st.isDragging
        ? 'grabbing'
        : hitNode || hitEdge
        ? 'pointer'
        : 'grab';
    };

    rafId = requestAnimationFrame(frame);
    return () => {
      cancelAnimationFrame(rafId);
      ro.disconnect();
    };
  }, []);

  // Pointer interactions: orbit drag, wheel zoom, click node/edge/background
  const handlePointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const st = stateRef.current;
    st.isDragging = true;
    st.dragMoved = false;
    st.targetYaw = null;
    st.targetPitch = null;
    st.dragStartX = e.clientX;
    st.dragStartY = e.clientY;
    st.lastDragX = e.clientX;
    st.lastDragY = e.clientY;
    st.velYaw = 0;
    st.velPitch = 0;
    e.currentTarget.setPointerCapture(e.pointerId);
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const st = stateRef.current;
    st.pointerX = e.clientX - rect.left;
    st.pointerY = e.clientY - rect.top;

    if (!st.isDragging) return;
    const dx = e.clientX - st.lastDragX;
    const dy = e.clientY - st.lastDragY;
    st.lastDragX = e.clientX;
    st.lastDragY = e.clientY;

    if (Math.hypot(e.clientX - st.dragStartX, e.clientY - st.dragStartY) > 4) {
      st.dragMoved = true;
    }

    const sens = 0.0052;
    st.yaw += dx * sens;
    st.pitch = Math.max(-1.18, Math.min(1.18, st.pitch + dy * sens));
    st.velYaw = dx * 0.28;
    st.velPitch = dy * 0.28;
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const st = stateRef.current;
    if (!st.isDragging) return;
    const wasDrag = st.dragMoved;
    st.isDragging = false;
    st.dragMoved = false;
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // ignore if already released
    }

    if (wasDrag) return;
    const pr = propsRef.current;
    if (st.hoveredNodeId) {
      pr.onSelectEdge(null, null);
      pr.onSelectNode(pr.selectedNodeId === st.hoveredNodeId ? null : st.hoveredNodeId);
    } else if (st.hoveredEdgeId) {
      const edge = pr.meta.edgeById.get(st.hoveredEdgeId);
      const src = edge ? pr.meta.byId.get(edge.source) : null;
      const dst = edge ? pr.meta.byId.get(edge.target) : null;
      pr.onSelectNode(null);
      if (edge && src && dst) {
        pr.onSelectEdge(edge.id, {
          edge,
          source: src,
          target: dst,
          x: st.pointerX,
          y: st.pointerY,
        });
      }
    } else {
      pr.onSelectNode(null);
      pr.onSelectEdge(null, null);
    }
  };

  const handlePointerLeave = () => {
    const st = stateRef.current;
    st.pointerX = -9999;
    st.pointerY = -9999;
    st.hoveredNodeId = null;
    st.hoveredEdgeId = null;
    if (st.lastHoverNodeId !== null) {
      st.lastHoverNodeId = null;
      propsRef.current.onHoverNode(null);
    }
    if (st.lastHoverEdgeId !== null) {
      st.lastHoverEdgeId = null;
      propsRef.current.onHoverEdge(null);
    }
  };

  const handleWheel = (e: React.WheelEvent<HTMLCanvasElement>) => {
    e.preventDefault();
    const st = stateRef.current;
    const factor = e.deltaY < 0 ? 1.11 : 0.9;
    st.targetZoom = Math.max(0.45, Math.min(3.4, st.targetZoom * factor));
  };

  return (
    <div ref={wrapRef} className="mind-canvas-wrap">
      <canvas
        ref={canvasRef}
        className="mind-canvas"
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerUp}
        onPointerLeave={handlePointerLeave}
        onWheel={handleWheel}
      />
    </div>
  );
};
